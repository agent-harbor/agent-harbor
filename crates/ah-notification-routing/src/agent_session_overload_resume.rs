// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `overload.resume.exhausted`, the class-1 line of a session whose
//! overload resume gave up (HD-AREQ6, `specs/Halt-Discovery.md` § "The
//! recorder resumes the session" → Stop;
//! `specs/Agent-Notification-Channel.md` § "1. Halting and stall
//! detection").
//!
//! A provider overload the proxy could not absorb stopped the session's
//! turn, and its recorder retried it on a schedule: each wake probed the
//! provider and typed the resume prompt only into a provider that answered.
//! When the episode took its `max_attempts` wakes without the session's LLM
//! traffic succeeding again, the recorder closes it as `attempts_exhausted`
//! and leaves the session as it is. That session is halted with certainty —
//! nothing in Agent Harbor will try it again — so the halt is published
//! once, here, rather than left for the silence detector to rediscover.
//!
//! ## One line per episode
//!
//! The recorder publishes when its overload-resume rule closes an episode
//! as exhausted (`ah_recorder::overload_resume::OverloadResumeMonitor::
//! subscribe_exhaustion`), which happens once per episode. The correlation
//! is the session and the episode ([`overload_resume_exhausted_correlation_id`]),
//! so a later episode of the same session, should the session stop again
//! after a human resumed it, is a new line. Nothing retracts it: the
//! condition it states, that Agent Harbor stopped resuming this session,
//! stays true.
//!
//! ## Only substrate-computed fields
//!
//! The summary names the session, the episode, the wakes taken and how long
//! the proxy had held the turn: every value Agent Harbor computed itself. It
//! carries no provider message, model or prompt text.

use std::time::Duration;

use crate::agent_admission::{AdmissionAllowlist, AdmissionClass};
use crate::agent_event::{EventKind, EventSeverity, NewEvent, NotificationEvent};
use crate::agent_event_queue::QueueError;
use crate::agent_session_producers::{AgentSessionProgress, human_duration};

/// `overload.resume.exhausted` — a session a provider overload stopped took
/// every scheduled resume attempt and was not resumed.
pub const OVERLOAD_RESUME_EXHAUSTED: &str = "overload.resume.exhausted";

/// The validated [`EventKind`] for [`OVERLOAD_RESUME_EXHAUSTED`].
///
/// # Panics
///
/// Never in practice: the literal is checked by
/// `the_class_one_kind_is_a_valid_event_kind`.
#[must_use]
pub fn overload_resume_exhausted_kind() -> EventKind {
    EventKind::new(OVERLOAD_RESUME_EXHAUSTED)
        .expect("`overload.resume.exhausted` is a valid event kind")
}

/// Admit `overload.resume.exhausted` into class 1.
///
/// A registrar of its own, following its own detector: the recorder's
/// overload-resume rule, which a process that records no session never runs.
pub fn register_overload_resume_producer(allowlist: &mut AdmissionAllowlist) {
    allowlist.register(
        overload_resume_exhausted_kind(),
        AdmissionClass::HaltingAndStalls,
    );
}

/// The coalescing key of an exhausted episode: the session and the episode.
#[must_use]
pub fn overload_resume_exhausted_correlation_id(subject_session: &str, episode_id: &str) -> String {
    format!("overload_resume:{subject_session}:{episode_id}")
}

/// One exhausted overload-resume episode, as the recorder hands it to the
/// channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverloadResumeExhausted {
    /// The episode (`<sequence id>#<n>`), as its AHR events name it.
    pub episode_id: String,
    /// The scheduled wakes it took: `max_attempts`.
    pub attempts: u32,
    /// How long the proxy had held the stopped turn at its last hand-off.
    pub held: Duration,
}

/// Compose the `summary` of an `overload.resume.exhausted` event, from
/// substrate-computed fields only (module docs).
#[must_use]
pub fn overload_resume_exhausted_summary(
    subject_session: &str,
    exhausted: &OverloadResumeExhausted,
) -> String {
    let wakes = if exhausted.attempts == 1 {
        "wake"
    } else {
        "wakes"
    };
    format!(
        "session {subject_session} stopped on a provider overload (held {} before it was handed \
         back) and Agent Harbor gave up resuming it after {} {wakes} (episode {}): the provider \
         never answered a probe in time to resume it, and the session is left as it is",
        human_duration(exhausted.held),
        exhausted.attempts,
        exhausted.episode_id,
    )
}

/// The event an exhausted episode publishes: `trust: substrate`, a warning,
/// correlated per session and episode. No `follow_up`: the episode's AHR
/// events are the record, and there is no process to drive.
#[must_use]
pub fn overload_resume_exhausted_event(
    source: &str,
    subject_session: &str,
    exhausted: &OverloadResumeExhausted,
) -> NewEvent {
    NewEvent::substrate(
        overload_resume_exhausted_kind(),
        EventSeverity::Warning,
        source,
        overload_resume_exhausted_summary(subject_session, exhausted),
    )
    .with_correlation_id(overload_resume_exhausted_correlation_id(
        subject_session,
        &exhausted.episode_id,
    ))
}

impl AgentSessionProgress {
    /// Publish **one** `overload.resume.exhausted` for `exhausted` into
    /// `recipient_session`'s queue, about the session running in
    /// `subject_session`.
    pub async fn publish_overload_resume_exhausted(
        &self,
        org_id: &str,
        recipient_session: &str,
        subject_session: &str,
        exhausted: &OverloadResumeExhausted,
    ) -> Result<NotificationEvent, QueueError> {
        let event = overload_resume_exhausted_event(self.source(), subject_session, exhausted);
        self.queue().append(org_id, recipient_session, event).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_class_one_kind_is_a_valid_event_kind() {
        assert_eq!(
            overload_resume_exhausted_kind().as_str(),
            OVERLOAD_RESUME_EXHAUSTED
        );
    }

    #[test]
    fn the_registrar_admits_the_kind_in_class_one() {
        let mut allowlist = AdmissionAllowlist::new();
        register_overload_resume_producer(&mut allowlist);
        assert_eq!(allowlist.len(), 1);
        assert_eq!(
            allowlist.admit(&overload_resume_exhausted_kind()),
            Ok(AdmissionClass::HaltingAndStalls)
        );
    }
}
