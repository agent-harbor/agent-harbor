// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The overload-resume episodes a recorder that adopts a session finds left
//! open in the recording it continues (HD-AREQ6, `specs/Halt-Discovery.md`
//! → Stop, "An episode nothing will close is `abandoned`"): the runner it
//! replaces in a live upgrade writes no close for them, and this recorder's
//! tracker never saw them, so it closes each as `abandoned` as it starts.
//! The rule is `ah_recorder::overload_resume::adoption`'s; this reads the
//! recording before the writer continues it, and says what it found.

use std::path::Path;

use ah_rest_api_contract::SessionEvent;
use tracing::{info, warn};

/// The `abandoned` closes to record first, for a recorder that adopted the
/// session (`adopted`) and continues the recording at `out_file`. Nothing
/// for a recorder that starts a recording of its own, or has none. A
/// recording that cannot be read closes nothing, and the recorder says so.
pub(crate) fn left_open(out_file: Option<&Path>, adopted: bool) -> Vec<SessionEvent> {
    let Some(path) = out_file.filter(|_| adopted) else {
        return Vec::new();
    };
    let now_ms = super::overload_resume_driver::now_ms();
    match ah_recorder::overload_resume::adoption::abandoned_in_recording(path, now_ms) {
        Ok(closes) => {
            if !closes.is_empty() {
                info!(
                    count = closes.len(),
                    "closing the overload-resume episodes the recorder before this one left \
                     open as abandoned"
                );
            }
            closes
        }
        Err(error) => {
            warn!(
                %error,
                path = %path.display(),
                "could not read the adopted recording for open overload-resume episodes; \
                 none is closed"
            );
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    //! Over a real AHR file written by the recorder's own writer. No mocks.

    use super::*;

    /// Write `events` as an AHR recording at `path`.
    fn write_recording(path: &Path, events: &[SessionEvent]) {
        let mut writer = ah_recorder::AhrWriter::create(path, ah_recorder::WriterConfig::default())
            .expect("writer");
        for (index, event) in events.iter().enumerate() {
            writer
                .append_record(ah_recorder::Record::AgentEvent(
                    ah_recorder::format::RecAgentEvent::new(
                        ah_recorder::now_ns(),
                        u32::try_from(index).expect("few events"),
                        ah_recorder::format::session_event_kind_tag(event),
                        serde_json::to_vec(event).expect("json"),
                    ),
                ))
                .expect("append");
        }
    }

    /// Only a recorder that adopted the session reads the recording it
    /// continues: it closes the episode left open there as `abandoned`. A
    /// recorder that starts its own recording, one with no recording, and
    /// one whose recording cannot be read close nothing.
    #[test]
    fn only_an_adopted_recording_is_read_for_episodes_left_open() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.ahr");
        write_recording(
            &path,
            &[SessionEvent::overload_resume(
                "seq#1",
                ah_rest_api_contract::OVERLOAD_RESUME_STATE_OPENED,
                ah_rest_api_contract::OVERLOAD_RESUME_OPENED_TURN_ENDED_AFTER_HANDOFF,
                "seq",
                1,
                50,
                10,
            )],
        );
        assert!(left_open(Some(&path), false).is_empty(), "not adopted");
        assert!(left_open(None, true).is_empty(), "no recording");
        let closes = left_open(Some(&path), true);
        assert_eq!(closes.len(), 1, "{closes:?}");
        assert!(
            matches!(&closes[0], SessionEvent::OverloadResume(closed)
                if closed.episode_id == b"seq#1" && closed.reason == b"abandoned"),
            "{closes:?}"
        );
        let unreadable = dir.path().join("unreadable.ahr");
        std::fs::write(&unreadable, b"not an AHR recording").expect("write");
        assert!(left_open(Some(&unreadable), true).is_empty());
    }
}
