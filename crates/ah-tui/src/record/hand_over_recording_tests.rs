// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ICH1 D0: the events the live anti-halting monitor sends when a command
//! is handed to a person, and when it comes back, are recorded with the
//! session the way its other monitor events are
//! ([`super::record_anti_halting_event`]): in the AHR, as session info,
//! and to the daemon, which uploads them to the hub.
//!
//! Layer: a real [`RecordingSession`] writing a real AHR file, read back
//! with the real [`AhrReader`]. The daemon end is a `Vec` behind the
//! recorder's own [`super::SessionEventSink`] seam, standing in for the
//! daemon forwarder: what matters here is that these events are handed to
//! it, since the daemon writes and uploads the session events it receives
//! without looking at their kind (`ah-server`'s recorder connection drops
//! only runner reports and frame carriers). The events are the
//! ones `ah-agents`' monitor builds from a real hand-over
//! (`live_anti_halting`'s
//! `test_a_hand_over_and_its_returns_are_recorded_as_session_events`).
//!
//! A file of its own to keep `record.rs` under the repository's file-size
//! limit; it reaches the recorder through `super`.

use super::fm1_recorder_fusion_tests::NoopChildKiller;
use ah_recorder::{AhrEvent, AhrReader, AhrWriter, PtyEvent, RecordingSession, WriterConfig};
use ah_rest_api_contract::types::SessionEvent;
use ah_rest_api_contract::{CommandReturnOutcome, HandedOverCommandFields};

/// What the recorder hands the daemon.
struct DaemonEvents(Vec<SessionEvent>);

impl super::SessionEventSink for DaemonEvents {
    fn deliver(&mut self, event: SessionEvent) {
        self.0.push(event);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn test_hand_over_events_are_recorded_and_sent_to_the_daemon() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let ahr_path = tmp.path().join("out.ahr");
    let writer = AhrWriter::create(&ahr_path, WriterConfig::default()).expect("AHR writer");
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<PtyEvent>();
    drop(tx);
    let session = RecordingSession::new(
        None,
        std::thread::spawn(|| Ok(())),
        Box::new(NoopChildKiller) as Box<dyn portable_pty::ChildKiller + Send + Sync>,
        rx,
        Some(writer),
        None,
    );
    let lines = vec!["Password:".to_string()];
    let over = SessionEvent::command_handed_to_person(
        "ses-d0",
        HandedOverCommandFields {
            id: "cmd-1",
            command_line: "sudo true",
            classification: "interactive",
            reason: "Password:",
            last_output: &lines,
        },
        1_764_800_000_123,
    );
    let back = SessionEvent::command_returned(
        "cmd-1",
        CommandReturnOutcome::HandedBack,
        None,
        &lines,
        1_764_800_001_000,
    );
    let mut daemon = DaemonEvents(Vec::new());
    let mut event_idx = 0u32;
    for event in [over.clone(), back.clone()] {
        super::record_anti_halting_event(&session, &mut daemon, &mut event_idx, event).await;
    }
    session.finalize().await.expect("finalize the recording");

    assert_eq!(
        daemon.0,
        vec![over.clone(), back.clone()],
        "sent to the daemon"
    );
    let recorded: Vec<(u8, SessionEvent)> = AhrReader::new(&ahr_path)
        .expect("open the AHR")
        .read_all_events()
        .expect("read the AHR")
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent {
                event_kind_tag,
                payload,
                ..
            } => serde_json::from_slice::<SessionEvent>(&payload)
                .ok()
                .map(|event| (event_kind_tag, event)),
            _ => None,
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            (super::EVENT_TAG_SESSION_INFO, over),
            (super::EVENT_TAG_SESSION_INFO, back)
        ],
        "recorded in the AHR, in order, as session info"
    );
}
