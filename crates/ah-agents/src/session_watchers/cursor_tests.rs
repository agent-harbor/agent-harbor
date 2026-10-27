// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of [`CursorSessionWatcher`] over synthetic Cursor stores and
//! transcripts, built here in the shapes `docs/research/Cursor-Session-File-Format.md`
//! documents. No real Cursor data is read.

use std::io::Write as _;

use anyhow::Context as _;
use serde_json::json;

use super::*;
use crate::cursor_session::cli_store::fixture::write_store;
use crate::cursor_session::conversation::fixture::{
    Blob, State, agent_turn, blob, json_blob, summary_archive, user_message,
};
use crate::cursor_session::ide_store::fixture::write_state;
use crate::session_watchers::{infer_agent_type_from_path, read_complete_session_file};

/// A per-test log under `target/test-logs/cursor-session-watcher`, quiet
/// unless the test fails (`failure_hint` names it).
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> anyhow::Result<Self> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/cursor-session-watcher");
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

    fn events(&self, events: &[SessionFileEvent]) -> anyhow::Result<()> {
        for event in events {
            self.append(format!(
                "{:?} sub_agent={:?}",
                event.entry_type, event.sub_agent_id
            ))?;
        }
        Ok(())
    }

    fn failure_hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// Read a whole source once, as `ah session-file inspect` does.
async fn read_all(mut watcher: CursorSessionWatcher) -> Vec<SessionFileEvent> {
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        read_complete_session_file(&mut watcher),
    )
    .await
    .expect("the complete read finishes")
    .expect("the complete read succeeds")
}

/// The blobs of a compacted conversation with one tool call, a reverted
/// turn, a sub-agent and an encrypted-only reasoning message.
struct Conversation {
    blobs: Vec<Blob>,
    root: Blob,
}

const CWD: &str = "/work/cursor-project";
const SESSION: &str = "0c0e2f8e-1111-4222-8333-000000000001";

fn conversation() -> Conversation {
    let system = json_blob(&json!({"role": "system", "content": "You are an agent."}));
    let context = json_blob(&json!({"role": "user", "content": [
        {"type": "text", "text": format!("<user_info>\nWorkspace Path: {CWD}\n</user_info>")}]}));
    let first = json_blob(&json!({"role": "user", "content": [
        {"type": "text", "text": "<user_query>\nlist the files\n</user_query>"}]}));
    let call = json_blob(&json!({"role": "assistant", "id": "a1", "content": [
        {"type": "reasoning", "text": "I will run ls.", "signature": "sig"},
        {"type": "text", "text": "Listing."},
        {"type": "tool-call", "toolCallId": "call-1", "toolName": "Shell", "args": {"command": "ls"}}]}));
    let result = json_blob(&json!({"role": "tool", "id": "t1", "content": [
        {"type": "tool-result", "toolCallId": "call-1", "toolName": "Shell", "result": "a.txt\nb.txt",
         "experimental_content": [{"type": "text", "text": "a.txt\nb.txt"}]}]}));
    let summary = json_blob(
        &json!({"role": "user", "content": "The user listed the files.",
        "providerOptions": {"cursor": {"isSummary": true}}}),
    );
    let second = json_blob(&json!({"role": "user", "content": [
        {"type": "text", "text": "<user_query>delete b.txt</user_query>"}]}));
    let redacted = json_blob(&json!({"role": "assistant", "id": "a2", "content": [
        {"type": "redacted-reasoning", "data": "opaque"}]}));
    let failed_call = json_blob(&json!({"role": "assistant", "id": "a3", "content": [
        {"type": "tool-call", "toolCallId": "call-2", "toolName": "Delete", "args": {"path": "b.txt"}}]}));
    let failed = json_blob(&json!({"role": "tool", "id": "t2", "content": [
        {"type": "tool-result", "toolCallId": "call-2", "toolName": "Delete", "result": "denied"}],
        "providerOptions": {"cursor": {"highLevelToolCallResult": {"output": {"rejected": {}}}}}}));
    let reverted =
        json_blob(&json!({"role": "assistant", "id": "a9", "content": "an abandoned draft"}));
    let sub_message = json_blob(&json!({"role": "assistant", "content": "sub-agent findings"}));
    let sub_state = State {
        prompt: vec![&sub_message],
        ..State::default()
    }
    .encode();
    let archive = summary_archive(&[&first, &call, &result]);
    let first_user = user_message("list the files", 1_767_225_660_000);
    let first_turn = agent_turn(&first_user);
    let state = State {
        prompt: vec![
            &system,
            &context,
            &summary,
            &second,
            &redacted,
            &failed_call,
            &failed,
        ],
        turns: vec![&first_turn],
        archives: vec![&archive],
        branch: Some("feature/x"),
        started_at_ms: Some(1_767_225_600_000),
        subagents: vec![("sub-1", "call-task", sub_state)],
        ..State::default()
    };
    let root = blob(state.encode());
    let blobs = vec![
        system,
        context,
        first,
        call,
        result,
        summary,
        second,
        redacted,
        failed_call,
        failed,
        reverted,
        sub_message,
        archive,
        first_user,
        first_turn,
    ];
    Conversation { blobs, root }
}

fn write_conversation(chats: &Path) -> PathBuf {
    let conversation = conversation();
    let mut blobs: Vec<&Blob> = conversation.blobs.iter().collect();
    blobs.push(&conversation.root);
    write_store(
        chats,
        CWD,
        SESSION,
        &blobs,
        Some(&conversation.root),
        json!({"lastUsedModel": "m-1"}),
    )
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_cli_store_converts_to_a_paired_conversation_with_every_record_accounted()
-> anyhow::Result<()> {
    let log = TestLog::new("cli-store-conversation")?;
    let dir = tempfile::tempdir()?;
    let path = write_conversation(&dir.path().join(".cursor/chats"));
    assert_eq!(
        infer_agent_type_from_path(&path),
        AgentType::Cursor,
        "{}",
        log.failure_hint()
    );

    let events = read_all(CursorSessionWatcher::new(path.clone())).await;
    log.events(&events)?;
    let kinds: Vec<&SessionEntryType> = events.iter().map(|event| &event.entry_type).collect();

    let SessionEntryType::SessionHeader {
        session_id,
        cwd,
        metadata,
    } = kinds[0]
    else {
        panic!(
            "the first event is the session header: {}",
            log.failure_hint()
        );
    };
    assert_eq!(session_id, SESSION);
    assert_eq!(cwd, CWD, "the verified workspace: {}", log.failure_hint());
    assert_eq!(metadata["model"], "m-1");
    assert_eq!(metadata["gitBranch"], "feature/x");

    let users: Vec<&str> = events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::UserMessage { content } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        users,
        vec!["list the files", "delete b.txt"],
        "{}",
        log.failure_hint()
    );
    // The first prompt carries its turn's start time.
    let first_prompt = events
        .iter()
        .find(|event| {
            matches!(&event.entry_type, SessionEntryType::UserMessage { content } if content == "list the files")
        })
        .expect("first prompt");
    assert_eq!(
        first_prompt.detected_at.timestamp_millis(),
        1_767_225_660_000
    );

    let thinking: Vec<&str> = events
        .iter()
        .filter(|event| event.is_thinking())
        .filter_map(SessionFileEvent::message_content)
        .collect();
    assert_eq!(thinking, vec!["I will run ls."]);

    let calls: Vec<(String, Option<String>, Value)> = events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => Some((tool_name.clone(), tool_id.clone(), args.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                "Shell".to_string(),
                Some("call-1".to_string()),
                json!({"command": "ls"})
            ),
            (
                "Delete".to_string(),
                Some("call-2".to_string()),
                json!({"path": "b.txt"})
            ),
        ]
    );
    let results: Vec<(String, String, bool)> = events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => Some((tool_id.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        vec![
            ("call-1".to_string(), "a.txt\nb.txt".to_string(), false),
            ("call-2".to_string(), "denied".to_string(), true),
        ],
        "{}",
        log.failure_hint()
    );

    // Every record not converted by design says why; nothing is unknown.
    let mut reasons = Vec::new();
    for event in &events {
        let record: Value = serde_json::from_str(event.raw_json.as_deref().unwrap_or("null"))?;
        if let SessionEntryType::Unknown { .. } = event.entry_type {
            reasons.push(
                CursorSessionWatcher::no_event_reason(&record)
                    .map(IgnoredRecordReason::as_str)
                    .unwrap_or("NONE"),
            );
        }
    }
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        vec![
            "compaction-summary",
            "injected-context",
            "instructions",
            "session-metadata",
            "superseded",
            "unreadable-reasoning",
        ],
        "{}",
        log.failure_hint()
    );

    // The sub-agent's message carries the tool call that started it.
    let sub = events
        .iter()
        .find(|event| event.message_content() == Some("sub-agent findings"))
        .expect("the sub-agent's message");
    assert_eq!(sub.sub_agent_id.as_deref(), Some("call-task"));
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_live_store_emits_each_message_once_across_checkpoints_and_compaction()
-> anyhow::Result<()> {
    let log = TestLog::new("live-store")?;
    let dir = tempfile::tempdir()?;
    let first = json_blob(&json!({"role": "user", "content": "first"}));
    let reply = json_blob(&json!({"role": "assistant", "content": "first reply"}));
    let root = blob(
        State {
            prompt: vec![&first, &reply],
            ..State::default()
        }
        .encode(),
    );
    let path = write_store(
        &dir.path().join(".cursor/chats"),
        "/w",
        "live",
        &[&first, &reply, &root],
        Some(&root),
        json!({}),
    );
    let mut watcher = CursorSessionWatcher::new(path.clone());
    let mut rx = watcher.start(false).await?;
    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while seen.len() < 3 && std::time::Instant::now() < deadline {
        if let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            seen.push(event);
        }
    }
    log.events(&seen)?;
    assert_eq!(
        seen.len(),
        3,
        "session, prompt, reply: {}",
        log.failure_hint()
    );

    // The agent compacts: the two messages move into an archive, a summary
    // and a new prompt follow.
    let summary = json_blob(&json!({"role": "user", "content": "summary",
        "providerOptions": {"cursor": {"isSummary": true}}}));
    let next = json_blob(&json!({"role": "user", "content": "second"}));
    let archive = summary_archive(&[&first, &reply]);
    let compacted = blob(
        State {
            prompt: vec![&summary, &next],
            archives: vec![&archive],
            ..State::default()
        }
        .encode(),
    );
    {
        let connection = rusqlite::Connection::open(&path)?;
        for item in [&summary, &next, &archive, &compacted] {
            connection.execute(
                "INSERT OR IGNORE INTO blobs (id, data) VALUES (?1, ?2)",
                rusqlite::params![hex::encode(&item.id), item.bytes],
            )?;
        }
        let meta = json!({"agentId": "live", "latestRootBlobId": hex::encode(&compacted.id)});
        connection.execute(
            "UPDATE meta SET value = ?1 WHERE key = '0'",
            [hex::encode(meta.to_string())],
        )?;
    }
    let mut more = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while more.len() < 2 && std::time::Instant::now() < deadline {
        if let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            more.push(event);
        }
    }
    // Nothing else arrives: the archived messages were emitted already.
    if let Ok(Some(extra)) =
        tokio::time::timeout(std::time::Duration::from_millis(600), rx.recv()).await
    {
        more.push(extra);
    }
    log.events(&more)?;
    watcher.stop().await?;
    assert_eq!(
        more.len(),
        2,
        "only the summary and the new prompt: {}",
        log.failure_hint()
    );
    assert!(
        matches!(&more[1].entry_type, SessionEntryType::UserMessage { content } if content == "second")
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn ide_composers_convert_from_bubbles_and_agent_state() -> anyhow::Result<()> {
    let log = TestLog::new("ide-composer")?;
    let dir = tempfile::tempdir()?;
    let user_dir = dir.path().join("Library/Application Support/Cursor/User");
    let rows = vec![
        (
            "composerData:c1".to_string(),
            json!({"_v": 10, "composerId": "c1", "name": "IDE chat", "createdAt": 1_767_225_600_000_i64,
                "modelConfig": {"modelName": "m-ide"},
                "fullConversationHeadersOnly": [{"bubbleId": "b1", "type": 1}, {"bubbleId": "b2", "type": 2}]})
            .to_string()
            .into_bytes(),
        ),
        (
            "bubbleId:c1:b1".to_string(),
            json!({"type": 1, "bubbleId": "b1", "text": "rename the module", "createdAt": 1_767_225_601_000_i64})
                .to_string()
                .into_bytes(),
        ),
        (
            "bubbleId:c1:b2".to_string(),
            json!({"type": 2, "bubbleId": "b2", "text": "Renamed.", "thinking": {"text": "Use git mv."},
                "toolFormerData": {"name": "run_terminal_cmd", "toolCallId": "tc-1",
                    "rawArgs": "{\"command\":\"git mv a b\"}", "result": "{\"output\":\"\"}", "status": "completed"}})
            .to_string()
            .into_bytes(),
        ),
    ];
    let path = write_state(&user_dir, &rows);
    assert_eq!(infer_agent_type_from_path(&path), AgentType::Cursor);
    let sessions = CursorSessionWatcher::list_sqlite_sessions(&path)?;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].message_count, 2);

    let events = read_all(CursorSessionWatcher::new_pinned(path, "c1".to_string())).await;
    log.events(&events)?;
    let entries: Vec<&SessionEntryType> = events.iter().map(|event| &event.entry_type).collect();
    assert!(
        matches!(entries[0], SessionEntryType::SessionHeader { session_id, metadata, .. }
            if session_id == "c1" && metadata["model"] == "m-ide"),
        "{}",
        log.failure_hint()
    );
    assert!(
        matches!(entries[1], SessionEntryType::UserMessage { content } if content == "rename the module")
    );
    assert_eq!(events[1].detected_at.timestamp_millis(), 1_767_225_601_000);
    assert!(
        matches!(entries[2], SessionEntryType::AgentMessage { content, is_thinking: true } if content == "Use git mv.")
    );
    assert!(
        matches!(entries[3], SessionEntryType::AgentMessage { content, is_thinking: false } if content == "Renamed.")
    );
    assert!(
        matches!(entries[4], SessionEntryType::ToolUse { tool_name, tool_id: Some(id), args }
        if tool_name == "run_terminal_cmd" && id == "tc-1" && args["command"] == "git mv a b")
    );
    assert!(
        matches!(entries[5], SessionEntryType::ToolResult { tool_id, is_error: false, .. } if tool_id == "tc-1")
    );
    assert_eq!(entries.len(), 6, "{}", log.failure_hint());
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn an_agent_transcript_converts_line_by_line_and_counts_bad_lines() -> anyhow::Result<()> {
    let log = TestLog::new("agent-transcript")?;
    let dir = tempfile::tempdir()?;
    let path = dir
        .path()
        .join(".cursor/projects/work-cursor-project/agent-transcripts/conv-1/conv-1.jsonl");
    std::fs::create_dir_all(path.parent().context("parent")?)?;
    let lines = [
        json!({"role": "user", "message": {"content": [{"type": "text", "text": "<user_query>\nfix it\n</user_query>"}]}}).to_string(),
        json!({"role": "assistant", "message": {"content": [
            {"type": "text", "text": "Looking."},
            {"type": "tool_use", "name": "Shell", "input": {"command": "ls", "working_directory": "/work/cursor/project"}}]}}).to_string(),
        "{not json".to_string(),
        json!({"type": "turn_ended", "status": "success"}).to_string(),
    ];
    std::fs::write(&path, lines.join("\n") + "\n")?;
    assert_eq!(infer_agent_type_from_path(&path), AgentType::Cursor);
    let watcher = CursorSessionWatcher::new(path.clone());
    let failures = watcher.entry_parse_failures().context("counts failures")?;
    failures.set_quiet(true);
    let events = read_all(watcher).await;
    log.events(&events)?;
    assert_eq!(
        failures.count(),
        1,
        "the malformed line is counted: {}",
        log.failure_hint()
    );
    let entries: Vec<&SessionEntryType> = events.iter().map(|event| &event.entry_type).collect();
    assert!(matches!(entries[0], SessionEntryType::UserMessage { content } if content == "fix it"));
    assert!(
        matches!(entries[1], SessionEntryType::AgentMessage { content, .. } if content == "Looking.")
    );
    assert!(
        matches!(entries[2], SessionEntryType::ToolUse { tool_name, tool_id: None, .. } if tool_name == "Shell")
    );
    assert!(matches!(entries[3], SessionEntryType::Unknown { .. }));
    let ended: Value = serde_json::from_str(&lines[3])?;
    assert_eq!(
        CursorSessionWatcher::no_event_reason(&ended),
        Some(IgnoredRecordReason::TurnBoundary)
    );
    assert_eq!(entries.len(), 4, "{}", log.failure_hint());
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn records_a_store_lost_are_unknown_without_a_reason() {
    for kind in ["missing_blob", "undecodable_blob", "missing_bubble"] {
        let record = json!({"type": kind, "blob_id": "00"});
        assert_eq!(
            CursorSessionWatcher::no_event_reason(&record),
            None,
            "{kind}"
        );
        assert!(matches!(
            convert_record(&record).entries.as_slice(),
            [SessionEntryType::Unknown { .. }]
        ));
    }
    // An unknown record type is unknown too.
    assert_eq!(
        CursorSessionWatcher::no_event_reason(&json!({"type": "new_kind"})),
        None
    );
    // A message with a role the reader does not know.
    assert_eq!(
        CursorSessionWatcher::no_event_reason(
            &json!({"type": "message", "message": {"role": "developer"}})
        ),
        None
    );
}

#[test]
#[serial_test::parallel(env)]
fn cursor_paths_name_their_conversation_by_the_path_rule() {
    use crate::session_identity::path_session_id;
    let store = Path::new("/h/.cursor/chats/0123456789abcdef0123456789abcdef/conv-1/store.db");
    let transcript = Path::new("/h/.cursor/projects/p/agent-transcripts/conv-2/conv-2.jsonl");
    let ide = Path::new("/h/.config/Cursor/User/globalStorage/state.vscdb");
    assert_eq!(
        path_session_id(&AgentType::Cursor, store).as_deref(),
        Some("conv-1")
    );
    assert_eq!(
        path_session_id(&AgentType::Cursor, transcript).as_deref(),
        Some("conv-2")
    );
    // The IDE store holds many conversations and names none.
    assert_eq!(path_session_id(&AgentType::Cursor, ide), None);
    for path in [store, transcript, ide] {
        assert_eq!(
            infer_agent_type_from_path(path),
            AgentType::Cursor,
            "{}",
            path.display()
        );
    }
}
