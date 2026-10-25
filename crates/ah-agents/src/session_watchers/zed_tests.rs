// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of [`ZedSessionWatcher`] over the synthetic stores of
//! [`crate::zed_session::fixture`]. No real Zed data is read.

use std::io::Write as _;

use anyhow::Context as _;
use uuid::Uuid;

use super::*;
use crate::session_watchers::{
    SessionFileEvent, SessionFileWatcher, infer_agent_type_from_path, read_complete_session_file,
};
use crate::zed_session::fixture::{self, LMDB_THREAD_IDS, TEXT_THREAD_ID, THREAD_ID, WORKSPACE};

/// A per-test log under `target/test-logs/zed-session-watcher`, quiet unless
/// the test fails (`failure_hint` names it).
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> anyhow::Result<Self> {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/zed-session-watcher");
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

/// Read a whole session once, as `ah session-file inspect` does.
async fn read_all(mut watcher: ZedSessionWatcher, log: &TestLog) -> Vec<SessionFileEvent> {
    let events = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        read_complete_session_file(&mut watcher),
    )
    .await
    .expect("the complete read finishes")
    .expect("the complete read succeeds");
    for event in &events {
        let _ = log.append(format!("{:?}", event.entry_type));
    }
    events
}

/// The conversation events (not the `Unknown` that keep ignored records).
fn conversation(events: &[SessionFileEvent]) -> Vec<SessionEntryType> {
    events
        .iter()
        .map(|event| event.entry_type.clone())
        .filter(|entry| !matches!(entry, SessionEntryType::Unknown { .. }))
        .collect()
}

fn user(content: &str) -> SessionEntryType {
    SessionEntryType::UserMessage {
        content: content.to_string(),
    }
}

fn agent(content: &str, is_thinking: bool) -> SessionEntryType {
    SessionEntryType::AgentMessage {
        content: content.to_string(),
        is_thinking,
    }
}

fn tool_use(name: &str, id: &str, args: Value) -> SessionEntryType {
    SessionEntryType::ToolUse {
        tool_name: name.to_string(),
        tool_id: Some(id.to_string()),
        args,
    }
}

fn tool_result(id: &str, content: &str, is_error: bool) -> SessionEntryType {
    SessionEntryType::ToolResult {
        tool_id: id.to_string(),
        content: content.to_string(),
        is_error,
    }
}

/// The header's session id and cwd, and the rest of the conversation.
fn split_header(
    entries: Vec<SessionEntryType>,
) -> ((String, String, Value), Vec<SessionEntryType>) {
    let mut entries = entries.into_iter();
    match entries.next() {
        Some(SessionEntryType::SessionHeader {
            session_id,
            cwd,
            metadata,
        }) => ((session_id, cwd, metadata), entries.collect()),
        other => panic!("the first event is the session header, not {other:?}"),
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_db_thread_converts_every_message_and_tool_call() -> anyhow::Result<()> {
    let log = TestLog::new("a_db_thread_converts_every_message_and_tool_call")?;
    let dir = tempfile::tempdir()?;
    let store = fixture::write_threads_db(&dir.path().join("Zed/threads"));
    let events = read_all(
        ZedSessionWatcher::new_pinned(store, THREAD_ID.to_string()),
        &log,
    )
    .await;
    let ((session_id, cwd, metadata), rest) = split_header(conversation(&events));
    assert_eq!(session_id, THREAD_ID, "{}", log.failure_hint());
    assert_eq!(
        cwd,
        WORKSPACE,
        "the first folder the user gave: {}",
        log.failure_hint()
    );
    assert_eq!(
        metadata["model"],
        "synthetic-model",
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        metadata["git"]["branch"],
        "synthetic-branch",
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        rest,
        vec![
            user(
                "Rename the synthetic helper\n[mention: file /synthetic/zed-workspace/lib.rs]\n[image]"
            ),
            agent("Synthetic reasoning", true),
            agent("Reading the file.", false),
            tool_use("read_file", "call-1", json!({"path": "lib.rs"})),
            tool_result("call-1", "fn synthetic_helper() {}", false),
            tool_use("apply_patch", "call-2", json!("*** synthetic patch")),
            tool_result("call-2", "synthetic patch failed", true),
            // A result whose tool use is in no message is kept on its own.
            tool_result("call-9", "synthetic orphan output", false),
            agent("Renamed it.", false),
        ],
        "{}",
        log.failure_hint()
    );
    // Zed records no time per message: the records carry the thread's
    // creation time, the last one its last update.
    let times: Vec<String> = events.iter().map(|event| event.detected_at.to_rfc3339()).collect();
    assert_eq!(
        times.first().map(String::as_str),
        Some("2026-01-02T03:00:00+00:00")
    );
    assert_eq!(
        times.last().map(String::as_str),
        Some("2026-01-02T03:04:05+00:00")
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn every_record_not_converted_has_a_documented_reason_or_is_unknown() -> anyhow::Result<()> {
    let log = TestLog::new("every_record_not_converted_has_a_documented_reason_or_is_unknown")?;
    let dir = tempfile::tempdir()?;
    let store = fixture::write_threads_db(&dir.path().join("Zed/threads"));
    let mut reasons: Vec<(String, Option<&'static str>)> = Vec::new();
    for record in ZedSessionWatcher::read_records(&store, Some(THREAD_ID))? {
        let value: Value = serde_json::from_str(&record.json)?;
        let kind = value["type"].as_str().unwrap_or_default().to_string();
        let reason = ZedSessionWatcher::no_event_reason(&value).map(|reason| reason.as_str());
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
                "redacted_thinking".to_string(),
                Some("unreadable-reasoning")
            ),
            // A content variant this reader does not know: Unknown, no reason.
            ("unknown_part".to_string(), None),
            ("resume".to_string(), Some("turn-boundary")),
            ("compaction".to_string(), Some("compaction-summary")),
            // A message variant this reader does not know: Unknown, no reason.
            ("unknown_message".to_string(), None),
        ],
        "{}",
        log.failure_hint()
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn legacy_lmdb_threads_convert_with_their_overflow_values() -> anyhow::Result<()> {
    let log = TestLog::new("legacy_lmdb_threads_convert_with_their_overflow_values")?;
    let dir = tempfile::tempdir()?;
    let store = fixture::write_lmdb_store(&dir.path().join("Zed/threads"));
    // The 0.2.0 thread, stored in overflow pages.
    let events = read_all(
        ZedSessionWatcher::new_pinned(store.clone(), LMDB_THREAD_IDS[0].to_string()),
        &log,
    )
    .await;
    let ((session_id, cwd, metadata), rest) = split_header(conversation(&events));
    assert_eq!(session_id, LMDB_THREAD_IDS[0], "{}", log.failure_hint());
    assert_eq!(
        cwd,
        WORKSPACE,
        "the snapshot's worktree: {}",
        log.failure_hint()
    );
    assert_eq!(metadata["store"], "lmdb", "{}", log.failure_hint());
    assert_eq!(
        rest,
        vec![
            user("Synthetic legacy question"),
            agent("Synthetic legacy reasoning", true),
            agent("Synthetic legacy answer", false),
            tool_use("list_directory", "legacy-call-1", json!({"path": "."})),
            tool_result("legacy-call-1", "synthetic listing", false),
        ],
        "{}",
        log.failure_hint()
    );
    // The unversioned thread, inline in its leaf.
    let events = read_all(
        ZedSessionWatcher::new_pinned(store, LMDB_THREAD_IDS[1].to_string()),
        &log,
    )
    .await;
    let (_, rest) = split_header(conversation(&events));
    assert_eq!(
        rest,
        vec![
            user("Synthetic unversioned question"),
            agent("Synthetic unversioned answer", false),
        ],
        "{}",
        log.failure_hint()
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_v0_1_thread_pairs_each_result_with_the_call_before_it() -> anyhow::Result<()> {
    let log = TestLog::new("a_v0_1_thread_pairs_each_result_with_the_call_before_it")?;
    let dir = tempfile::tempdir()?;
    let store = fixture::write_first_schema_threads_db(&dir.path().join("Zed/threads"));
    let events = read_all(
        ZedSessionWatcher::new_pinned(store, "v01".to_string()),
        &log,
    )
    .await;
    let (_, rest) = split_header(conversation(&events));
    assert_eq!(
        rest,
        vec![
            user("Synthetic 0.1.0 question"),
            agent("Calling a tool", false),
            tool_use("grep", "v01-call", json!({"regex": "synthetic"})),
            tool_result("v01-call", "synthetic match", false),
        ],
        "the carrier user message is folded into the call, as Zed's upgrade does: {}",
        log.failure_hint()
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_text_thread_converts_its_messages_and_keeps_slash_output_apart() -> anyhow::Result<()> {
    let log = TestLog::new("a_text_thread_converts_its_messages_and_keeps_slash_output_apart")?;
    let dir = tempfile::tempdir()?;
    let conversations = dir.path().join(".config/zed/conversations");
    let path = fixture::write_text_thread(&conversations, "Synthetic - 1", &fixture::text_thread());
    let events = read_all(ZedSessionWatcher::new(path.clone()), &log).await;
    let ((session_id, cwd, _), rest) = split_header(conversation(&events));
    assert_eq!(session_id, TEXT_THREAD_ID, "{}", log.failure_hint());
    assert_eq!(
        cwd,
        "",
        "a text thread records no project: {}",
        log.failure_hint()
    );
    assert_eq!(
        rest,
        vec![
            user("Explain the synthetic module"),
            agent("<think>Synthetic text-thread reasoning</think>", true),
            agent("It defines one helper.", false),
        ],
        "{}",
        log.failure_hint()
    );
    let kinds: Vec<(String, Option<&str>)> = ZedSessionWatcher::read_records(&path, None)?
        .iter()
        .map(|record| {
            let value: Value = serde_json::from_str(&record.json).expect("a record");
            (
                value["type"].as_str().unwrap_or_default().to_string(),
                ZedSessionWatcher::no_event_reason(&value).map(|reason| reason.as_str()),
            )
        })
        .collect();
    assert!(
        kinds.contains(&("slash_command_output".to_string(), Some("injected-context")))
            && kinds.contains(&("system_message".to_string(), Some("instructions"))),
        "{kinds:?} {}",
        log.failure_hint()
    );
    // A 0.3.0 text thread: roles by id; no `id`, so the file stem names it.
    let old = fixture::write_text_thread(&conversations, "Old - 2", &fixture::text_thread_v0_3());
    let events = read_all(ZedSessionWatcher::new(old), &log).await;
    let ((session_id, _, _), rest) = split_header(conversation(&events));
    assert_eq!(session_id, "Old - 2", "{}", log.failure_hint());
    assert_eq!(
        rest,
        vec![
            user("Synthetic old question"),
            agent("Synthetic old answer", false)
        ],
        "{}",
        log.failure_hint()
    );
    Ok(())
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn an_unpinned_read_takes_the_newest_thread_with_messages() -> anyhow::Result<()> {
    let log = TestLog::new("an_unpinned_read_takes_the_newest_thread_with_messages")?;
    let dir = tempfile::tempdir()?;
    let store = fixture::write_threads_db(&dir.path().join("Zed/threads"));
    let events = read_all(ZedSessionWatcher::new(store.clone()), &log).await;
    let ((session_id, _, _), _) = split_header(conversation(&events));
    assert_eq!(session_id, THREAD_ID, "{}", log.failure_hint());
    let sessions = ZedSessionWatcher::list_sqlite_sessions(&store)?;
    let listed: Vec<(&str, u64, Option<&str>)> = sessions
        .iter()
        .map(|session| {
            (
                session.id.as_str(),
                session.message_count,
                session.cwd.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![
            (THREAD_ID, 6, Some(WORKSPACE)),
            (fixture::EMPTY_THREAD_ID, 0, None),
            (fixture::LEGACY_THREAD_ID, 3, Some(WORKSPACE)),
        ],
        "newest first: {}",
        log.failure_hint()
    );
    Ok(())
}

#[test]
#[serial_test::parallel(env)]
fn zed_paths_are_inferred_as_zed_and_others_are_not() {
    for path in [
        "/h/Library/Application Support/Zed/threads/threads.db",
        "/h/.local/share/zed/threads/threads-db.1.mdb/data.mdb",
        "/h/.config/zed/conversations/Plan - 1.zed.json",
    ] {
        assert_eq!(
            infer_agent_type_from_path(Path::new(path)),
            AgentType::Zed,
            "{path}"
        );
    }
    for path in [
        "/h/Library/Application Support/Zed/threads/threads-db.1.mdb/lock.mdb",
        "/h/Library/Application Support/Zed/threads/threads-db.0.mdb/data.mdb",
        "/h/Library/Application Support/Zed/db/0-stable/db.sqlite",
    ] {
        assert_ne!(
            infer_agent_type_from_path(Path::new(path)),
            AgentType::Zed,
            "{path}"
        );
    }
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_store_that_is_no_zed_store_is_a_parse_failure_not_a_conversation() -> anyhow::Result<()>
{
    let log = TestLog::new("a_store_that_is_no_zed_store_is_a_parse_failure_not_a_conversation")?;
    let dir = tempfile::tempdir()?;
    let threads = dir.path().join("Zed/threads");
    std::fs::create_dir_all(&threads)?;
    let path = threads.join("threads.db");
    std::fs::write(&path, b"not a database")?;
    let mut watcher = ZedSessionWatcher::new(path);
    let failures = watcher.entry_parse_failures().expect("failures");
    let events = read_all_unchecked(&mut watcher).await;
    log.append(format!(
        "{} events, {} failures",
        events.len(),
        failures.count()
    ))?;
    assert!(events.is_empty(), "{}", log.failure_hint());
    assert_eq!(failures.count(), 1, "{}", log.failure_hint());
    Ok(())
}

async fn read_all_unchecked(watcher: &mut ZedSessionWatcher) -> Vec<SessionFileEvent> {
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        read_complete_session_file(watcher),
    )
    .await
    .expect("the complete read finishes")
    .unwrap_or_default()
}
