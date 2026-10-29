// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of [`CopilotChatSessionWatcher`] over the synthetic sessions of
//! [`crate::copilot_chat_session::fixture`]. No real VS Code data is read.

use std::io::Write as _;

use anyhow::Context as _;

use tokio::sync::mpsc;
use uuid::Uuid;

use super::*;
use crate::copilot_chat_session::fixture::{self, SESSION_ID};
use crate::session_watchers::{
    DEFAULT_POLL_INTERVAL, SessionFileEvent, SessionFileWatcher, infer_agent_type_from_path,
    read_complete_session_file,
};

/// A per-test log under `target/test-logs/copilot-chat-session-watcher`,
/// quiet unless the test fails (`failure_hint` names it).
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> anyhow::Result<Self> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/copilot-chat-session-watcher");
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create {}", directory.display()))?;
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&path, format!("test={test_name}\n"))
            .with_context(|| format!("create {}", path.display()))?;
        Ok(Self { path })
    }

    fn append(&self, content: impl AsRef<str>) -> anyhow::Result<()> {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path)?;
        writeln!(file, "{}", content.as_ref())?;
        Ok(())
    }

    fn failure_hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// Every file under `dir` with its bytes, sorted.
fn listing(dir: &Path) -> anyhow::Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = std::fs::read(&path)?;
                files.push((path, bytes));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Read a whole session once, as `ah session-file inspect` does.
async fn read_all(path: &Path) -> Vec<SessionFileEvent> {
    let mut watcher = CopilotChatSessionWatcher::new(path.to_path_buf());
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        read_complete_session_file(&mut watcher),
    )
    .await
    .expect("the complete read finishes")
    .expect("the complete read succeeds")
}

/// The conversation events (not the `Unknown` that keep ignored records).
fn conversation(events: &[SessionFileEvent]) -> Vec<SessionEntryType> {
    events
        .iter()
        .map(|event| event.entry_type.clone())
        .filter(|entry| !matches!(entry, SessionEntryType::Unknown { .. }))
        .collect()
}

fn expected_conversation() -> Vec<SessionEntryType> {
    vec![
        SessionEntryType::UserMessage {
            content: "Rename the helper\n[attachment: file lib.rs /synthetic/workspace/lib.rs]"
                .to_string(),
        },
        SessionEntryType::AgentMessage {
            content: "Looking at `/synthetic/workspace/lib.rs` now.".to_string(),
            is_thinking: false,
        },
        SessionEntryType::AgentMessage {
            content: "Synthetic reasoning.".to_string(),
            is_thinking: true,
        },
        // The invocation part pairs with the model's call: its exact
        // arguments and the prompt-tsx result's text.
        SessionEntryType::ToolUse {
            tool_name: "copilot_readFile".to_string(),
            tool_id: Some("view-call-1".to_string()),
            args: json!({"filePath": "/synthetic/workspace/lib.rs"}),
        },
        SessionEntryType::ToolResult {
            tool_id: "view-call-1".to_string(),
            content: "fn helper() {}\n// end".to_string(),
            is_error: false,
        },
        SessionEntryType::AgentMessage {
            content: "Done.".to_string(),
            is_thinking: false,
        },
        SessionEntryType::UserMessage {
            content: "Run the tests".to_string(),
        },
        // No model rounds: the part's own input and output.
        SessionEntryType::ToolUse {
            tool_name: "run_in_terminal".to_string(),
            tool_id: Some("view-call-2".to_string()),
            args: json!({"command": "cargo test"}),
        },
        SessionEntryType::ToolResult {
            tool_id: "view-call-2".to_string(),
            content: "synthetic ok".to_string(),
            is_error: false,
        },
    ]
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_flat_session_converts_every_request_response_and_tool_call() -> anyhow::Result<()> {
    let log = TestLog::new("a_flat_session_converts_every_request_response_and_tool_call")?;
    let dir = tempfile::tempdir()?;
    let user = fixture::user_dir(dir.path(), "Code");
    let path = fixture::write_workspace_session(&user, "w1", false);
    let events = read_all(&path).await;
    for event in &events {
        log.append(format!("{:?}", event.entry_type))?;
    }
    let SessionEntryType::SessionHeader {
        session_id,
        cwd,
        metadata,
    } = &events[0].entry_type
    else {
        panic!(
            "the first event is the session header; {}",
            log.failure_hint()
        );
    };
    assert_eq!(session_id, SESSION_ID, "{}", log.failure_hint());
    assert_eq!(cwd, "/synthetic/workspace", "{}", log.failure_hint());
    assert_eq!(
        metadata["title"],
        "Synthetic title",
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        metadata["model"],
        "copilot/synthetic-model",
        "{}",
        log.failure_hint()
    );
    assert_eq!(metadata["store_format"], "json", "{}", log.failure_hint());
    assert_eq!(
        conversation(&events[1..]),
        expected_conversation(),
        "{}",
        log.failure_hint()
    );
    // The request's own time.
    let user_message = events
        .iter()
        .find(|event| matches!(event.entry_type, SessionEntryType::UserMessage { .. }))
        .expect("a user message");
    assert_eq!(
        user_message.detected_at.timestamp_millis(),
        1_767_225_600_000,
        "{}",
        log.failure_hint()
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_mutation_log_replays_to_the_same_conversation_as_the_flat_file() -> anyhow::Result<()> {
    let log = TestLog::new("a_mutation_log_replays_to_the_same_conversation_as_the_flat_file")?;
    let dir = tempfile::tempdir()?;
    let user = fixture::user_dir(dir.path(), "Code - Insiders");
    let path = fixture::write_workspace_session(&user, "w1", true);
    let events = read_all(&path).await;
    for event in &events {
        log.append(format!("{:?}", event.entry_type))?;
    }
    let SessionEntryType::SessionHeader { metadata, .. } = &events[0].entry_type else {
        panic!(
            "the first event is the session header; {}",
            log.failure_hint()
        );
    };
    // The title the log set after its initial state.
    assert_eq!(
        metadata["title"],
        "Synthetic title",
        "{}",
        log.failure_hint()
    );
    assert_eq!(metadata["store_format"], "jsonl", "{}", log.failure_hint());
    assert_eq!(
        conversation(&events[1..]),
        expected_conversation(),
        "{}",
        log.failure_hint()
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn every_record_not_converted_has_a_documented_reason_or_is_unknown() -> anyhow::Result<()> {
    let log = TestLog::new("every_record_not_converted_has_a_documented_reason_or_is_unknown")?;
    let dir = tempfile::tempdir()?;
    let user = fixture::user_dir(dir.path(), "Code");
    let path = fixture::write_workspace_session(&user, "w1", false);
    let records = CopilotChatSessionWatcher::read_records(&path)?;
    let mut reasons: Vec<(String, Option<&'static str>)> = Vec::new();
    for record in &records {
        let value: Value = serde_json::from_str(&record.json)?;
        let kind = value["type"].as_str().unwrap_or_default().to_string();
        let kind = match value.get("kind").and_then(Value::as_str) {
            Some(part) => format!("{kind}/{part}"),
            None => kind,
        };
        let reason =
            CopilotChatSessionWatcher::no_event_reason(&value).map(|reason| reason.as_str());
        log.append(format!("{kind} {reason:?}"))?;
        if reason.is_some()
            || convert_record(&value)
                .entries
                .iter()
                .any(|entry| matches!(entry, SessionEntryType::Unknown { .. }))
        {
            reasons.push((kind, reason));
        }
    }
    assert_eq!(
        reasons,
        vec![
            (
                "response_part/prepareToolInvocation".to_string(),
                Some("ui-notice")
            ),
            (
                "response_part/textEditGroup".to_string(),
                Some("applied-edit")
            ),
            (
                "response_part/codeblockUri".to_string(),
                Some("applied-edit")
            ),
            ("response_part/undoStop".to_string(), Some("file-history")),
            ("references".to_string(), Some("injected-context")),
            ("response_part/warning".to_string(), Some("error-notice")),
            // A kind the reader does not know is carried as Unknown, with
            // no reason, so the audit counts it as unknown.
            ("response_part/syntheticFutureKind".to_string(), None),
            ("error".to_string(), Some("error-notice")),
        ],
        "{}",
        log.failure_hint()
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn copilot_chat_paths_are_inferred_as_copilot_chat_and_others_are_not() {
    for path in [
        "/h/Library/Application Support/Code/User/workspaceStorage/w/chatSessions/s.json",
        "/h/.config/Code - Insiders/User/workspaceStorage/w/chatSessions/s.jsonl",
        "/h/AppData/Roaming/Code/User/globalStorage/emptyWindowChatSessions/s.json",
    ] {
        assert_eq!(
            infer_agent_type_from_path(Path::new(path)),
            AgentType::CopilotChat,
            "{path}"
        );
    }
    // The Copilot CLI's event log stays the Copilot CLI's.
    assert_eq!(
        infer_agent_type_from_path(Path::new(
            "/h/.copilot/session-state/0c0ffee0-0000-4000-8000-0000000000c1/events.jsonl"
        )),
        AgentType::Copilot
    );
    assert_ne!(
        infer_agent_type_from_path(Path::new(
            "/h/Code/User/workspaceStorage/w/chatEditingSessions/s/state.json"
        )),
        AgentType::CopilotChat
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn reading_a_session_changes_nothing_in_its_store() -> anyhow::Result<()> {
    let log = TestLog::new("reading_a_session_changes_nothing_in_its_store")?;
    let dir = tempfile::tempdir()?;
    let user = fixture::user_dir(dir.path(), "Code");
    let flat = fixture::write_workspace_session(&user, "w1", false);
    let window = flat.parent().and_then(Path::parent).expect("window dir").to_path_buf();
    let before = listing(&window)?;
    let _ = read_all(&flat).await;
    let after = listing(&window)?;
    log.append(format!(
        "{} files before, {} after",
        before.len(),
        after.len()
    ))?;
    assert_eq!(before, after, "{}", log.failure_hint());
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_file_that_is_no_session_is_a_parse_failure_not_a_conversation() -> anyhow::Result<()> {
    let log = TestLog::new("a_file_that_is_no_session_is_a_parse_failure_not_a_conversation")?;
    let dir = tempfile::tempdir()?;
    let sessions = fixture::user_dir(dir.path(), "Code").join("workspaceStorage/w/chatSessions");
    std::fs::create_dir_all(&sessions)?;
    let path = sessions.join("s.json");
    std::fs::write(&path, r#"{"version":3}"#)?;
    let mut watcher = CopilotChatSessionWatcher::new(path.clone());
    let failures = watcher.entry_parse_failures().expect("failures");
    failures.set_quiet(true);
    let events = read_complete_session_file(&mut watcher).await?;
    log.append(format!(
        "{} events, {} failures",
        events.len(),
        failures.count()
    ))?;
    assert!(events.is_empty(), "{}", log.failure_hint());
    assert_eq!(failures.count(), 1, "{}", log.failure_hint());
    Ok(())
}

/// A one-request session document whose response is `response`.
fn live_document(response: Value) -> String {
    json!({
        "version": 3,
        "sessionId": SESSION_ID,
        "creationDate": 1_767_225_600_000_i64,
        "requests": [{
            "requestId": "request-live-1",
            "timestamp": 1_767_225_600_000_i64,
            "message": {"text": "Synthetic prompt"},
            "response": response,
        }],
    })
    .to_string()
}

/// Receive events until one satisfies `done`, then whatever else arrives
/// within a few poll intervals (so that a duplicate would be seen).
async fn receive_until(
    events: &mut mpsc::Receiver<SessionFileEvent>,
    received: &mut Vec<SessionEntryType>,
    done: impl Fn(&SessionEntryType) -> bool,
) -> anyhow::Result<()> {
    let deadline = std::time::Duration::from_secs(30);
    loop {
        let event = tokio::time::timeout(deadline, events.recv())
            .await
            .context("timed out waiting for an event")?
            .context("the watcher ended")?;
        let finished = done(&event.entry_type);
        received.push(event.entry_type);
        if finished {
            break;
        }
    }
    let settle = DEFAULT_POLL_INTERVAL * 4;
    while let Ok(Some(event)) = tokio::time::timeout(settle, events.recv()).await {
        received.push(event.entry_type);
    }
    Ok(())
}

/// FSA2m class M7 review: VS Code rewrites a session while a turn streams.
/// A live watcher emits a markdown run that grew since it was emitted again
/// (whole), and a tool call's result that arrived after the call, and never
/// emits the call, the prompt or the header twice.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_live_watcher_emits_a_grown_markdown_run_and_a_late_tool_result() -> anyhow::Result<()> {
    let log = TestLog::new("a_live_watcher_emits_a_grown_markdown_run_and_a_late_tool_result")?;
    let dir = tempfile::tempdir()?;
    let sessions = fixture::user_dir(dir.path(), "Code").join("workspaceStorage/w1/chatSessions");
    std::fs::create_dir_all(&sessions)?;
    let path = sessions.join(format!("{SESSION_ID}.json"));
    let invocation = |complete: bool| {
        let mut part = json!({
            "kind": "toolInvocationSerialized",
            "toolId": "synthetic_tool",
            "toolCallId": "call-live-1",
            "invocationMessage": {"value": "Running the synthetic tool"},
            "isComplete": complete,
        });
        if complete {
            part["resultDetails"] = json!({
                "input": "{\"query\":\"synthetic\"}",
                "output": [{"type": "embed", "value": "synthetic output"}],
                "isError": false,
            });
        }
        part
    };
    std::fs::write(
        &path,
        live_document(json!([{"value": "Synthetic "}, invocation(false)])),
    )?;

    let mut watcher = CopilotChatSessionWatcher::new(path.clone());
    let mut events = watcher.start(false).await?;
    let mut received = Vec::new();
    receive_until(&mut events, &mut received, |entry| {
        matches!(entry, SessionEntryType::ToolUse { .. })
    })
    .await
    .with_context(|| log.failure_hint())?;

    // The turn goes on: the markdown part streams more text, the call
    // completes, and a closing markdown part follows.
    std::fs::write(
        &path,
        live_document(json!([
            {"value": "Synthetic answer"},
            invocation(true),
            {"value": "Done."},
        ])),
    )?;
    receive_until(&mut events, &mut received, |entry| {
        matches!(entry, SessionEntryType::AgentMessage { content, .. } if content == "Done.")
    })
    .await
    .with_context(|| log.failure_hint())?;
    watcher.stop().await?;
    for entry in &received {
        log.append(format!("{entry:?}"))?;
    }

    let agent = |content: &str| SessionEntryType::AgentMessage {
        content: content.to_string(),
        is_thinking: false,
    };
    let conversation: Vec<SessionEntryType> = received
        .into_iter()
        .filter(|entry| !matches!(entry, SessionEntryType::SessionHeader { .. }))
        .collect();
    assert_eq!(
        conversation,
        vec![
            SessionEntryType::UserMessage {
                content: "Synthetic prompt".to_string(),
            },
            agent("Synthetic "),
            SessionEntryType::ToolUse {
                tool_name: "synthetic_tool".to_string(),
                tool_id: Some("call-live-1".to_string()),
                args: json!({"invocation_message": "Running the synthetic tool"}),
            },
            agent("Synthetic answer"),
            SessionEntryType::ToolResult {
                tool_id: "call-live-1".to_string(),
                content: "synthetic output".to_string(),
                is_error: false,
            },
            agent("Done."),
        ],
        "{}",
        log.failure_hint()
    );
    Ok(())
}

/// FSA2m class M7 review: the lines of a `.jsonl` log that do not apply
/// (VS Code refuses such a log) are not dropped silently: a last record
/// counts them, and it converts to `Unknown` with no reason, which the
/// audit counts as unknown.
#[test]
#[serial_test::parallel(env)]
fn log_lines_that_do_not_apply_are_carried_as_unknown() -> anyhow::Result<()> {
    let log = TestLog::new("log_lines_that_do_not_apply_are_carried_as_unknown")?;
    let dir = tempfile::tempdir()?;
    let sessions = fixture::user_dir(dir.path(), "Code").join("workspaceStorage/w1/chatSessions");
    std::fs::create_dir_all(&sessions)?;
    let path = sessions.join(format!("{SESSION_ID}.jsonl"));
    let initial = json!({"kind": 0, "v": {"version": 3, "sessionId": SESSION_ID, "requests": []}});
    let missing = json!({"kind": 1, "k": ["requests", 3, "message"], "v": "lost"});
    std::fs::write(
        &path,
        format!("{initial}\n{missing}\n{{\"kind\":2,\"k\":[\"req"),
    )?;
    let records = CopilotChatSessionWatcher::read_records(&path)?;
    for record in &records {
        log.append(&record.json)?;
    }
    let last: Value = serde_json::from_str(&records.last().context("a record")?.json)?;
    assert_eq!(
        last,
        json!({"type": "rejected_log_entries", "count": 2}),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        CopilotChatSessionWatcher::no_event_reason(&last),
        None,
        "{}",
        log.failure_hint()
    );
    assert!(
        matches!(
            convert_record(&last).entries.as_slice(),
            [SessionEntryType::Unknown { .. }]
        ),
        "{}",
        log.failure_hint()
    );
    Ok(())
}
