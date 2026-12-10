// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Overload-resume episodes a recorder finds left open in the recording it
//! takes over (HD-AREQ6, `specs/Halt-Discovery.md` § "The recorder resumes
//! the session" → Stop).
//!
//! A runner that adopts a session in a live upgrade continues the session's
//! recording (`specs/Live-Upgrades.md` § Stop and resume, step 5: the new
//! runner "opens the `.ahr` for append"), and the runner it replaces writes
//! no close for an open episode, since the hand-over is not the session's
//! end. The new recorder starts with a tracker of its own that has never
//! seen that episode, so nothing would ever close it, and the absorbed
//! overloads that a prompted episode folds
//! (`ah_analytics::PreventedHaltsDerivation`) would stay folded for the rest
//! of the session. The recorder that takes over therefore closes each such
//! episode as [`EpisodeCloseReason::Abandoned`] before it records anything
//! else (the manager's design, anti-halting-mgr, 2026-12-09).

use std::path::Path;

use ah_rest_api_contract::{
    OVERLOAD_RESUME_STATE_CLOSED, OVERLOAD_RESUME_STATE_OPENED, OVERLOAD_RESUME_STATE_WAKE,
    SessionEvent, SessionOverloadResumeEvent,
};

use super::EpisodeCloseReason;

/// The close, at `now_ms`, of every overload-resume episode `events` (a
/// recording's session events, in file order) opened and did not close:
/// [`EpisodeCloseReason::Abandoned`], naming the episode's sequence, its
/// hand-offs and held time as it opened, and the wakes it took.
#[must_use]
pub fn abandoned_episodes<'a>(
    events: impl IntoIterator<Item = &'a SessionEvent>,
    now_ms: u64,
) -> Vec<SessionEvent> {
    // The episodes open so far, in the order they opened, with the last
    // wake each took. A recording holds a handful at most.
    let mut open: Vec<(&SessionOverloadResumeEvent, u32)> = Vec::new();
    for event in events {
        let SessionEvent::OverloadResume(episode) = event else {
            continue;
        };
        let at = open.iter().position(|(opened, _)| opened.episode_id == episode.episode_id);
        if episode.state == OVERLOAD_RESUME_STATE_OPENED.as_bytes() {
            if at.is_none() {
                open.push((episode, 0));
            }
        } else if episode.state == OVERLOAD_RESUME_STATE_WAKE.as_bytes() {
            if let Some(at) = at {
                open[at].1 = open[at].1.max(episode.attempt);
            }
        } else if episode.state == OVERLOAD_RESUME_STATE_CLOSED.as_bytes() {
            if let Some(at) = at {
                open.remove(at);
            }
        }
    }
    open.into_iter()
        .map(|(opened, wakes)| {
            let mut closed = SessionEvent::overload_resume(
                String::from_utf8_lossy(&opened.episode_id).into_owned(),
                OVERLOAD_RESUME_STATE_CLOSED,
                EpisodeCloseReason::Abandoned.as_str(),
                String::from_utf8_lossy(&opened.sequence_id).into_owned(),
                opened.handoffs,
                opened.held_ms,
                now_ms,
            );
            if let SessionEvent::OverloadResume(closed) = &mut closed {
                closed.attempts = wakes;
            }
            closed
        })
        .collect()
}

/// [`abandoned_episodes`] of the recording at `path`, which the caller is
/// about to continue. A recording that does not exist yet has none.
pub fn abandoned_in_recording(path: &Path, now_ms: u64) -> std::io::Result<Vec<SessionEvent>> {
    match crate::llm_traffic::session_events_from_ahr(path) {
        Ok(events) => Ok(abandoned_episodes(&events, now_ms)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    //! Over real contract events and a real AHR file written by the
    //! recorder's own writer. No mocks.

    use super::*;
    use ah_rest_api_contract::{
        OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF, OVERLOAD_RESUME_STATE_CLOSED,
        OVERLOAD_RESUME_STATE_OPENED, OVERLOAD_RESUME_STATE_WAKE, SessionOverloadResumeEvent,
    };

    fn episode(id: &str, state: &str, reason: &str, ts: u64) -> SessionEvent {
        let sequence = id.split('#').next().unwrap_or(id).to_string();
        SessionEvent::overload_resume(id.to_string(), state, reason, sequence, 2, 363_000, ts)
    }

    fn wake(id: &str, attempt: u32, ts: u64) -> SessionEvent {
        let mut event = episode(id, OVERLOAD_RESUME_STATE_WAKE, "", ts);
        if let SessionEvent::OverloadResume(wake) = &mut event {
            wake.attempt = attempt;
            wake.probe = b"overloaded".to_vec();
        }
        event
    }

    fn closes(events: Vec<SessionEvent>) -> Vec<SessionOverloadResumeEvent> {
        events
            .into_iter()
            .map(|event| match event {
                SessionEvent::OverloadResume(event) => event,
                other => panic!("expected an OverloadResume close, got {other:?}"),
            })
            .collect()
    }

    /// The predecessor's history: one episode a human closed, and a second
    /// one still open after two wakes.
    fn history() -> Vec<SessionEvent> {
        let opened = OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF;
        vec![
            episode("seq-a#1", OVERLOAD_RESUME_STATE_OPENED, opened, 10),
            episode("seq-a#1", OVERLOAD_RESUME_STATE_CLOSED, "human_input", 20),
            episode("seq-b#2", OVERLOAD_RESUME_STATE_OPENED, opened, 30),
            wake("seq-b#2", 1, 40),
            wake("seq-b#2", 2, 50),
        ]
    }

    /// Only the episode left open is closed, as `abandoned`, naming its
    /// sequence, hand-offs and held time and the wakes it took; a closed
    /// one is left alone, and a history with none open closes nothing.
    #[test]
    fn an_episode_left_open_closes_abandoned() {
        let closed = closes(abandoned_episodes(&history(), 9_000));
        assert_eq!(closed.len(), 1, "{closed:?}");
        let closed = &closed[0];
        assert_eq!(closed.state, OVERLOAD_RESUME_STATE_CLOSED.as_bytes());
        assert_eq!(closed.reason, b"abandoned");
        assert_eq!(closed.episode_id, b"seq-b#2");
        assert_eq!(closed.sequence_id, b"seq-b");
        assert_eq!(
            (
                closed.handoffs,
                closed.held_ms,
                closed.attempts,
                closed.timestamp
            ),
            (2, 363_000, 2, 9_000)
        );
        assert!(abandoned_episodes(&history()[..2], 9_000).is_empty());
    }

    /// The recording on disk is read for them: an AHR file the recorder's
    /// writer wrote with an episode left open yields its close; a recording
    /// that does not exist yet yields none.
    #[test]
    fn a_recording_is_read_for_the_episodes_it_left_open() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.ahr");
        {
            let mut writer =
                crate::AhrWriter::create(&path, crate::WriterConfig::default()).expect("writer");
            for (index, event) in history().iter().enumerate() {
                writer
                    .append_record(crate::Record::AgentEvent(
                        crate::format::RecAgentEvent::new(
                            crate::now_ns(),
                            u32::try_from(index).expect("small"),
                            crate::format::session_event_kind_tag(event),
                            serde_json::to_vec(event).expect("json"),
                        ),
                    ))
                    .expect("append");
            }
        }
        let closed = closes(abandoned_in_recording(&path, 9_000).expect("read"));
        assert_eq!(
            closed.iter().map(|event| event.episode_id.as_slice()).collect::<Vec<_>>(),
            vec![&b"seq-b#2"[..]]
        );
        assert!(
            abandoned_in_recording(&dir.path().join("absent.ahr"), 9_000)
                .expect("an absent recording is not an error")
                .is_empty()
        );
    }
}
