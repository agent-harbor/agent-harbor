// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 end-to-end test: drive a REAL recording through the production
//! `PassthroughRecorder`, with the executor-side eager link resolver enabled,
//! and assert the resulting `recording.ahr` contains link-span `RecAgentEvent`
//! records that survive read-back / replay — no new frame kind or sidecar file
//! (`specs/Public/Click-To-Open-File.md`).

#![cfg(unix)]

use ah_recorder::AhrEvent;
use ah_recorder::format::{EVENT_TAG_LINK_SPANS, Record};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_recorder::reader::AhrReader;
use ah_recorder::replay::replay_ahr_file;
use ah_rest_api_contract::SessionEvent;
use std::time::Duration;
use tokio::time::timeout;

/// Link spans persist as AHR `RecAgentEvent` records and stream via the existing
/// events machinery; replaying the AHR reproduces the native TUI and its links
/// with no new frame kind or sidecar file.
#[tokio::test(flavor = "current_thread")]
async fn test_link_spans_persist_as_recagentevent_and_replay() {
    // A real workspace with a resolvable file.
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(ws.path().join("src")).unwrap();
    std::fs::write(ws.path().join("src/foo.rs"), b"// foo\n").unwrap();

    let rec = tempfile::tempdir().unwrap();
    let ahr_path = rec.path().join("recording.ahr");

    // The agent prints a citation of `src/foo.rs`; the recorder's eager filter
    // resolves it against the workspace index and emits link spans into the
    // same AHR alongside the RecData.
    let config = PassthroughRecorderConfig {
        command: "/bin/sh".to_string(),
        args: vec!["-c".into(), "printf 'edit src/foo.rs done\\n'".into()],
        out_file: Some(ahr_path.clone()),
        session_socket_path: None,
        session_socket_grace_period_ms: 0,
        link_resolver_root: Some(ws.path().to_path_buf()),
        ..Default::default()
    };

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let mut recorder = PassthroughRecorder::start(config).await.unwrap();
            timeout(Duration::from_secs(30), recorder.run())
                .await
                .expect("recorder timed out")
                .expect("recorder failed");
        })
        .await;

    // --- Read back: the AHR must contain link-span RecAgentEvent records. ---
    let mut reader = AhrReader::new(&ahr_path).unwrap();
    let records = reader.read_all_records().unwrap();

    let mut link_events: Vec<SessionEvent> = Vec::new();
    let mut data_text = String::new();
    for record in &records {
        match record {
            Record::AgentEvent(ev) if ev.event_kind_tag == EVENT_TAG_LINK_SPANS => {
                let event: SessionEvent = serde_json::from_slice(&ev.payload)
                    .expect("link-span payload decodes as a SessionEvent");
                link_events.push(event);
            }
            Record::Data(d) => {
                data_text.push_str(&String::from_utf8_lossy(&d.bytes));
            }
            _ => {}
        }
    }

    assert!(
        data_text.contains("src/foo.rs"),
        "recording.ahr RecData reproduces the native output: {data_text:?}"
    );

    let mut resolved_paths: Vec<String> = Vec::new();
    for event in &link_events {
        let SessionEvent::LinkSpans(link) = event else {
            panic!("expected LinkSpans event, got {event:?}");
        };
        assert_eq!(link.source, ah_rest_api_contract::SPAN_TERMINAL);
        for span in &link.spans {
            assert_eq!(span.kind, ah_rest_api_contract::SPAN_TERMINAL);
            for target in &span.targets {
                resolved_paths.push(target.path_str());
            }
        }
    }
    assert!(
        resolved_paths.iter().any(|p| p == "src/foo.rs"),
        "a link span resolved to src/foo.rs: {resolved_paths:?}"
    );

    // --- Replay: the same events (RecData + link spans) come back through the
    // canonical replay read path, reproducing the terminal and its links. ---
    let replay = replay_ahr_file(&ahr_path).unwrap();
    let replay_has_link_event = replay.events.iter().any(|e| {
        matches!(
            e,
            AhrEvent::AgentEvent { event_kind_tag, .. } if *event_kind_tag == EVENT_TAG_LINK_SPANS
        )
    });
    assert!(
        replay_has_link_event,
        "replay reproduces the link-span RecAgentEvent(s) with no extra machinery"
    );
}
