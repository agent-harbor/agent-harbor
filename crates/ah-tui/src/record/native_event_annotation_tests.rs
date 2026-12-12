// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The annotation stage marks the text of the events the native
//! session-file watcher parses (`specs/Clickable-Identifiers.md` § "The
//! annotation stage", CLK-AREQ4, CLK-AREQ9), on both recorder paths:
//! the direct path (`feed_session_file_event_into_fusion`) and the
//! passthrough watcher path (`forward_native_watcher_event`), on the
//! recording and, for passthrough, on the live event stream the WebUI
//! timeline reads.
//!
//! Nothing is mocked: the stage walks a real temporary workspace, the
//! direct path writes a real AHR that is read back, and the passthrough
//! path's channels are the real ones the recorder and the event forwarder
//! hang on.
use super::{
    AgentExitSignal, FusionConfig, HashMap, PassthroughFeed, annotate_relayed_command_output,
    feed_session_file_event_into_fusion, forward_native_watcher_event,
    fusion_feed_from_session_file_event,
};
use ah_agents::{SessionEntryType, SessionFileEvent};
use ah_core::observed_events::AgentType;
use ah_recorder::{AhrEvent, AhrReader, AhrWriter, PtyEvent, RecordingSession, WriterConfig};
use ah_rest_api_contract::link_map::annotated_event_text;
use ah_rest_api_contract::{SPAN_ACTIVITY, SessionEvent};
use tokio::sync::mpsc;

/// The cited file, which exists in the workspace, and a path that names none.
const CITED: &str = "src/foo.rs";
const MISSING: &str = "src/missing.rs";

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary workspace");
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join(CITED), b"pub fn parse() {}\n").unwrap();
    dir
}

fn agent_message(content: &str) -> SessionFileEvent {
    SessionFileEvent::new(
        "event-1".into(),
        SessionEntryType::AgentMessage {
            content: content.into(),
            is_thinking: false,
        },
        0,
        AgentType::Codex,
    )
}

/// The text each `IdentifierSpans` span of `events` marks, with its target key.
///
/// A batch names the event it annotates by its timestamp; that event is
/// looked up in `corpus` (the live sink carries the batches of an event
/// that reaches the stream by another route).
fn marks(events: &[SessionEvent], corpus: &[SessionEvent]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for event in events {
        let SessionEvent::IdentifierSpans(batch) = event else {
            continue;
        };
        assert_eq!(batch.source, SPAN_ACTIVITY);
        let text = corpus
            .iter()
            .filter(|candidate| candidate.timestamp() == batch.event_timestamp)
            .find_map(annotated_event_text)
            .expect("the batch names an event of the stream, by its timestamp");
        let chars: Vec<char> = text.chars().collect();
        for span in &batch.spans {
            let marked: String = chars[span.start as usize..span.end as usize].iter().collect();
            let key = span.targets.first().map(|t| t.key_str()).unwrap_or_default();
            out.push((marked, key));
        }
    }
    out
}

/// Run `message` through the direct path into a real AHR; returns the
/// recorded events and what the live sink received.
fn direct_path(
    workspace: &std::path::Path,
    with_stage: bool,
    message: &str,
) -> (Vec<SessionEvent>, Vec<SessionEvent>) {
    direct_path_events(workspace, with_stage, &[agent_message(message)])
}

/// Feed `events` on the direct path, in order, then end the recording: what
/// the recording holds and what the live sink got.
fn direct_path_events(
    workspace: &std::path::Path,
    with_stage: bool,
    events: &[SessionFileEvent],
) -> (Vec<SessionEvent>, Vec<SessionEvent>) {
    let tmp = tempfile::tempdir().unwrap();
    let ahr_path = tmp.path().join("out.ahr");
    let writer = AhrWriter::create(&ahr_path, WriterConfig::default()).unwrap();
    let recorder_handle = std::thread::spawn(|| Ok(()));
    let (tx, rx) = mpsc::unbounded_channel::<PtyEvent>();
    drop(tx);
    let killer = Box::new(super::fm1_recorder_fusion_tests::NoopChildKiller)
        as Box<dyn portable_pty::ChildKiller + Send + Sync>;
    let mut session = RecordingSession::new(None, recorder_handle, killer, rx, Some(writer), None);
    session.enable_fusion_buffer(FusionConfig::default());
    let (sink, mut live) = mpsc::unbounded_channel::<SessionEvent>();
    if with_stage {
        let stage = ah_recorder::shared_stage_for_workspace(workspace).expect("a stage");
        session.set_annotation_stage(stage, 24, 80);
        session.set_annotation_sink(sink);
    }
    let mut tool_names: HashMap<String, String> = HashMap::new();
    for event in events {
        feed_session_file_event_into_fusion(&mut session, &mut tool_names, event);
    }
    session.flush_fusion_all().expect("flush the fusion buffer");
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(session.finalize()).expect("finalize the recording");

    let recorded = AhrReader::new(&ahr_path)
        .unwrap()
        .read_all_events()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<SessionEvent>(&payload).ok()
            }
            _ => None,
        })
        .collect();
    let mut streamed = Vec::new();
    while let Ok(event) = live.try_recv() {
        streamed.push(event);
    }
    (recorded, streamed)
}

#[test]
fn test_direct_path_marks_the_native_message_in_the_recording_and_on_the_live_sink() {
    let ws = workspace();
    let message = format!("The parser is defined in {CITED}, not in {MISSING}.");
    let (recorded, streamed) = direct_path(ws.path(), true, &message);
    for (name, events) in [("recording", &recorded), ("live sink", &streamed)] {
        let marked = marks(events, &recorded);
        assert!(
            marked
                .iter()
                .any(|(text, key)| text == CITED && key == &format!("file:{CITED}")),
            "the {name} marks {CITED}: {marked:?}"
        );
        assert!(
            !marked.iter().any(|(text, _)| text.contains("missing.rs")),
            "the {name} does not mark a path that names no file: {marked:?}"
        );
    }
}

/// A tool result that arrives while its call waits in the fusion buffer for
/// its snapshot is written after the call, and its marks after it: a viewer
/// places a batch only on an event it has already seen
/// (`specs/Clickable-Identifiers.md` § "Source-map format"), so a batch
/// written ahead of its event leaves the path unmarked on the Agent Activity
/// card. This is the order a real Codex recording delivers them in: the
/// result is written as soon as the tool returns, before any snapshot.
#[test]
fn test_direct_path_writes_a_held_tool_result_and_its_marks_after_the_call() {
    let ws = workspace();
    let call = SessionFileEvent::new(
        "event-call".into(),
        SessionEntryType::ToolUse {
            tool_name: "exec_command".into(),
            tool_id: Some("call-1".into()),
            args: serde_json::json!({ "cmd": "printf x" }),
        },
        0,
        AgentType::Codex,
    );
    let result = SessionFileEvent::new(
        "event-result".into(),
        SessionEntryType::ToolResult {
            tool_id: "call-1".into(),
            content: format!("Output:\nhelpers live in {CITED}\n"),
            is_error: false,
        },
        0,
        AgentType::Codex,
    );
    let (recorded, _) = direct_path_events(ws.path(), true, &[call, result]);
    let position = |what: &str, found: &dyn Fn(&SessionEvent) -> bool| {
        recorded
            .iter()
            .position(found)
            .unwrap_or_else(|| panic!("the recording holds {what}: {recorded:?}"))
    };
    let call_at = position("the call", &|e| matches!(e, SessionEvent::ToolUse(_)));
    let result_at = position("the result", &|e| matches!(e, SessionEvent::ToolResult(_)));
    let marks_at = position("the result's marks", &|e| {
        matches!(e, SessionEvent::IdentifierSpans(batch)
            if batch.source == SPAN_ACTIVITY && !batch.spans.is_empty())
    });
    assert!(
        call_at < result_at && result_at < marks_at,
        "the call, its result, then the result's marks: call {call_at}, result {result_at}, \
         marks {marks_at}"
    );
    let marked = marks(&recorded, &recorded);
    assert!(
        marked
            .iter()
            .any(|(text, key)| text == CITED && key == &format!("file:{CITED}")),
        "the result's path is marked: {marked:?}"
    );
}

/// Negative controls: a message with nothing to mark, and a recording
/// made without a stage, carry no `IdentifierSpans`.
#[test]
fn test_direct_path_writes_no_marks_without_an_identifier_or_a_stage() {
    let ws = workspace();
    let (recorded, streamed) = direct_path(ws.path(), true, "Nothing here to mark.");
    assert!(
        recorded.iter().any(|e| matches!(e, SessionEvent::Thought(_))),
        "the message itself is recorded"
    );
    assert!(marks(&recorded, &recorded).is_empty() && marks(&streamed, &recorded).is_empty());
    assert!(
        !recorded
            .iter()
            .chain(&streamed)
            .any(|e| matches!(e, SessionEvent::IdentifierSpans(_)))
    );

    let (recorded, _) = direct_path(ws.path(), false, &format!("See {CITED}."));
    assert!(
        recorded.iter().any(|e| matches!(e, SessionEvent::Thought(_))),
        "the message itself is recorded"
    );
    assert!(!recorded.iter().any(|e| matches!(e, SessionEvent::IdentifierSpans(_))));
}

/// Everything one `forward_native_watcher_event` call sent each way.
struct Forwarded {
    recorded: Vec<SessionEvent>,
    live: Vec<SessionEvent>,
}

async fn passthrough_path(
    workspace: &std::path::Path,
    with_stage: bool,
    message: &str,
) -> Forwarded {
    let (feed_tx, mut feed_rx) = mpsc::channel(16);
    let mut feed = PassthroughFeed::new(feed_tx, None);
    if with_stage {
        feed = feed.with_annotation(ah_recorder::shared_stage_for_workspace(workspace));
    }
    let (live_tx, mut live_rx) = mpsc::channel::<SessionEvent>(16);
    let (event, tag, tool_use_id, expects_snapshot) =
        fusion_feed_from_session_file_event(&agent_message(message), &mut HashMap::new())
            .expect("a message is fed to the recording");
    // The REST projection of the same message: what the live sink gets.
    let api_event = event.clone();
    assert!(
        forward_native_watcher_event(
            &feed,
            Some(&live_tx),
            Some(api_event),
            &event,
            tag,
            tool_use_id,
            expects_snapshot,
        )
        .await
    );
    drop(feed);
    drop(live_tx);
    let mut recorded = Vec::new();
    while let Some(fed) = feed_rx.recv().await {
        recorded.push(serde_json::from_slice(&fed.payload).expect("a session event"));
    }
    let mut live = Vec::new();
    while let Some(event) = live_rx.recv().await {
        live.push(event);
    }
    Forwarded { recorded, live }
}

#[tokio::test]
async fn test_passthrough_path_marks_the_native_message_in_the_recording_and_on_the_live_stream() {
    let ws = workspace();
    let message = format!("The parser is defined in {CITED}, not in {MISSING}.");
    let forwarded = passthrough_path(ws.path(), true, &message).await;
    for (name, events) in [
        ("recording", &forwarded.recorded),
        ("live stream", &forwarded.live),
    ] {
        assert!(
            matches!(events.first(), Some(SessionEvent::Thought(_))),
            "the {name} holds the message first, its batches after it"
        );
        let marked = marks(events, events);
        assert!(
            marked
                .iter()
                .any(|(text, key)| text == CITED && key == &format!("file:{CITED}")),
            "the {name} marks {CITED}: {marked:?}"
        );
        assert!(
            !marked.iter().any(|(text, _)| text.contains("missing.rs")),
            "the {name} does not mark a path that names no file: {marked:?}"
        );
    }
}

/// Negative controls: nothing to mark, and a feed without a stage.
#[tokio::test]
async fn test_passthrough_path_writes_no_marks_without_an_identifier_or_a_stage() {
    let ws = workspace();
    for (with_stage, message) in [
        (true, "Nothing here to mark.".to_string()),
        (false, format!("See {CITED}.")),
    ] {
        let forwarded = passthrough_path(ws.path(), with_stage, &message).await;
        assert_eq!(forwarded.recorded.len(), 1, "only the message is recorded");
        assert_eq!(forwarded.live.len(), 1, "only the message is streamed");
        assert!(matches!(forwarded.recorded[0], SessionEvent::Thought(_)));
    }
}

/// The command output that `ah serve`'s command-trace bridge logs reaches the
/// stage through the recorder in front of it (`specs/Clickable-Identifiers.md`
/// § "Where the one filter sits", CLK-AREQ1, CLK-AREQ9): for each traced
/// request the recorder relays, it makes the `Log` event `ah serve` makes
/// (`ah_core::command_trace_log_event`, the one conversion both use) and
/// writes that event's batches, carrying its text, to the recording and the
/// live stream. A chunk that cites no file and a chunk of only whitespace
/// yield nothing.
#[tokio::test]
async fn test_relayed_command_output_is_marked_on_the_recording_and_the_live_stream() {
    use ah_core::task_manager::SessionEvent as CoreEvent;
    let ws = workspace();
    let (feed_tx, mut feed_rx) = mpsc::channel(16);
    let feed = PassthroughFeed::new(feed_tx, None)
        .with_annotation(ah_recorder::shared_stage_for_workspace(ws.path()));
    let (live_tx, mut live_rx) = mpsc::channel::<SessionEvent>(16);
    let (trace_tx, trace_rx) = tokio::sync::broadcast::channel::<CoreEvent>(16);
    let task = tokio::spawn(annotate_relayed_command_output(
        trace_rx,
        feed,
        Some(live_tx),
        None,
    ));

    let ts = chrono::DateTime::from_timestamp_millis(1_700_000_000_123).unwrap();
    let chunk = |text: &str| CoreEvent::CommandChunk {
        execution_id: "42".into(),
        data: text.as_bytes().to_vec(),
        is_stderr: true,
        ts,
    };
    let cited = format!("error: unused at {CITED}:1, not {MISSING}\n");
    for event in [chunk("   \n"), chunk("compiling\n"), chunk(&cited)] {
        trace_tx.send(event).unwrap();
    }
    drop(trace_tx);
    task.await.unwrap();

    // The event `ah serve` stores for the cited chunk.
    let logged = ah_core::command_trace_log_event(&chunk(&cited)).expect("a Log event");
    let SessionEvent::Log(ref log) = logged else {
        panic!("a Log event: {logged:?}");
    };
    let mut recorded = Vec::new();
    while let Some(fed) = feed_rx.recv().await {
        recorded.push(serde_json::from_slice::<SessionEvent>(&fed.payload).unwrap());
    }
    let mut live = Vec::new();
    while let Some(event) = live_rx.recv().await {
        live.push(event);
    }
    for (name, events) in [("recording", &recorded), ("live stream", &live)] {
        assert_eq!(
            events.len(),
            1,
            "one batch, for the cited chunk only, on the {name}: {events:?}"
        );
        let SessionEvent::IdentifierSpans(batch) = &events[0] else {
            panic!("an IdentifierSpans batch on the {name}: {events:?}");
        };
        assert_eq!(batch.source, SPAN_ACTIVITY);
        assert_eq!(
            batch.event_timestamp, log.timestamp,
            "it names the logged event"
        );
        assert_eq!(batch.line_text, log.message, "it carries the logged text");
        let text = String::from_utf8_lossy(&batch.line_text).into_owned();
        let marked: Vec<String> = batch
            .spans
            .iter()
            .map(|s| text.chars().skip(s.start as usize).take((s.end - s.start) as usize).collect())
            .collect();
        assert_eq!(marked, vec![format!("{CITED}:1")], "on the {name}");
    }
    // The other route, the `Log` event itself, stays `ah serve`'s.
    assert!(!recorded.iter().chain(&live).any(|e| matches!(e, SessionEvent::Log(_))));
}

/// The recorder's annotation of relayed command output reads a bounded
/// channel and never holds its sender (`specs/Clickable-Identifiers.md`
/// § "When tracing fails"): output that falls further behind than the bound
/// is skipped, so its lines are unmarked, and the newest output within the
/// bound is still annotated. The channel here holds 4 events (the recorder's
/// holds 1024); 10 cited chunks are relayed before the annotation reads any.
#[tokio::test]
async fn test_relayed_command_output_annotation_skips_what_falls_past_its_bound() {
    use ah_core::task_manager::SessionEvent as CoreEvent;
    let ws = workspace();
    let (feed_tx, mut feed_rx) = mpsc::channel(64);
    let feed = PassthroughFeed::new(feed_tx, None)
        .with_annotation(ah_recorder::shared_stage_for_workspace(ws.path()));
    let (trace_tx, trace_rx) = tokio::sync::broadcast::channel::<CoreEvent>(4);
    let ts = chrono::DateTime::from_timestamp_millis(1_700_000_000_123).unwrap();
    let chunk = |index: usize| CoreEvent::CommandChunk {
        execution_id: "42".into(),
        data: format!("step {index}: see {CITED}:{index}\n").into_bytes(),
        is_stderr: false,
        ts,
    };
    // The relay's sends never wait for the annotation: all ten go out
    // before it runs.
    for index in 0..10 {
        trace_tx.send(chunk(index)).expect("a receiver is subscribed");
    }
    drop(trace_tx);
    annotate_relayed_command_output(trace_rx, feed, None, None).await;

    let mut annotated = Vec::new();
    while let Some(fed) = feed_rx.recv().await {
        let SessionEvent::IdentifierSpans(batch) =
            serde_json::from_slice::<SessionEvent>(&fed.payload).unwrap()
        else {
            continue;
        };
        annotated.push(String::from_utf8_lossy(&batch.line_text).trim_end().to_string());
    }
    let expected: Vec<String> =
        (6..10).map(|index| format!("step {index}: see {CITED}:{index}")).collect();
    assert_eq!(
        annotated, expected,
        "the newest four chunks are annotated and the six older ones skipped"
    );
}

/// The relayed output's annotation ends when the agent exits, while the
/// launcher's bridge, and so its trace broadcast, is still open. The task
/// holds a sender of the recorder's session-event feed, and the recorder
/// finalizes the recording only once every holder has dropped it after its
/// agent exits; the bridge shuts down after the recorder returns. A task that
/// waited for the broadcast to close held every such recording until the
/// recorder's drain deadline (12 s), so `ah agent record --passthrough`
/// under a command-tracing launcher exited 12 s after its agent did.
///
/// The output relayed before the exit is still annotated and written, and
/// both channels are closed once the task ends. Negative control: without
/// the exit, the task keeps waiting while the broadcast is open.
#[tokio::test]
async fn test_relayed_command_output_annotation_ends_when_the_agent_exits() {
    use ah_core::task_manager::SessionEvent as CoreEvent;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let ws = workspace();
    let ts = chrono::DateTime::from_timestamp_millis(1_700_000_000_456).unwrap();
    let cited = CoreEvent::CommandChunk {
        execution_id: "7".into(),
        data: format!("warning: see {CITED}:3\n").into_bytes(),
        is_stderr: false,
        ts,
    };

    for agent_exits in [true, false] {
        let (feed_tx, mut feed_rx) = mpsc::channel(16);
        let feed = PassthroughFeed::new(feed_tx, None)
            .with_annotation(ah_recorder::shared_stage_for_workspace(ws.path()));
        let (live_tx, mut live_rx) = mpsc::channel::<SessionEvent>(16);
        // The launcher's bridge: its broadcast stays open for the whole case.
        let (trace_tx, trace_rx) = tokio::sync::broadcast::channel::<CoreEvent>(16);
        let signal = AgentExitSignal {
            exited: Arc::new(AtomicBool::new(false)),
            notice: Arc::new(tokio::sync::Notify::new()),
        };
        let task = tokio::spawn(annotate_relayed_command_output(
            trace_rx,
            feed,
            Some(live_tx),
            Some(signal.clone()),
        ));

        trace_tx.send(cited.clone()).unwrap();
        // The output relayed before the exit reaches the recording first.
        let fed = tokio::time::timeout(Duration::from_secs(10), feed_rx.recv())
            .await
            .expect("the relayed output is annotated")
            .expect("a batch on the recording");
        assert!(matches!(
            serde_json::from_slice::<SessionEvent>(&fed.payload).unwrap(),
            SessionEvent::IdentifierSpans(_)
        ));

        if agent_exits {
            // A chunk relayed just before the exit, then the exit as the
            // recorder signals it: the flag, then the notice.
            let last = CoreEvent::CommandChunk {
                execution_id: "7".into(),
                data: format!("error: in {CITED}:9\n").into_bytes(),
                is_stderr: true,
                ts,
            };
            trace_tx.send(last).unwrap();
            signal.exited.store(true, Ordering::SeqCst);
            signal.notice.notify_waiters();
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("the task ends on the agent's exit while the bridge is open")
                .unwrap();
            // Both channels are closed: the recorder's wait for its feed ends.
            let mut recorded = 0;
            while let Some(fed) = feed_rx.recv().await {
                assert!(matches!(
                    serde_json::from_slice::<SessionEvent>(&fed.payload).unwrap(),
                    SessionEvent::IdentifierSpans(_)
                ));
                recorded += 1;
            }
            assert_eq!(
                recorded, 1,
                "the chunk relayed before the exit is annotated"
            );
            let mut live = 0;
            while live_rx.recv().await.is_some() {
                live += 1;
            }
            assert_eq!(live, 2, "both chunks reach the live stream");
        } else {
            assert!(
                tokio::time::timeout(Duration::from_millis(500), task).await.is_err(),
                "without the exit the task waits for the open broadcast"
            );
        }
        drop(trace_tx);
    }
}
