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
//! The schedule is the tracker's too, as pure rules over timestamps the
//! caller passes in, so the recorder's driver owns the clock and the tests
//! own the rules ([`interval_for`], [`ResumePhase`]). An open episode waits
//! for its next wake ([`OverloadResumeTracker::next_wake`]); a due wake asks
//! for a provider probe ([`OverloadResumeTracker::wake_at`]); the probe's
//! answer types the prompt, waits again or, at the `max_attempts`-th wake,
//! closes the episode ([`OverloadResumeTracker::probe_result_at`],
//! [`OverloadResumeTracker::prompt_sent_at`]); the resumed turn's answer
//! closes the episode and its end without one re-arms the schedule, or
//! closes the episode when no attempt is left
//! ([`OverloadResumeTracker::observe_at`]).
//!
//! [`OverloadResumeConfig`] is `[anti_halting.overload_resume]` as the
//! recorder uses it (`specs/Halt-Discovery.md` § "Resuming after an overload
//! the proxy could not absorb" → Configuration). The launcher reads and
//! validates the table (`ah_command_trace_server::anti_halting::
//! OverloadResumeSettings`) and hands the recorder this typed copy; with
//! `max_attempts = 0` the feature is off and the rule opens no episode.

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub mod adoption;

use ah_rest_api_contract::{
    AwaitingInputKind, OVERLOAD_HOLD_OUTCOME_ANSWERED, OVERLOAD_HOLD_PHASE_ENDED,
    OVERLOAD_HOLD_PHASE_FAILED, OVERLOAD_HOLD_PHASE_HANDED_OFF,
    OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF, OVERLOAD_RESUME_STATE_CLOSED,
    OVERLOAD_RESUME_STATE_OPENED, OVERLOAD_RESUME_STATE_WAKE, SessionEvent,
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

/// `[anti_halting.overload_resume] max_hold`'s default: the operator's 60
/// minutes (HD-AREQ7) on one turn's total overload hold.
pub const DEFAULT_MAX_HOLD: Duration = Duration::from_secs(60 * 60);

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
    /// The longest the capture proxy may hold one agent turn in total
    /// across the agent's re-sends (HD-AREQ7): the recorder declares it to
    /// the command it records ([`Self::max_turn_hold_declaration`]).
    /// Positive.
    pub max_hold: Duration,
}

impl Default for OverloadResumeConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            first_interval: DEFAULT_FIRST_INTERVAL,
            max_interval: DEFAULT_MAX_INTERVAL,
            prompt: DEFAULT_PROMPT.to_string(),
            max_hold: DEFAULT_MAX_HOLD,
        }
    }
}

/// The longest a wake waits for the proxy's answer to its provider probe
/// before it concludes [`ProbeOutcome::Unanswered`]
/// ([`OverloadResumeConfig::probe_timeout`]).
pub const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(60);

impl OverloadResumeConfig {
    /// Whether overload resume is on: `max_attempts = 0` disables it
    /// (HD-AREQ6), and then a stopped turn opens no episode.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.max_attempts > 0
    }

    /// How long a wake waits for the proxy's answer to its probe before it
    /// concludes [`ProbeOutcome::Unanswered`] (`specs/Halt-Discovery.md` →
    /// "Probe before prompting"): `first_interval`, at most
    /// [`MAX_PROBE_TIMEOUT`]. Never longer than the shortest wait between
    /// two wakes, so a probe cannot overlap the next wake; and the proxy
    /// gives up on the provider after the same 60 s, so a recorder that
    /// waits its whole bound has given the proxy every chance to answer.
    #[must_use]
    pub fn probe_timeout(&self) -> Duration {
        self.first_interval.min(MAX_PROBE_TIMEOUT)
    }

    /// How long an open episode may stay open before it closes as
    /// [`EpisodeCloseReason::Abandoned`]: its schedule's total span
    /// (`specs/Halt-Discovery.md` → Stop, "An episode nothing will close
    /// is `abandoned`"; the manager's design, anti-halting-mgr,
    /// 2026-12-09). The waits before its `max_attempts` wakes
    /// ([`interval_for`]), plus, for each wake, the longest its probe is
    /// awaited ([`Self::probe_timeout`]) and the longest the proxy holds
    /// the turn its prompt resumes (`max_hold`), plus one `max_interval` of
    /// margin. Saturating.
    #[must_use]
    pub fn abandon_after(&self) -> Duration {
        let mut waits = Duration::ZERO;
        // The waits double up to `max_interval` within 64 attempts at most
        // (see [`interval_for`]); every later one is `max_interval`.
        for attempt in 1..=self.max_attempts {
            let interval = interval_for(self, attempt);
            if interval >= self.max_interval {
                let remaining = self.max_attempts - attempt + 1;
                waits = waits.saturating_add(self.max_interval.saturating_mul(remaining));
                break;
            }
            waits = waits.saturating_add(interval);
        }
        let per_wake = self.probe_timeout().saturating_add(self.max_hold);
        waits
            .saturating_add(per_wake.saturating_mul(self.max_attempts))
            .saturating_add(self.max_interval)
    }

    /// What a recorder that resumes sessions declares to the command it
    /// records about the cap on one turn's total overload hold (HD-AREQ7):
    /// [`OVERLOAD_MAX_TURN_HOLD_ENV`](ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV)
    /// set to [`Self::max_hold`] in whole milliseconds, which the capture
    /// proxy that command starts reads. `None` when the resume is off
    /// (`max_attempts = 0`): a turn the cap ended would then stay stopped,
    /// so the proxy is left to hold it as it would without a cap.
    #[must_use]
    pub fn max_turn_hold_declaration(&self) -> Option<(String, String)> {
        self.enabled().then(|| {
            (
                ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV.to_string(),
                self.max_hold.as_millis().to_string(),
            )
        })
    }
}

#[cfg(test)]
mod max_turn_hold_declaration_tests {
    //! What the recorder declares to the capture proxy; the function alone,
    //! no mocks.

    use super::*;

    /// The configured cap, in whole milliseconds, under the name the proxy
    /// reads; nothing when the resume is off.
    #[test]
    fn the_cap_is_declared_only_while_the_resume_is_on() {
        let env = ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV.to_string();
        assert_eq!(
            OverloadResumeConfig::default().max_turn_hold_declaration(),
            Some((env.clone(), "3600000".to_string())),
            "the 60m default"
        );
        let scaled = OverloadResumeConfig {
            max_hold: Duration::from_millis(1_500),
            ..OverloadResumeConfig::default()
        };
        assert_eq!(
            scaled.max_turn_hold_declaration(),
            Some((env, "1500".to_string()))
        );
        let off = OverloadResumeConfig {
            max_attempts: 0,
            ..OverloadResumeConfig::default()
        };
        assert_eq!(off.max_turn_hold_declaration(), None);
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
    /// The episode took `max_attempts` wakes and the last did not resume
    /// the session: its probe did not find the provider answering, or the
    /// turn its prompt resumed ended without an answer.
    AttemptsExhausted,
    /// Nothing will close the episode otherwise: it outlived its schedule's
    /// total span ([`OverloadResumeConfig::abandon_after`]), or a recorder
    /// that took over the recording found it left open by the recorder
    /// before it ([`adoption`]). Not a resumed session, and not counted.
    Abandoned,
}

impl EpisodeCloseReason {
    /// The spelling the AHR event uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LlmTrafficSucceeded => "llm_traffic_succeeded",
            Self::HumanInput => "human_input",
            Self::SessionEnded => "session_ended",
            Self::AttemptsExhausted => "attempts_exhausted",
            Self::Abandoned => "abandoned",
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

/// The wait before scheduled wake `attempt` (from 1) of an episode:
/// `first_interval`, doubling after each attempt, capped at `max_interval`
/// (`specs/Halt-Discovery.md` § "Resuming after an overload the proxy could
/// not absorb" → Schedule). Saturating: an attempt far past the cap, or an
/// interval too long to double, is `max_interval`. Attempt `0` is treated as
/// the first.
#[must_use]
pub fn interval_for(config: &OverloadResumeConfig, attempt: u32) -> Duration {
    let cap = config.max_interval;
    let mut interval = config.first_interval.min(cap);
    // Doubling 64 times takes any non-zero `first_interval` past every
    // representable cap, so the loop is bounded however large `attempt` is.
    for _ in 0..attempt.saturating_sub(1).min(64) {
        if interval >= cap {
            break;
        }
        interval = interval.checked_mul(2).unwrap_or(cap).min(cap);
    }
    interval
}

/// `now_ms + interval`, in ms since the Unix epoch, saturating.
fn after(now_ms: u64, interval: Duration) -> u64 {
    now_ms.saturating_add(u64::try_from(interval.as_millis()).unwrap_or(u64::MAX))
}

/// Where an open episode's resume schedule is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumePhase {
    /// Waiting for scheduled wake `attempt` (from 1), due at `wake_at_ms`
    /// (ms since the Unix epoch).
    Waiting {
        /// The wake this wait leads to.
        attempt: u32,
        /// When it is due.
        wake_at_ms: u64,
    },
    /// Wake `attempt` asked the proxy to probe the provider and waits for
    /// the answer to probe `probe_id`.
    Probing {
        /// The wake that sent the probe.
        attempt: u32,
        /// The probe, so a late answer to an earlier one is not taken for
        /// this one.
        probe_id: u64,
    },
    /// Wake `attempt`'s probe found the provider answering, and the prompt
    /// is typed: due (`sent_at_ms` `None`) or typed at `sent_at_ms`. The
    /// episode waits for the resumed turn: its answer closes the episode
    /// ([`EpisodeCloseReason::LlmTrafficSucceeded`]), its end without one
    /// re-arms the schedule.
    Prompted {
        /// The wake whose probe recovered.
        attempt: u32,
        /// When the prompt was typed.
        sent_at_ms: Option<u64>,
    },
}

/// What the provider probe of a wake found
/// (`specs/Halt-Discovery.md` → "Probe before prompting").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The provider answered: the session can be resumed.
    Recovered,
    /// The provider is still overloaded.
    Overloaded,
    /// The probe failed for another reason (an authentication error, a
    /// transport failure): nothing says the provider recovered.
    Failed,
    /// No answer came from the proxy in time (an older proxy that does not
    /// know the probe, or one that is gone).
    Unanswered,
    /// The proxy has no such held sequence (it ended, or the proxy
    /// restarted), so it has nothing to probe with.
    NoSequence,
}

impl From<ah_core::expected_events_client::OverloadProbeOutcome> for ProbeOutcome {
    /// What the recorder's client reported for a probe
    /// (`ah_core::expected_events_client::OverloadProber::probe`), as the
    /// tracker takes it.
    fn from(outcome: ah_core::expected_events_client::OverloadProbeOutcome) -> Self {
        use ah_core::expected_events_client::OverloadProbeOutcome as Wire;
        match outcome {
            Wire::Recovered => Self::Recovered,
            Wire::Overloaded => Self::Overloaded,
            Wire::Failed => Self::Failed,
            Wire::NoSequence => Self::NoSequence,
            Wire::Unanswered => Self::Unanswered,
        }
    }
}

impl ProbeOutcome {
    /// The spelling the AHR event uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recovered => "recovered",
            Self::Overloaded => "overloaded",
            Self::Failed => "failed",
            Self::Unanswered => "unanswered",
            Self::NoSequence => "no_sequence",
        }
    }
}

/// What a due wake asks for ([`OverloadResumeTracker::wake_at`]): ask the
/// proxy to probe the provider, as wake `attempt`, naming `probe_id`; then
/// report the answer with [`OverloadResumeTracker::probe_result_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeProbe {
    /// The wake, from 1.
    pub attempt: u32,
    /// The probe's id, unique in the recording.
    pub probe_id: u64,
    /// The held sequence the probe is for.
    pub sequence_id: String,
}

/// What to do after a probe's answer
/// ([`OverloadResumeTracker::probe_result_at`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeDecision {
    /// Type the prompt into the session now, then report it with
    /// [`OverloadResumeTracker::prompt_sent_at`].
    TypePrompt,
    /// Send nothing; wait for the next wake ([`OverloadResumeTracker::next_wake`]).
    WaitAgain,
    /// Send nothing: this was the episode's `max_attempts`-th wake, and its
    /// probe did not find the provider answering, so the episode closed
    /// ([`EpisodeCloseReason::AttemptsExhausted`]). Write the event after
    /// the wake's. Boxed: a session event is far larger than the other
    /// decisions.
    Exhausted(Box<SessionEvent>),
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
    /// Scheduled wakes taken so far: each is one attempt, `max_attempts`
    /// bounds them.
    pub attempts: u32,
    /// Where the resume schedule is; meaningful while the episode is open.
    pub phase: ResumePhase,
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
    /// Probes sent so far in this recording, for their ids.
    probes: u64,
    /// The held sequence the proxy has not ended yet: the latest one a
    /// hand-off or a `failed` notice named, until its `ended` notice. Read
    /// by [`Self::silence_link`]. Tracked whether or not the resume is on:
    /// the proxy holds the turn either way.
    held_sequence: Option<String>,
    /// When the held sequence's current turn began, on the recorder's clock
    /// (ms since the Unix epoch): when its first notice was read, less the
    /// time the notice says the sequence had held the turn, and at each new
    /// turn since ([`Self::new_turn_at`]). [`Self::silence_link`] links to
    /// the sequence only within `max_hold` of it.
    held_turn_started_ms: Option<u64>,
    /// When a turn end was read that found nothing armed and no episode
    /// open: a hand-off read after it may still be that turn's
    /// ([`Self::observe_at`]). Cleared by the next notice and by a new turn.
    unclaimed_turn_end_ms: Option<u64>,
}

/// [`OverloadResumeTracker::silence_link`]'s prefix of a link to an open
/// overload-resume episode: `overload-resume:<episode id>`.
pub const SILENCE_LINK_EPISODE_PREFIX: &str = "overload-resume:";

/// [`OverloadResumeTracker::silence_link`]'s prefix of a link to a held
/// sequence: `overload-sequence:<sequence id>`.
pub const SILENCE_LINK_SEQUENCE_PREFIX: &str = "overload-sequence:";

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
    /// event to write after it, if it opened or closed an episode.
    ///
    /// - A `ProxyOverloadHold` hand-off arms the trigger.
    /// - A `failed` notice (another error answered the held turn) disarms
    ///   it: a turn that error ended was not stopped by the overload. It
    ///   leaves an open episode open, since it says nothing about whether
    ///   the provider recovered (the manager's design, anti-halting-mgr,
    ///   2026-12-05); the next wake's probe decides, and the proxy keeps the
    ///   sequence open, so the resumed turn's answer still ends it.
    /// - The sequence's end (an answer reached the agent) disarms it too. An
    ///   `answered` end of the open episode's sequence is the agent's LLM
    ///   traffic succeeding again: it closes the episode
    ///   ([`EpisodeCloseReason::LlmTrafficSucceeded`]), also when it arrives
    ///   just after the episode opened, before any wake.
    /// - A `TurnEnded` wait with the trigger armed opens an episode, unless
    ///   one is already open: that stop is the open episode's. Either way the
    ///   trigger is spent, so one stop opens at most one episode however
    ///   many sources report the turn's end. A `TurnEnded` after the
    ///   episode's prompt was typed is the resumed turn ending without an
    ///   answer: the schedule re-arms at the next attempt's interval, or,
    ///   when the episode has taken its `max_attempts` wakes, the episode
    ///   closes ([`EpisodeCloseReason::AttemptsExhausted`]).
    ///
    /// - A hand-off read after a turn end that found nothing armed opens the
    ///   episode at once when it can only be that turn's: the notice and the
    ///   turn's end come by different routes, so the end can be read first.
    ///   Its request waited a backoff (`waited_ms`) longer than the time
    ///   since that turn end was read, so the request was already held when
    ///   the turn ended, and no new turn began in between
    ///   ([`Self::new_turn_at`]). Only intervals are compared, never the
    ///   proxy's clock with the recorder's. Otherwise it arms the trigger.
    ///
    /// Under `max_attempts = 0` nothing arms and nothing opens: the feature
    /// is off ([`OverloadResumeConfig::enabled`]).
    pub fn observe_at(&mut self, event: &SessionEvent, now_ms: u64) -> Option<SessionEvent> {
        self.follow_held_sequence(event, now_ms);
        if !self.config.enabled() {
            return None;
        }
        match event {
            SessionEvent::ProxyOverloadHold(hold) => {
                // Any notice settles a turn end read before it.
                let unclaimed_turn_end = self.unclaimed_turn_end_ms.take();
                if hold.phase == OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes() {
                    let pending = PendingHandoff {
                        sequence_id: String::from_utf8_lossy(&hold.sequence_id).into_owned(),
                        handoffs: hold.handoffs,
                        held_ms: hold.held_ms,
                    };
                    let preceded_the_turn_end = unclaimed_turn_end
                        .is_some_and(|ended_ms| now_ms.saturating_sub(ended_ms) < hold.waited_ms);
                    if preceded_the_turn_end && self.open_episode().is_none() {
                        return Some(self.open_at(pending, now_ms));
                    }
                    self.pending = Some(pending);
                    None
                } else if hold.phase == OVERLOAD_HOLD_PHASE_FAILED.as_bytes() {
                    self.pending = None;
                    None
                } else if hold.phase == OVERLOAD_HOLD_PHASE_ENDED.as_bytes() {
                    self.pending = None;
                    let ends_the_episode = hold.outcome
                        == OVERLOAD_HOLD_OUTCOME_ANSWERED.as_bytes()
                        && self.open_episode().is_some_and(|episode| {
                            episode.sequence_id.as_bytes() == hold.sequence_id
                        });
                    if ends_the_episode {
                        self.close_at(EpisodeCloseReason::LlmTrafficSucceeded, now_ms)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            SessionEvent::SessionAwaitingInputKind(wait)
                if wait.kind == AwaitingInputKind::TurnEnded =>
            {
                let pending = self.pending.take();
                let max_attempts = self.config.max_attempts;
                // The field, not `open_episode_mut`, so `self.config` stays
                // readable.
                if let Some(episode) =
                    self.episode.as_mut().filter(|episode| episode.state == EpisodeState::Open)
                {
                    if let ResumePhase::Prompted {
                        sent_at_ms: Some(_),
                        ..
                    } = episode.phase
                    {
                        if episode.attempts >= max_attempts {
                            // The resumed turn was the last attempt's.
                            return self.close_at(EpisodeCloseReason::AttemptsExhausted, now_ms);
                        }
                        let attempt = episode.attempts.saturating_add(1);
                        episode.phase = ResumePhase::Waiting {
                            attempt,
                            wake_at_ms: after(now_ms, interval_for(&self.config, attempt)),
                        };
                    }
                    return None;
                }
                let Some(pending) = pending else {
                    // Its hand-off may still be on its way.
                    self.unclaimed_turn_end_ms = Some(now_ms);
                    return None;
                };
                Some(self.open_at(pending, now_ms))
            }
            _ => None,
        }
    }

    /// Open an episode at `now_ms` for the stop `pending` describes, and
    /// return its `opened` event.
    fn open_at(&mut self, pending: PendingHandoff, now_ms: u64) -> SessionEvent {
        self.opened = self.opened.saturating_add(1);
        let episode = OverloadResumeEpisode {
            id: format!("{}#{}", pending.sequence_id, self.opened),
            sequence_id: pending.sequence_id,
            handoffs: pending.handoffs,
            held_ms: pending.held_ms,
            opened_at_ms: now_ms,
            state: EpisodeState::Open,
            attempts: 0,
            phase: ResumePhase::Waiting {
                attempt: 1,
                wake_at_ms: after(now_ms, interval_for(&self.config, 1)),
            },
        };
        let opened = episode_event(
            &episode,
            OVERLOAD_RESUME_STATE_OPENED,
            OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF,
            now_ms,
        );
        self.episode = Some(episode);
        opened
    }

    /// What a session-silence incident of `class` (`awaiting_upstream`,
    /// `awaiting_tool`, `error_returned` or `turn_ended`) links to instead
    /// of raising an alarm of its own (`specs/Halt-Discovery.md` → "The
    /// silence detector"), as the incident's link id; `None` when the
    /// overload explains nothing and the incident is raised.
    ///
    /// - **An open episode** explains every class but `awaiting_tool`: the
    ///   session is stopped on the overload and the episode is resuming it,
    ///   while a resumed turn that stops inside a tool is a halt of its own.
    ///   The link is [`SILENCE_LINK_EPISODE_PREFIX`] and the episode's id.
    /// - **A held sequence with no episode** explains only
    ///   `awaiting_upstream`: the proxy is holding the agent's request. The
    ///   link is [`SILENCE_LINK_SEQUENCE_PREFIX`] and the sequence's id. It
    ///   holds only while the sequence's turn is within `max_hold` of its
    ///   start at `now_ms` (the recorder's clock): the proxy holds no turn
    ///   longer, so a silence after it is a provider hang and is raised (the
    ///   manager's design, anti-halting-mgr, 2026-12-09). With the resume
    ///   off the recorder declares no cap, and the link lasts until the
    ///   sequence ends.
    pub fn silence_link(&self, class: &str, now_ms: u64) -> Option<String> {
        if let Some(episode) = self.open_episode() {
            return (class != "awaiting_tool")
                .then(|| format!("{SILENCE_LINK_EPISODE_PREFIX}{}", episode.id));
        }
        if class != "awaiting_upstream" {
            return None;
        }
        let sequence = self.held_sequence.as_ref()?;
        let still_held = !self.config.enabled()
            || self
                .held_turn_started_ms
                .is_none_or(|started_ms| now_ms < after(started_ms, self.config.max_hold));
        still_held.then(|| format!("{SILENCE_LINK_SEQUENCE_PREFIX}{sequence}"))
    }

    /// Follow the held sequence the proxy's notices name, read at `now_ms`
    /// ([`Self::silence_link`]): a hand-off or a `failed` notice holds it,
    /// its `ended` notice releases it. The first notice of a sequence
    /// starts its turn: `now_ms` less the time the notice says the sequence
    /// had held the turn (an interval, so the proxy's clock is never read).
    fn follow_held_sequence(&mut self, event: &SessionEvent, now_ms: u64) {
        let SessionEvent::ProxyOverloadHold(hold) = event else {
            return;
        };
        let is_held = self
            .held_sequence
            .as_ref()
            .is_some_and(|held| held.as_bytes() == hold.sequence_id);
        if hold.phase == OVERLOAD_HOLD_PHASE_ENDED.as_bytes() {
            if is_held {
                self.held_sequence = None;
                self.held_turn_started_ms = None;
            }
        } else if (hold.phase == OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes()
            || hold.phase == OVERLOAD_HOLD_PHASE_FAILED.as_bytes())
            && !is_held
        {
            self.held_sequence = Some(String::from_utf8_lossy(&hold.sequence_id).into_owned());
            self.held_turn_started_ms = Some(now_ms.saturating_sub(hold.held_ms));
        }
    }

    /// The open episode, if there is one.
    pub fn open_episode(&self) -> Option<&OverloadResumeEpisode> {
        self.episode.as_ref().filter(|episode| episode.state == EpisodeState::Open)
    }

    fn open_episode_mut(&mut self) -> Option<&mut OverloadResumeEpisode> {
        self.episode.as_mut().filter(|episode| episode.state == EpisodeState::Open)
    }

    /// When the open episode's next wake is due (ms since the Unix epoch):
    /// `None` when no episode is open or it is not waiting (a probe or the
    /// resumed turn is in flight).
    pub fn next_wake(&self) -> Option<u64> {
        match self.open_episode()?.phase {
            ResumePhase::Waiting { wake_at_ms, .. } => Some(wake_at_ms),
            ResumePhase::Probing { .. } | ResumePhase::Prompted { .. } => None,
        }
    }

    /// The scheduled wake that is due at `now_ms`.
    ///
    /// Every wake is one attempt: it asks for a provider probe
    /// ([`WakeProbe`]). An episode never waits for a wake past
    /// `max_attempts`: the last attempt's outcome closes it
    /// ([`Self::probe_result_at`], [`Self::observe_at`]). `None` when no
    /// episode is open, it is not waiting, or the wake is not due yet.
    pub fn wake_at(&mut self, now_ms: u64) -> Option<WakeProbe> {
        // The field, not `open_episode_mut`, so `self.probes` stays writable.
        let episode =
            self.episode.as_mut().filter(|episode| episode.state == EpisodeState::Open)?;
        let ResumePhase::Waiting {
            attempt,
            wake_at_ms,
        } = episode.phase
        else {
            return None;
        };
        if now_ms < wake_at_ms {
            return None;
        }
        episode.attempts = episode.attempts.saturating_add(1);
        self.probes = self.probes.saturating_add(1);
        episode.phase = ResumePhase::Probing {
            attempt,
            probe_id: self.probes,
        };
        Some(WakeProbe {
            attempt,
            probe_id: self.probes,
            sequence_id: episode.sequence_id.clone(),
        })
    }

    /// The answer to probe `probe_id`, at `now_ms`: the wake's AHR event
    /// and what to do.
    ///
    /// Only a [`ProbeOutcome::Recovered`] probe types the prompt. Any other
    /// outcome, including a probe that failed or went unanswered, sends no
    /// prompt and waits for the next wake, doubling the interval (fail
    /// closed: a prompt into a provider that still fails re-sends the
    /// conversation for nothing; the manager's design,
    /// anti-halting-mgr, 2026-12-05). At the episode's `max_attempts`-th
    /// wake there is no next one: such an outcome closes the episode at once
    /// ([`ProbeDecision::Exhausted`]), after exactly `max_attempts` wakes.
    /// `None` when the answer is not for the probe in flight: a late one, or
    /// one for an episode that closed meanwhile.
    pub fn probe_result_at(
        &mut self,
        probe_id: u64,
        outcome: ProbeOutcome,
        now_ms: u64,
    ) -> Option<(SessionEvent, ProbeDecision)> {
        let config = self.config.clone();
        let episode = self.open_episode_mut()?;
        let ResumePhase::Probing {
            attempt,
            probe_id: in_flight,
        } = episode.phase
        else {
            return None;
        };
        if in_flight != probe_id {
            return None;
        }
        let recovered = outcome == ProbeOutcome::Recovered;
        let exhausted = !recovered && episode.attempts >= config.max_attempts;
        if recovered {
            episode.phase = ResumePhase::Prompted {
                attempt,
                sent_at_ms: None,
            };
        } else if !exhausted {
            let next = attempt.saturating_add(1);
            episode.phase = ResumePhase::Waiting {
                attempt: next,
                wake_at_ms: after(now_ms, interval_for(&config, next)),
            };
        }
        let mut event = episode_event(episode, OVERLOAD_RESUME_STATE_WAKE, "", now_ms);
        if let SessionEvent::OverloadResume(wake) = &mut event {
            wake.attempt = attempt;
            wake.probe = outcome.as_str().as_bytes().to_vec();
            wake.prompted = recovered;
        }
        let decision = if recovered {
            ProbeDecision::TypePrompt
        } else if exhausted {
            // The wake's event first, then the close; `close_at` finds the
            // episode open, so it always writes one.
            match self.close_at(EpisodeCloseReason::AttemptsExhausted, now_ms) {
                Some(closed) => ProbeDecision::Exhausted(Box::new(closed)),
                None => ProbeDecision::WaitAgain,
            }
        } else {
            ProbeDecision::WaitAgain
        };
        Some((event, decision))
    }

    /// The prompt a [`ProbeDecision::TypePrompt`] asked for was typed at
    /// `now_ms`. From now on the resumed turn's end re-arms the schedule.
    /// `false` when no episode waits for a prompt (it closed meanwhile).
    pub fn prompt_sent_at(&mut self, now_ms: u64) -> bool {
        let Some(episode) = self.open_episode_mut() else {
            return false;
        };
        match &mut episode.phase {
            ResumePhase::Prompted { sent_at_ms, .. } if sent_at_ms.is_none() => {
                *sent_at_ms = Some(now_ms);
                true
            }
            _ => false,
        }
    }

    /// The recorder began a new agent turn at `now_ms`: it typed its resume
    /// prompt, or a human typed into the session. Returns the held sequence
    /// the proxy is to restart the turn hold of (HD-AREQ7 per turn,
    /// `specs/Halt-Discovery.md` → "Each turn has the whole cap"), `None`
    /// when no sequence is held. The held sequence's turn starts now
    /// ([`Self::silence_link`]), and a turn end read before now no longer
    /// claims a hand-off read after it ([`Self::observe_at`]).
    pub fn new_turn_at(&mut self, now_ms: u64) -> Option<String> {
        self.unclaimed_turn_end_ms = None;
        let sequence = self.held_sequence.clone()?;
        self.held_turn_started_ms = Some(now_ms);
        Some(sequence)
    }

    /// When the open episode closes as [`EpisodeCloseReason::Abandoned`]
    /// (ms since the Unix epoch): its opening plus its schedule's span
    /// ([`OverloadResumeConfig::abandon_after`]). `None` when none is open.
    pub fn abandon_due_at(&self) -> Option<u64> {
        let abandon_after = self.config.abandon_after();
        self.open_episode().map(|episode| after(episode.opened_at_ms, abandon_after))
    }

    /// Close the open episode as [`EpisodeCloseReason::Abandoned`] when its
    /// schedule's span has passed at `now_ms`; the event to write, `None`
    /// when none is open or it is not due.
    pub fn abandon_overdue_at(&mut self, now_ms: u64) -> Option<SessionEvent> {
        let due = self.abandon_due_at()?;
        if now_ms < due {
            return None;
        }
        self.close_at(EpisodeCloseReason::Abandoned, now_ms)
    }

    /// A human typed into the session at `now_ms`: close the open episode
    /// ([`EpisodeCloseReason::HumanInput`]) in whatever phase it is, so a
    /// probe in flight types nothing when it answers. `None` when no
    /// episode is open.
    pub fn close_for_human_input(&mut self, now_ms: u64) -> Option<SessionEvent> {
        self.close_at(EpisodeCloseReason::HumanInput, now_ms)
    }

    /// Close the open episode for `reason` at `now_ms`, returning the event
    /// to write; `None` when no episode is open, so closing twice writes
    /// one event.
    pub fn close_at(&mut self, reason: EpisodeCloseReason, now_ms: u64) -> Option<SessionEvent> {
        let episode = self.open_episode_mut()?;
        episode.state = EpisodeState::Closed(reason);
        let mut event = episode_event(
            episode,
            OVERLOAD_RESUME_STATE_CLOSED,
            reason.as_str(),
            now_ms,
        );
        if let SessionEvent::OverloadResume(closed) = &mut event {
            closed.attempts = episode.attempts;
        }
        Some(event)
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
///
/// The events reach it from several tasks (the notification listener, the
/// session-file watcher, the recorder's own loop), while the resume schedule
/// is driven by one: the recorder's driver. So an observed event that opens,
/// closes or re-arms an episode also tells the driver
/// ([`Self::subscribe_schedule`]), which then reads the next wake afresh.
#[derive(Debug, Clone)]
pub struct OverloadResumeMonitor {
    tracker: Arc<Mutex<OverloadResumeTracker>>,
    /// Bumped whenever [`Self::observe`] changed the schedule.
    schedule: Arc<tokio::sync::watch::Sender<u64>>,
    /// Told of each episode that closed as
    /// [`EpisodeCloseReason::AttemptsExhausted`]
    /// ([`Self::subscribe_exhaustion`]).
    exhaustion: Arc<Mutex<Vec<tokio::sync::mpsc::UnboundedSender<OverloadResumeEpisode>>>>,
}

impl Default for OverloadResumeMonitor {
    fn default() -> Self {
        Self::new(OverloadResumeConfig::default())
    }
}

impl OverloadResumeMonitor {
    /// A monitor whose rule runs under `config`.
    #[must_use]
    pub fn new(config: OverloadResumeConfig) -> Self {
        Self {
            tracker: Arc::new(Mutex::new(OverloadResumeTracker::new(config))),
            schedule: Arc::new(tokio::sync::watch::channel(0).0),
            exhaustion: Arc::default(),
        }
    }

    /// [`OverloadResumeTracker::observe_at`] now.
    pub fn observe(&self, event: &SessionEvent) -> Option<SessionEvent> {
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        self.observe_at(event, now_ms)
    }

    /// [`OverloadResumeTracker::observe_at`] at `now_ms`. When the event
    /// changed the schedule (an episode opened or closed, or the resumed
    /// turn's end re-armed the next wake), the subscribers of
    /// [`Self::subscribe_schedule`] are told.
    pub fn observe_at(&self, event: &SessionEvent, now_ms: u64) -> Option<SessionEvent> {
        let (written, changed) = self.with_tracker(|tracker| {
            let before = tracker.next_wake();
            let written = tracker.observe_at(event, now_ms);
            let changed = written.is_some() || tracker.next_wake() != before;
            (written, changed)
        });
        if changed {
            self.schedule.send_modify(|generation| *generation = generation.wrapping_add(1));
        }
        written
    }

    /// [`OverloadResumeTracker::abandon_overdue_at`] now.
    pub fn abandon_overdue(&self) -> Option<SessionEvent> {
        let now_ms = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
        self.abandon_overdue_at(now_ms)
    }

    /// [`OverloadResumeTracker::abandon_overdue_at`] at `now_ms`.
    pub fn abandon_overdue_at(&self, now_ms: u64) -> Option<SessionEvent> {
        self.with_tracker(|tracker| tracker.abandon_overdue_at(now_ms))
    }

    /// A receiver that changes whenever an observed event changed the
    /// resume schedule. The driver's own transitions
    /// ([`OverloadResumeTracker::wake_at`] and the rest, through
    /// [`Self::with_tracker`]) do not signal: the driver reads the schedule
    /// again after each of them.
    #[must_use]
    pub fn subscribe_schedule(&self) -> tokio::sync::watch::Receiver<u64> {
        self.schedule.subscribe()
    }

    /// Run `f` on the tracker. A poisoned lock still holds a consistent
    /// tracker: every transition is a few field assignments.
    ///
    /// An episode `f` closes as [`EpisodeCloseReason::AttemptsExhausted`]
    /// is reported to [`Self::subscribe_exhaustion`]'s receivers, after the
    /// lock is released.
    pub fn with_tracker<R>(&self, f: impl FnOnce(&mut OverloadResumeTracker) -> R) -> R {
        let (result, exhausted) = {
            let mut tracker = self.tracker.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let open_before = tracker.open_episode().map(|episode| episode.id.clone());
            let result = f(&mut tracker);
            // Only the transition: an episode open before `f` and closed as
            // exhausted after it, so each is reported once.
            let exhausted = open_before.and_then(|id| {
                tracker
                    .episode
                    .as_ref()
                    .filter(|episode| {
                        episode.id == id
                            && episode.state
                                == EpisodeState::Closed(EpisodeCloseReason::AttemptsExhausted)
                    })
                    .cloned()
            });
            (result, exhausted)
        };
        if let Some(episode) = exhausted {
            self.exhaustion
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|subscriber| subscriber.send(episode.clone()).is_ok());
        }
        result
    }

    /// A receiver told of every episode that closes as
    /// [`EpisodeCloseReason::AttemptsExhausted`], once each, whichever
    /// path closed it (the last wake's probe through [`Self::with_tracker`],
    /// or the resumed turn's end through [`Self::observe`]): the recorder
    /// publishes the Class 1 line of `specs/Halt-Discovery.md` → Stop from
    /// it.
    #[must_use]
    pub fn subscribe_exhaustion(
        &self,
    ) -> tokio::sync::mpsc::UnboundedReceiver<OverloadResumeEpisode> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.exhaustion.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(tx);
        rx
    }
}

#[cfg(test)]
mod tests {
    //! The episode rule on the real tracker and the real contract events.
    //! No mocks.

    use super::*;
    use ah_rest_api_contract::{
        OVERLOAD_HOLD_PHASE_FAILED, SessionOverloadResumeEvent, SessionProxyOverloadHoldEvent,
    };

    /// A notice of the proxy's for a request it handed back at its first
    /// overload, having waited no backoff: read after a turn end, it cannot
    /// be shown to have begun before it, so it only arms the trigger, as a
    /// notice read in order does. [`handoff_waited`] builds one that waited.
    fn hold(sequence: &str, phase: &str, handoffs: u32, held_ms: u64) -> SessionEvent {
        SessionEvent::ProxyOverloadHold(SessionProxyOverloadHoldEvent {
            sequence_id: sequence.as_bytes().to_vec(),
            phase: phase.as_bytes().to_vec(),
            outcome: Vec::new(),
            transport: b"mitm-http".to_vec(),
            attempts: 1,
            waited_ms: 0,
            retry_after_secs: 1,
            handoffs,
            held_ms,
            timestamp: 1,
        })
    }

    /// The hand-off of a request that waited `waited_ms` of backoff before
    /// the proxy handed it back.
    fn handoff_waited(sequence: &str, handoffs: u32, held_ms: u64, waited_ms: u64) -> SessionEvent {
        let mut event = hold(sequence, OVERLOAD_HOLD_PHASE_HANDED_OFF, handoffs, held_ms);
        if let SessionEvent::ProxyOverloadHold(hold) = &mut event {
            hold.waited_ms = waited_ms;
        }
        event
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

    /// The schedule's configuration for the tests below: 0.5 s doubling to
    /// a 2 s cap, `max_attempts` wakes.
    fn scaled(max_attempts: u32) -> OverloadResumeConfig {
        OverloadResumeConfig {
            max_attempts,
            first_interval: Duration::from_millis(500),
            max_interval: Duration::from_secs(2),
            ..OverloadResumeConfig::default()
        }
    }

    /// A tracker under `config` with an episode for sequence `seq` opened
    /// at `at_ms`.
    fn opened_at(config: OverloadResumeConfig, at_ms: u64) -> OverloadResumeTracker {
        let mut tracker = OverloadResumeTracker::new(config);
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), at_ms);
        opened(tracker.observe_at(&turn_ended(), at_ms));
        tracker
    }

    fn ended(sequence: &str, outcome: &str) -> SessionEvent {
        let mut event = hold(sequence, OVERLOAD_HOLD_PHASE_ENDED, 1, 60);
        if let SessionEvent::ProxyOverloadHold(hold) = &mut event {
            hold.outcome = outcome.as_bytes().to_vec();
        }
        event
    }

    fn resume_event(event: Option<SessionEvent>) -> SessionOverloadResumeEvent {
        match event {
            Some(SessionEvent::OverloadResume(event)) => event,
            other => panic!("expected an OverloadResume event, got {other:?}"),
        }
    }

    /// Take the due wake as a probe; its attempt and id.
    fn probe(tracker: &mut OverloadResumeTracker, now_ms: u64) -> (u32, u64) {
        match tracker.wake_at(now_ms) {
            Some(WakeProbe {
                attempt,
                probe_id,
                sequence_id,
            }) => {
                assert_eq!(sequence_id, "seq", "the probe names the episode's sequence");
                (attempt, probe_id)
            }
            other => panic!("expected a probe at {now_ms}, got {other:?}"),
        }
    }

    /// The wait doubles from `first_interval` after each attempt and stays
    /// at `max_interval` (`specs/Halt-Discovery.md` → Schedule): 0.5, 1, 2,
    /// 2, 2, 2 s for a 0.5 s start and a 2 s cap, saturating far past it.
    /// The tracker schedules each wake that long after the previous probe's
    /// answer.
    #[test]
    fn the_schedule_doubles_from_first_interval_to_max_interval() {
        let config = scaled(1000);
        let intervals: Vec<u128> =
            (1..=6).map(|attempt| interval_for(&config, attempt).as_millis()).collect();
        assert_eq!(intervals, vec![500, 1000, 2000, 2000, 2000, 2000]);
        assert_eq!(interval_for(&config, u32::MAX), Duration::from_secs(2));
        assert_eq!(
            interval_for(&config, 0),
            Duration::from_millis(500),
            "as the first"
        );
        let unbounded = OverloadResumeConfig {
            first_interval: Duration::from_secs(1),
            max_interval: Duration::MAX,
            ..config.clone()
        };
        assert_eq!(interval_for(&unbounded, 4), Duration::from_secs(8));
        assert!(
            interval_for(&unbounded, u32::MAX) > Duration::from_secs(1 << 60),
            "saturates instead of overflowing"
        );
        let defaults = OverloadResumeConfig::default();
        assert_eq!(
            (1..=5)
                .map(|attempt| interval_for(&defaults, attempt).as_secs())
                .collect::<Vec<_>>(),
            vec![120, 240, 480, 900, 900],
            "2 min doubling to the 15 min cap"
        );

        let mut tracker = opened_at(config, 10_000);
        let mut now = 10_000;
        let mut gaps = Vec::new();
        for expected_attempt in 1..=6 {
            let due = tracker.next_wake().expect("waiting for a wake");
            assert_eq!(tracker.wake_at(due - 1), None, "not before it is due");
            gaps.push(due - now);
            let (attempt, probe_id) = probe(&mut tracker, due);
            assert_eq!(attempt, expected_attempt);
            assert_eq!(tracker.next_wake(), None, "no wake while probing");
            now = due + 7;
            let (_, decision) = tracker
                .probe_result_at(probe_id, ProbeOutcome::Overloaded, now)
                .expect("the probe in flight");
            assert_eq!(decision, ProbeDecision::WaitAgain);
        }
        assert_eq!(gaps, vec![500, 1000, 2000, 2000, 2000, 2000]);
    }

    /// `max_attempts` bounds the wakes: exactly that many probe, and the
    /// episode closes as `attempts_exhausted`, naming the attempts, as soon
    /// as the last one's probe does not find the provider answering — not
    /// one interval later at a further wake. A probe that failed, went
    /// unanswered or found no sequence counts as an attempt like an
    /// overloaded one.
    #[test]
    fn exactly_max_attempts_wakes_then_the_episode_closes() {
        let mut tracker = opened_at(scaled(3), 0);
        let outcomes = [
            ProbeOutcome::Overloaded,
            ProbeOutcome::Unanswered,
            ProbeOutcome::NoSequence,
        ];
        for (index, outcome) in outcomes.into_iter().enumerate() {
            let due = tracker.next_wake().expect("waiting for a wake");
            let (attempt, probe_id) = probe(&mut tracker, due);
            assert_eq!(attempt, u32::try_from(index).unwrap() + 1);
            let (wake, decision) = tracker
                .probe_result_at(probe_id, outcome, due + 3)
                .expect("the probe in flight");
            let wake = resume_event(Some(wake));
            assert_eq!(wake.state, OVERLOAD_RESUME_STATE_WAKE.as_bytes());
            assert_eq!((wake.attempt, wake.prompted), (attempt, false));
            if attempt < 3 {
                assert_eq!(decision, ProbeDecision::WaitAgain, "{outcome:?}");
                continue;
            }
            let ProbeDecision::Exhausted(closed) = decision else {
                panic!("the last attempt's {outcome:?} probe closes the episode, got {decision:?}");
            };
            let closed = resume_event(Some(*closed));
            assert_eq!(closed.state, OVERLOAD_RESUME_STATE_CLOSED.as_bytes());
            assert_eq!(closed.reason, b"attempts_exhausted");
            assert_eq!(closed.attempts, 3);
            assert_eq!(closed.timestamp, due + 3, "at the last probe's answer");
        }
        assert!(tracker.open_episode().is_none());
        assert_eq!(tracker.next_wake(), None, "no fourth wake");
        assert_eq!(tracker.wake_at(u64::MAX), None, "nothing after the close");
    }

    /// Under `max_attempts = 1` the one wake's probe decides: any outcome
    /// but `recovered` closes the episode at once (a `failed` probe too).
    /// A `recovered` one types the prompt; the resumed turn's answer then
    /// closes it as `llm_traffic_succeeded`, and its end without one closes
    /// it as `attempts_exhausted` at that turn end, since no attempt is
    /// left to schedule.
    #[test]
    fn the_last_attempt_closes_on_any_outcome_but_recovered() {
        for outcome in [
            ProbeOutcome::Overloaded,
            ProbeOutcome::Failed,
            ProbeOutcome::Unanswered,
            ProbeOutcome::NoSequence,
        ] {
            let mut tracker = opened_at(scaled(1), 0);
            let (_, probe_id) = probe(&mut tracker, 500);
            let (_, decision) = tracker.probe_result_at(probe_id, outcome, 501).unwrap();
            assert!(
                matches!(decision, ProbeDecision::Exhausted(_)),
                "{outcome:?}: {decision:?}"
            );
            assert!(tracker.open_episode().is_none(), "{outcome:?}");
        }

        let mut tracker = opened_at(scaled(1), 0);
        let (_, probe_id) = probe(&mut tracker, 500);
        let (_, decision) =
            tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 501).unwrap();
        assert_eq!(decision, ProbeDecision::TypePrompt);
        assert!(tracker.prompt_sent_at(600));
        let closed = resume_event(tracker.observe_at(&turn_ended(), 2_000));
        assert_eq!(
            (closed.reason.as_slice(), closed.attempts, closed.timestamp),
            (&b"attempts_exhausted"[..], 1, 2_000),
            "the resumed turn ended without an answer and no attempt is left"
        );
        assert_eq!(tracker.next_wake(), None);

        let mut tracker = opened_at(scaled(1), 0);
        let (_, probe_id) = probe(&mut tracker, 500);
        tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 501);
        assert!(tracker.prompt_sent_at(600));
        let closed = resume_event(tracker.observe_at(&ended("seq", "answered"), 900));
        assert_eq!(closed.reason, b"llm_traffic_succeeded");
    }

    /// A `failed` notice (another error answered the held turn) disarms the
    /// trigger, so the turn that then ends opens nothing: the overload did
    /// not stop it. It leaves an open episode open (the manager's design,
    /// anti-halting-mgr, 2026-12-05), and since the proxy keeps the
    /// sequence open, the resumed turn's answer still ends that sequence
    /// and closes the episode.
    #[test]
    fn a_failed_notice_disarms_the_trigger_and_leaves_the_episode_open() {
        let mut tracker = OverloadResumeTracker::new(scaled(1000));
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1);
        assert_eq!(
            tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_FAILED, 1, 60), 2),
            None
        );
        assert_eq!(
            tracker.observe_at(&turn_ended(), 3),
            None,
            "a turn a failure ended is not resumed as an overload's"
        );
        assert!(tracker.open_episode().is_none());

        let mut tracker = opened_at(scaled(1000), 0);
        assert_eq!(
            tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_FAILED, 1, 60), 10),
            None
        );
        assert!(
            tracker.open_episode().is_some(),
            "the failure leaves it open"
        );
        let (_, probe_id) = probe(&mut tracker, 500);
        tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 501);
        assert!(tracker.prompt_sent_at(600));
        let closed = resume_event(tracker.observe_at(&ended("seq", "answered"), 900));
        assert_eq!(closed.reason, b"llm_traffic_succeeded");
    }

    /// Only a `recovered` probe types the prompt. A probe that found the
    /// provider overloaded, failed, went unanswered or found no sequence
    /// counts as the wake's attempt and sends nothing (fail closed). Each
    /// wake writes one `wake` event naming its attempt, the probe's outcome
    /// and whether it prompted.
    #[test]
    fn only_a_recovered_probe_types_the_prompt() {
        let mut tracker = opened_at(scaled(1000), 0);
        let outcomes = [
            ProbeOutcome::Overloaded,
            ProbeOutcome::Failed,
            ProbeOutcome::Unanswered,
            ProbeOutcome::NoSequence,
            ProbeOutcome::Recovered,
        ];
        for (index, outcome) in outcomes.into_iter().enumerate() {
            let due = tracker.next_wake().expect("waiting for a wake");
            let (attempt, probe_id) = probe(&mut tracker, due);
            let (event, decision) = tracker
                .probe_result_at(probe_id, outcome, due + 1)
                .expect("the probe in flight");
            let wake = resume_event(Some(event));
            assert_eq!(wake.state, OVERLOAD_RESUME_STATE_WAKE.as_bytes());
            assert_eq!(wake.episode_id, b"seq#1");
            assert_eq!(wake.attempt, u32::try_from(index).unwrap() + 1);
            assert_eq!(wake.attempt, attempt);
            assert_eq!(wake.probe, outcome.as_str().as_bytes());
            let recovered = outcome == ProbeOutcome::Recovered;
            assert_eq!(wake.prompted, recovered, "{outcome:?}");
            assert_eq!(
                decision,
                if recovered {
                    ProbeDecision::TypePrompt
                } else {
                    ProbeDecision::WaitAgain
                },
                "{outcome:?}"
            );
            assert_eq!(
                tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, due + 2),
                None,
                "a probe is answered once"
            );
        }
        assert_eq!(tracker.open_episode().map(|e| e.attempts), Some(5));
        assert_eq!(tracker.next_wake(), None, "waiting for the resumed turn");
    }

    /// The resumed turn ending without an answer re-arms the schedule at the
    /// next attempt's interval; a turn end before the prompt was typed does
    /// not.
    #[test]
    fn a_turn_end_after_the_prompt_rearms_the_schedule() {
        let mut tracker = opened_at(scaled(1000), 0);
        let (_, probe_id) = probe(&mut tracker, 500);
        let (_, decision) =
            tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 510).unwrap();
        assert_eq!(decision, ProbeDecision::TypePrompt);
        assert_eq!(tracker.observe_at(&turn_ended(), 520), None);
        assert_eq!(tracker.next_wake(), None, "the prompt is not typed yet");
        assert!(tracker.prompt_sent_at(1_010));
        assert!(!tracker.prompt_sent_at(1_011), "typed once");
        assert_eq!(tracker.next_wake(), None, "the resumed turn runs");
        assert_eq!(tracker.observe_at(&turn_ended(), 3_000), None);
        assert_eq!(
            tracker.next_wake(),
            Some(4_000),
            "attempt 2 waits 1 s from the turn's end"
        );
        let (attempt, _) = probe(&mut tracker, 4_000);
        assert_eq!(attempt, 2);
    }

    /// An `answered` end of the episode's sequence is its LLM traffic
    /// succeeding: it closes the episode, also when it arrives just after
    /// the episode opened (the race between the proxy's notice and the
    /// turn's end). Another sequence's end does not, and nor does a
    /// `failed` notice, which leaves the episode open for the next probe
    /// (the manager's design, anti-halting-mgr, 2026-12-05).
    #[test]
    fn an_answer_ending_the_sequence_closes_the_episode() {
        let mut tracker = opened_at(scaled(1000), 100);
        let closed = resume_event(tracker.observe_at(&ended("seq", "answered"), 101));
        assert_eq!(closed.state, OVERLOAD_RESUME_STATE_CLOSED.as_bytes());
        assert_eq!(closed.reason, b"llm_traffic_succeeded");
        assert_eq!(
            (closed.episode_id.as_slice(), closed.attempts),
            (&b"seq#1"[..], 0)
        );
        assert!(tracker.open_episode().is_none());

        let mut tracker = opened_at(scaled(1000), 0);
        assert_eq!(tracker.observe_at(&ended("other", "answered"), 1), None);
        assert_eq!(
            tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_FAILED, 1, 60), 2),
            None
        );
        assert!(tracker.open_episode().is_some(), "still open");
        let (_, probe_id) = probe(&mut tracker, 500);
        tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 501);
        assert!(tracker.prompt_sent_at(1_000));
        let closed = resume_event(tracker.observe_at(&ended("seq", "answered"), 2_000));
        assert_eq!(
            (closed.reason.as_slice(), closed.attempts),
            (&b"llm_traffic_succeeded"[..], 1),
            "the resumed turn's answer closes it"
        );
    }

    /// Closing is idempotent: a closed episode writes no second close for
    /// any reason, and later events neither close nor wake it.
    #[test]
    fn closing_is_idempotent() {
        let mut tracker = opened_at(scaled(1000), 0);
        let closed = resume_event(tracker.close_at(EpisodeCloseReason::SessionEnded, 5));
        assert_eq!(closed.reason, b"session_ended");
        assert_eq!(tracker.close_at(EpisodeCloseReason::SessionEnded, 6), None);
        assert_eq!(tracker.close_for_human_input(7), None);
        assert_eq!(tracker.observe_at(&ended("seq", "answered"), 8), None);
        assert_eq!(tracker.wake_at(u64::MAX), None);
        assert_eq!(tracker.next_wake(), None);
    }

    /// A wake waits for its probe's answer for `first_interval`, never
    /// longer than 60 s.
    #[test]
    fn a_probe_waits_first_interval_capped_at_a_minute() {
        let config = |first_secs: u64| OverloadResumeConfig {
            first_interval: Duration::from_secs(first_secs),
            max_interval: Duration::from_secs(first_secs.max(900)),
            ..OverloadResumeConfig::default()
        };
        assert_eq!(config(120).probe_timeout(), Duration::from_secs(60));
        assert_eq!(config(60).probe_timeout(), Duration::from_secs(60));
        assert_eq!(config(5).probe_timeout(), Duration::from_secs(5));
        assert_eq!(
            OverloadResumeConfig {
                first_interval: Duration::from_millis(400),
                ..OverloadResumeConfig::default()
            }
            .probe_timeout(),
            Duration::from_millis(400),
            "a scaled schedule scales the wait"
        );
    }

    /// Each outcome the recorder's client reports is the tracker's outcome
    /// of the same name; only `recovered` types the prompt.
    #[test]
    fn the_client_outcomes_map_one_to_one() {
        use ah_core::expected_events_client::OverloadProbeOutcome as Wire;
        for (wire, outcome) in [
            (Wire::Recovered, ProbeOutcome::Recovered),
            (Wire::Overloaded, ProbeOutcome::Overloaded),
            (Wire::Failed, ProbeOutcome::Failed),
            (Wire::NoSequence, ProbeOutcome::NoSequence),
            (Wire::Unanswered, ProbeOutcome::Unanswered),
        ] {
            assert_eq!(ProbeOutcome::from(wire), outcome);
        }
    }

    /// A human who types while a probe is in flight closes the episode as
    /// `human_input`; the probe's answer then types nothing.
    #[test]
    fn a_human_closes_the_episode_while_probing() {
        let mut tracker = opened_at(scaled(1000), 0);
        let (_, probe_id) = probe(&mut tracker, 500);
        let closed = resume_event(tracker.close_for_human_input(600));
        assert_eq!(closed.state, OVERLOAD_RESUME_STATE_CLOSED.as_bytes());
        assert_eq!(
            (closed.reason.as_slice(), closed.attempts),
            (&b"human_input"[..], 1)
        );
        assert_eq!(
            tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 700),
            None,
            "no prompt after the human"
        );
        assert!(!tracker.prompt_sent_at(800));
        assert_eq!(tracker.next_wake(), None);
    }

    /// The monitor tells its driver when an observed event changes the
    /// schedule: the episode opens, the resumed turn's end re-arms the next
    /// wake, the sequence's answer closes the episode. An event that changes
    /// nothing (a hand-off arming the trigger, a turn end with nothing armed)
    /// does not wake the driver, and nor do the driver's own transitions.
    #[test]
    fn the_monitor_signals_each_schedule_change_it_observes() {
        let monitor = OverloadResumeMonitor::new(scaled(5));
        let mut schedule = monitor.subscribe_schedule();
        let mut changed = || {
            let changed = schedule.has_changed().expect("the monitor holds the sender");
            schedule.mark_unchanged();
            changed
        };
        assert_eq!(
            monitor.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 0),
            None
        );
        assert!(!changed(), "arming the trigger schedules nothing");
        assert!(monitor.observe_at(&turn_ended(), 10).is_some());
        assert!(changed(), "the episode opened: its first wake is due");
        assert_eq!(
            monitor.with_tracker(|tracker| tracker.next_wake()),
            Some(510)
        );

        let probe_id = monitor
            .with_tracker(|tracker| tracker.wake_at(510))
            .expect("the wake is due")
            .probe_id;
        monitor.with_tracker(|tracker| {
            tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 520);
            tracker.prompt_sent_at(1_020)
        });
        assert!(!changed(), "the driver's own steps signal nothing");
        assert_eq!(monitor.observe_at(&turn_ended(), 2_000), None);
        assert!(changed(), "the resumed turn's end re-armed the schedule");
        assert_eq!(
            monitor.with_tracker(|tracker| tracker.next_wake()),
            Some(3_000),
            "attempt 2, 1 s after the turn's end"
        );
        assert_eq!(monitor.observe_at(&turn_ended(), 2_100), None);
        assert!(!changed(), "a turn end that changes nothing");
        assert!(monitor.observe_at(&ended("seq", "answered"), 2_200).is_some());
        assert!(changed(), "the episode closed");
    }

    /// D6: a silence the overload explains links to it instead of raising
    /// a second alarm (`specs/Halt-Discovery.md` → "The silence
    /// detector"). While an episode is open, every class but
    /// `awaiting_tool` links to the episode: the session is stopped on the
    /// overload and the episode is resuming it, whereas a resumed turn
    /// stuck in a tool is a halt of its own. Before the turn ends, a
    /// request held in flight (`awaiting_upstream`) links to the held
    /// sequence, which the proxy is still holding; no other class does,
    /// since nothing is resuming that session yet. Nothing links once the
    /// sequence ended, and nothing links without one.
    #[test]
    fn a_silence_links_to_the_open_episode_or_the_held_sequence() {
        let classes = [
            "awaiting_upstream",
            "awaiting_tool",
            "error_returned",
            "turn_ended",
        ];
        let links =
            |tracker: &OverloadResumeTracker| classes.map(|class| tracker.silence_link(class, 10));
        let mut tracker = OverloadResumeTracker::new(scaled(1000));
        assert_eq!(links(&tracker), [None, None, None, None], "nothing held");

        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1);
        let sequence = Some("overload-sequence:seq".to_string());
        assert_eq!(
            links(&tracker),
            [sequence.clone(), None, None, None],
            "the held sequence explains a request in flight only"
        );
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_FAILED, 1, 60), 2);
        assert_eq!(
            links(&tracker),
            [sequence, None, None, None],
            "a failed notice leaves the sequence open"
        );

        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 2, 70), 3);
        opened(tracker.observe_at(&turn_ended(), 4));
        let episode = Some("overload-resume:seq#1".to_string());
        assert_eq!(
            links(&tracker),
            [episode.clone(), None, episode.clone(), episode],
            "the open episode explains every class but awaiting_tool"
        );

        resume_event(tracker.observe_at(&ended("seq", "answered"), 5));
        assert_eq!(
            links(&tracker),
            [None, None, None, None],
            "the answer ended the sequence and closed the episode"
        );
    }

    /// The held sequence is tracked with the resume off too: the proxy
    /// holds the turn whatever the recorder does after it.
    #[test]
    fn the_held_sequence_links_with_the_resume_off() {
        let mut tracker = OverloadResumeTracker::new(scaled(0));
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 1);
        assert_eq!(
            tracker.silence_link("awaiting_upstream", 10).as_deref(),
            Some("overload-sequence:seq")
        );
        tracker.observe_at(&ended("seq", "answered"), 2);
        assert_eq!(tracker.silence_link("awaiting_upstream", 10), None);
    }

    /// D6: the monitor tells its exhaustion subscribers of an episode that
    /// closed as `attempts_exhausted`, once, on either path that closes
    /// one: the last wake's probe (the driver, through `with_tracker`) and
    /// the last resumed turn ending without an answer (`observe`). Any
    /// other close tells them nothing.
    #[test]
    fn the_monitor_reports_each_exhausted_episode_once() {
        // The last wake's probe.
        let monitor = OverloadResumeMonitor::new(scaled(1));
        let mut exhausted = monitor.subscribe_exhaustion();
        monitor.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 0);
        monitor.observe_at(&turn_ended(), 0);
        let probe_id = monitor.with_tracker(|tracker| tracker.wake_at(500)).unwrap().probe_id;
        monitor.with_tracker(|tracker| {
            tracker.probe_result_at(probe_id, ProbeOutcome::Overloaded, 501)
        });
        let episode = exhausted.try_recv().expect("the exhausted episode is reported");
        assert_eq!(
            (episode.id.as_str(), episode.attempts, episode.state),
            (
                "seq#1",
                1,
                EpisodeState::Closed(EpisodeCloseReason::AttemptsExhausted)
            )
        );
        monitor.with_tracker(|tracker| tracker.close_at(EpisodeCloseReason::SessionEnded, 600));
        assert!(exhausted.try_recv().is_err(), "reported once");

        // The last resumed turn ending without an answer.
        let monitor = OverloadResumeMonitor::new(scaled(1));
        let mut exhausted = monitor.subscribe_exhaustion();
        monitor.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 0);
        monitor.observe_at(&turn_ended(), 0);
        let probe_id = monitor.with_tracker(|tracker| tracker.wake_at(500)).unwrap().probe_id;
        monitor.with_tracker(|tracker| {
            tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 501);
            tracker.prompt_sent_at(600)
        });
        assert!(exhausted.try_recv().is_err(), "the prompt is no exhaustion");
        resume_event(monitor.observe_at(&turn_ended(), 2_000));
        assert_eq!(
            exhausted.try_recv().expect("reported").id,
            "seq#1",
            "the resumed turn ended without an answer and no attempt is left"
        );
        assert!(exhausted.try_recv().is_err(), "reported once");

        // Other closes report nothing.
        for close in [
            EpisodeCloseReason::LlmTrafficSucceeded,
            EpisodeCloseReason::HumanInput,
            EpisodeCloseReason::SessionEnded,
        ] {
            let monitor = OverloadResumeMonitor::new(scaled(3));
            let mut exhausted = monitor.subscribe_exhaustion();
            monitor.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 0);
            monitor.observe_at(&turn_ended(), 0);
            monitor.with_tracker(|tracker| tracker.close_at(close, 10));
            assert!(exhausted.try_recv().is_err(), "{close:?}");
        }
    }

    /// D6b: the proxy's hand-off notice and the agent's turn end reach the
    /// recorder by different routes (the notification socket; the agent's
    /// session file, hooks or activity channel), so the turn's end can be
    /// written first although the hand-off preceded it. Seen with Codex
    /// 0.167.1 through the request-rewriting proxy: the proxy sent the
    /// hand-off at 701 ms, the recorder read Codex's `task_complete` at 729
    /// ms and the notice at 730 ms, and no episode opened. The handed-back
    /// request waited 50 ms of backoff, so had it begun after the turn's
    /// end its notice could not have been read within 50 ms of it: it is
    /// that turn's, and it opens the episode when it is read, once.
    #[test]
    fn a_handoff_read_after_the_turn_end_it_preceded_opens_the_episode() {
        let mut tracker = OverloadResumeTracker::default();
        assert_eq!(
            tracker.observe_at(&turn_ended(), 1_729),
            None,
            "nothing is armed yet"
        );
        let event = opened(tracker.observe_at(&handoff_waited("seq", 1, 160, 50), 1_730));
        assert_eq!(
            event.reason,
            OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF.as_bytes()
        );
        assert_eq!(
            (
                event.episode_id.as_slice(),
                event.sequence_id.as_slice(),
                event.handoffs,
                event.held_ms,
                event.timestamp
            ),
            (&b"seq#1"[..], &b"seq"[..], 1, 160, 1_730)
        );
        assert_eq!(
            tracker.observe_at(&turn_ended(), 1_731),
            None,
            "the same stop, reported again"
        );
        assert_eq!(tracker.open_episode().map(|e| e.id.as_str()), Some("seq#1"));
    }

    /// A hand-off read no sooner after a turn end than its request waited
    /// may belong to a later turn: it arms the trigger, and that turn's own
    /// end opens the episode. A new turn the recorder began in between (a
    /// human's input, or its own resume prompt) also makes a late hand-off
    /// arm only: the turn it may have preceded is not resumed while the new
    /// one runs.
    #[test]
    fn a_handoff_of_a_later_turn_only_arms_the_trigger() {
        let mut tracker = OverloadResumeTracker::default();
        tracker.observe_at(&turn_ended(), 1_000);
        assert_eq!(
            tracker.observe_at(&handoff_waited("seq", 1, 50, 50), 1_050),
            None
        );
        assert!(tracker.open_episode().is_none());
        assert_eq!(
            opened(tracker.observe_at(&turn_ended(), 2_000)).episode_id,
            b"seq#1"
        );

        let mut tracker = OverloadResumeTracker::default();
        tracker.observe_at(&turn_ended(), 1_000);
        tracker.new_turn_at(1_001);
        assert_eq!(
            tracker.observe_at(&handoff_waited("seq", 1, 50, 50), 1_002),
            None,
            "a new turn began since that turn end"
        );
        assert!(tracker.open_episode().is_none());
    }

    /// D6b (manager's design, anti-halting-mgr, 2026-12-09): a held
    /// sequence explains an `awaiting_upstream` silence only while its turn
    /// is within `max_hold` of its start: the proxy holds no turn longer,
    /// so a request silent past it is a provider hang and is raised. On the
    /// recorder's clock, the turn starts when the sequence's first notice
    /// is read less the time the notice says it had held (the proxy's clock
    /// is never compared with the recorder's), and again at each new turn
    /// the recorder begins. With the resume off the recorder declares no
    /// cap, the proxy holds the turn as long as the agent re-sends, and the
    /// link lasts until the sequence ends.
    #[test]
    fn a_held_sequence_explains_a_silence_only_within_max_hold_of_its_turn() {
        let config = |max_attempts| OverloadResumeConfig {
            max_hold: Duration::from_secs(10),
            ..scaled(max_attempts)
        };
        let link = Some("overload-sequence:seq".to_string());
        let mut tracker = OverloadResumeTracker::new(config(1000));
        tracker.observe_at(
            &hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 4_000),
            104_000,
        );
        assert_eq!(tracker.silence_link("awaiting_upstream", 109_999), link);
        assert_eq!(
            tracker.silence_link("awaiting_upstream", 110_000),
            None,
            "max_hold after the sequence began with its first overload"
        );
        tracker.observe_at(
            &hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 2, 9_000),
            109_000,
        );
        assert_eq!(
            tracker.silence_link("awaiting_upstream", 110_000),
            None,
            "a later notice of the same turn does not restart it"
        );
        assert_eq!(tracker.new_turn_at(120_000).as_deref(), Some("seq"));
        // The new turn's own hand-off names the sequence's held time, from
        // its first overload: it does not move the turn's start back there.
        tracker.observe_at(
            &hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 3, 25_000),
            125_000,
        );
        assert_eq!(
            tracker.silence_link("awaiting_upstream", 129_999),
            link,
            "the new turn's hold"
        );
        assert_eq!(tracker.silence_link("awaiting_upstream", 130_000), None);

        let mut off = OverloadResumeTracker::new(config(0));
        off.observe_at(
            &hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 4_000),
            104_000,
        );
        assert_eq!(off.silence_link("awaiting_upstream", 10_000_000), link);
    }

    /// D6b: the recorder tells the proxy of a new turn only for a held
    /// sequence; with none (never one, or it ended) there is nothing whose
    /// hold to restart.
    #[test]
    fn a_new_turn_names_the_held_sequence() {
        let mut tracker = OverloadResumeTracker::default();
        assert_eq!(tracker.new_turn_at(1), None, "nothing held");
        tracker.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 2);
        assert_eq!(tracker.new_turn_at(3).as_deref(), Some("seq"));
        tracker.observe_at(&ended("seq", "answered"), 4);
        assert_eq!(tracker.new_turn_at(5), None, "the answer ended it");
    }

    /// D6b (manager's design, anti-halting-mgr, 2026-12-09): an episode's
    /// schedule spans at most the waits before its `max_attempts` wakes,
    /// plus, for each wake, the probe's longest wait and the longest hold
    /// of the turn its prompt resumes (`max_hold`), plus one `max_interval`
    /// of margin.
    #[test]
    fn the_schedule_span_is_derived_from_the_configuration() {
        let config = OverloadResumeConfig {
            max_hold: Duration::from_secs(5),
            ..scaled(3)
        };
        // Waits 0.5 + 1 + 2 s; probes 3 × 0.5 s; holds 3 × 5 s; margin 2 s.
        assert_eq!(config.abandon_after(), Duration::from_millis(22_000));
        // Waits 120 + 240 + 480 s and 997 × 900 s; probes 1000 × 60 s;
        // holds 1000 × 60 min; margin 900 s.
        assert_eq!(
            OverloadResumeConfig::default().abandon_after(),
            Duration::from_secs(840 + 997 * 900 + 1000 * 60 + 1000 * 3_600 + 900)
        );
        let huge = OverloadResumeConfig {
            max_attempts: u32::MAX,
            max_interval: Duration::MAX,
            first_interval: Duration::from_secs(1),
            ..OverloadResumeConfig::default()
        };
        assert_eq!(huge.abandon_after(), Duration::MAX, "saturates");
    }

    /// D6b: an episode still open when its schedule's span has passed is
    /// one nothing will close (a probe that never came back, a resumed turn
    /// that never ended, a recorder that takes no wakes): it closes as
    /// `abandoned` then, naming its wakes, and a late answer to its probe
    /// types nothing.
    #[test]
    fn an_episode_that_outlives_its_schedule_closes_abandoned() {
        let config = OverloadResumeConfig {
            max_hold: Duration::from_secs(5),
            ..scaled(3)
        };
        let mut tracker = opened_at(config, 1_000);
        assert_eq!(tracker.abandon_due_at(), Some(23_000));
        let (_, probe_id) = probe(&mut tracker, 1_500);
        assert_eq!(tracker.abandon_overdue_at(22_999), None, "not yet");
        let closed = resume_event(tracker.abandon_overdue_at(23_000));
        assert_eq!(closed.state, OVERLOAD_RESUME_STATE_CLOSED.as_bytes());
        assert_eq!(
            (closed.reason.as_slice(), closed.attempts, closed.timestamp),
            (&b"abandoned"[..], 1, 23_000)
        );
        assert!(tracker.open_episode().is_none());
        assert_eq!(tracker.abandon_due_at(), None);
        assert_eq!(tracker.abandon_overdue_at(u64::MAX), None, "once");
        assert_eq!(
            tracker.probe_result_at(probe_id, ProbeOutcome::Recovered, 23_001),
            None,
            "a late answer types nothing"
        );
        let monitor = OverloadResumeMonitor::new(scaled(1));
        monitor.observe_at(&hold("seq", OVERLOAD_HOLD_PHASE_HANDED_OFF, 1, 50), 0);
        monitor.observe_at(&turn_ended(), 0);
        let due = monitor.with_tracker(|tracker| tracker.abandon_due_at()).expect("open");
        assert_eq!(
            resume_event(monitor.abandon_overdue_at(due)).reason,
            b"abandoned"
        );
    }
}
