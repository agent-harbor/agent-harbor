// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One-shot reads of complete session files: the FSA2 failure classes 2–5 of
//! `milestones/2026-10-21-Fleet-Session-Archive.milestones.org` (FSA1,
//! "Failure classes: FSA2's input"), each reduced to a minimal synthetic,
//! anonymised fixture built from its structural signature (record types and
//! field paths only, never real content).
//!
//! The reads run the real watchers on real temporary files. The one stand-in
//! is the read pause of the class 5 tests (`with_read_pause`): on a loaded
//! host the scheduler starves a watcher task between two reads, and a test
//! cannot make the scheduler do that on demand, so the watcher sleeps between
//! reads instead. The pause sits in front of the same `read` call the
//! starvation delays, and nothing else about the watcher changes.
//!
//! Each read is wrapped in a generous `timeout` so that a regression that
//! hangs the read fails the test instead of the suite. The reads themselves
//! do not depend on that bound.

use std::path::Path;
use std::time::Duration;

use ah_core::observed_events::AgentType;
use serde_json::json;
use tempfile::TempDir;

use super::{
    ClaudeCodeSessionWatcher, CodexSessionWatcher, CopilotSessionWatcher, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, holds_recognized_records, read_complete_session_file,
};

/// Long enough that only a hang trips it: a complete read of these fixtures
/// takes milliseconds, or a few seconds with the class 5 read pause.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// Longer than the 250 ms of silence after which the one-shot read used to
/// conclude that the watcher had finished.
const STARVED_READ_PAUSE: Duration = Duration::from_millis(600);

fn write_jsonl(path: &Path, records: &[serde_json::Value]) {
    let mut text = String::new();
    for record in records {
        text.push_str(&record.to_string());
        text.push('\n');
    }
    std::fs::write(path, text).expect("write fixture");
}

async fn read_all(mut watcher: impl SessionFileWatcher) -> Vec<SessionFileEvent> {
    tokio::time::timeout(HANG_GUARD, read_complete_session_file(&mut watcher))
        .await
        .expect("a one-shot read of a complete file must return")
        .expect("read")
}

/// The conversation `events` carry, in stream order: what the AHR timeline is
/// built from.
fn conversation(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::UserMessage { content } => Some(format!("user:{content}")),
            SessionEntryType::AgentMessage { content, .. } if !content.is_empty() => {
                Some(format!("assistant:{content}"))
            }
            SessionEntryType::ToolUse { tool_name, .. } => Some(format!("tool:{tool_name}")),
            SessionEntryType::ToolResult { content, .. } => Some(format!("result:{content}")),
            _ => None,
        })
        .collect()
}

// --- Claude Code record shapes -------------------------------------------

fn claude_user(uuid: &str, parent: Option<&str>, text: &str) -> serde_json::Value {
    json!({
        "parentUuid": parent, "isSidechain": false, "userType": "external",
        "cwd": "/work/project", "sessionId": "00000000-0000-4000-8000-000000000001",
        "version": "2.1.280", "type": "user",
        "message": {"role": "user", "content": text},
        "uuid": uuid, "timestamp": "2026-10-01T10:00:00.000Z"
    })
}

fn claude_assistant(uuid: &str, parent: &str, text: &str) -> serde_json::Value {
    json!({
        "parentUuid": parent, "isSidechain": false, "userType": "external",
        "cwd": "/work/project", "sessionId": "00000000-0000-4000-8000-000000000001",
        "version": "2.1.280", "type": "assistant",
        "message": {"role": "assistant", "type": "message", "id": "msg_1",
                    "content": [{"type": "text", "text": text}]},
        "uuid": uuid, "timestamp": "2026-10-01T10:00:01.000Z"
    })
}

/// Records that carry nothing to convert, in the shapes class 2's refused
/// files hold (`type=mode`, `permission-mode`, `cost-state`, `last-prompt`,
/// `file-history-snapshot`, `system/informational`).
fn claude_metadata_records() -> Vec<serde_json::Value> {
    let session = "00000000-0000-4000-8000-000000000002";
    vec![
        json!({"type": "mode", "mode": "default", "sessionId": session}),
        json!({"type": "permission-mode", "permissionMode": "default", "sessionId": session}),
        json!({"type": "file-history-snapshot", "messageId": "m1",
               "snapshot": {"messageId": "m1", "trackedFileBackups": {}, "timestamp": "2026-10-01T10:00:00.000Z"},
               "isSnapshotUpdate": false}),
        json!({"type": "system", "subtype": "informational", "content": "note",
               "level": "info", "isMeta": false, "parentUuid": null,
               "uuid": "10000000-0000-4000-8000-000000000001", "sessionId": session,
               "timestamp": "2026-10-01T10:00:00.000Z"}),
        json!({"type": "cost-state", "sessionId": session, "costUSD": 0}),
        json!({"type": "last-prompt", "lastPrompt": "prompt", "sessionId": session}),
    ]
}

// --- Class 2: metadata-only Claude Code transcripts ------------------------

/// A transcript holding only metadata records is a Claude Code session with
/// nothing to convert, not a file of the wrong kind: its records are read, and
/// recognised as Claude Code's own.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class2_metadata_only_claude_transcript_is_recognized_as_claude_records() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("metadata-only.jsonl");
    let records = claude_metadata_records();
    write_jsonl(&path, &records);

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(events.len(), records.len(), "every record is read");
    assert!(conversation(&events).is_empty(), "nothing to convert");
    assert!(
        holds_recognized_records(&AgentType::ClaudeCode, &events),
        "the records are Claude Code's own"
    );
}

/// FSA2w: Claude Code 2.1.280 writes an `agent-setting` record (`agentSetting`,
/// `sessionId`) beside the session state, and a session that never got a
/// prompt holds exactly one each of `system/informational`, `agent-setting`,
/// `cost-state`, `last-prompt`, `mode` and `permission-mode` (eli-pc's store,
/// structure only). It is an empty session, as class 2's files are. Before
/// `agent-setting` was in [`super::claude_code::CLAUDE_RECORD_TYPES`] the
/// read refused it as `read:no-events`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn fsa2w_metadata_only_transcript_with_an_agent_setting_is_recognized() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("metadata-only-2.1.280.jsonl");
    let session = "00000000-0000-4000-8000-000000000003";
    let records = [
        json!({"type": "system", "subtype": "informational", "content": "note",
               "level": "info", "isMeta": false, "parentUuid": null,
               "uuid": "10000000-0000-4000-8000-000000000003", "sessionId": session,
               "version": "2.1.280", "timestamp": "2026-10-01T10:00:00.000Z"}),
        json!({"type": "agent-setting", "agentSetting": "demo-agent", "sessionId": session}),
        json!({"type": "cost-state", "sessionId": session, "costUSD": 0}),
        json!({"type": "last-prompt", "lastPrompt": "prompt", "sessionId": session}),
        json!({"type": "mode", "mode": "default", "sessionId": session}),
        json!({"type": "permission-mode", "permissionMode": "default", "sessionId": session}),
    ];
    write_jsonl(&path, &records);

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(events.len(), records.len(), "every record is read");
    assert!(conversation(&events).is_empty(), "nothing to convert");
    assert!(
        holds_recognized_records(&AgentType::ClaudeCode, &events),
        "the records are Claude Code's own"
    );
}

/// The negative controls: records Claude Code does not write (class 9's
/// non-transcript JSONL, or another agent's rollout handed to the Claude
/// parser) are not recognised, so such a file is still refused.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class2_records_claude_does_not_write_are_not_recognized() {
    let dir = TempDir::new().expect("temp dir");
    let foreign = dir.path().join("foreign.jsonl");
    write_jsonl(
        &foreign,
        &[
            json!({"type": "launched", "agentId": "a1", "key": "k", "label": "l"}),
            json!({"type": "started", "agentId": "a1", "phase": "p"}),
            json!({"type": "result", "agentId": "a1", "result": {}}),
            json!({"type": "session_meta", "payload": {"id": "x", "cwd": "/work"}}),
            json!({"type": "response_item", "payload": {"type": "reasoning"}}),
        ],
    );

    let events = read_all(ClaudeCodeSessionWatcher::new(foreign)).await;

    assert_eq!(events.len(), 5, "the Claude parser accepts any JSON object");
    assert!(!holds_recognized_records(&AgentType::ClaudeCode, &events));
    assert!(
        !holds_recognized_records(&AgentType::Codex, &events),
        "the Claude parser's events of another agent's records are not Codex's"
    );
}

/// One record Claude Code does not write among its metadata records makes the
/// file suspect: a file of foreign records must not pass because one of them
/// shares a `type` value with Claude Code's vocabulary (`system`, `summary`,
/// `attachment` are common words), and a Claude Code record type the
/// vocabulary does not know yet must be reported, not passed over.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class2_metadata_mixed_with_an_unknown_record_is_not_recognized() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("mixed.jsonl");
    let mut records = claude_metadata_records();
    records.push(json!({"type": "launched", "agentId": "a1", "key": "k"}));
    write_jsonl(&path, &records);

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(events.len(), records.len(), "every record is read");
    assert!(conversation(&events).is_empty(), "nothing to convert");
    assert!(!holds_recognized_records(&AgentType::ClaudeCode, &events));
    assert!(
        !holds_recognized_records(&AgentType::ClaudeCode, &[]),
        "no records at all is not a recognized session"
    );
}

// --- FSA8: sessions that never got a prompt ---------------------------------

/// The records Codex writes for a session that recorded its initial context
/// and never got a prompt (FSA8 dry run: 1,863 rollouts of `cli_version`
/// 0.0.0, a build from source, each of exactly these three records): the
/// `session_meta` header, then two `user`-role messages that are both
/// injected context, the `# AGENTS.md instructions` fragment and the
/// `<environment_context>` block. Neither is a prompt
/// (`docs/research/Codex-Session-File-Format.md`, "Injected user messages").
fn codex_no_prompt_records() -> Vec<serde_json::Value> {
    let time = "2026-10-01T10:00:00.000Z";
    let message = |text: &str| {
        json!({"timestamp": time, "type": "response_item",
               "payload": {"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": text}]}})
    };
    vec![
        json!({"timestamp": time, "type": "session_meta",
               "payload": {"id": "00000000-0000-4000-8000-0000000000c1", "timestamp": time,
                           "cwd": "/work/project", "originator": "codex_cli_rs",
                           "cli_version": "0.0.0", "source": "unknown",
                           "model_provider": "openai", "instructions": "base instructions",
                           "git": {"commit_hash": "0000000",
                                   "repository_url": "https://example.invalid/repo.git"}}}),
        message(
            "# AGENTS.md instructions for /work/project\n\n<INSTRUCTIONS>\nBe brief.\n</INSTRUCTIONS>",
        ),
        message(
            "<environment_context>\n  <cwd>/work/project</cwd>\n  <approval_policy>never</approval_policy>\n  <sandbox_mode>danger-full-access</sandbox_mode>\n  <network_access>enabled</network_access>\n  <shell>bash</shell>\n</environment_context>",
        ),
    ]
}

/// FSA8: a Codex session that never got a prompt is an empty session, not a
/// file of the wrong kind. Its injected context projects to no event, so the
/// read yields only the header, and the header and the injected messages are
/// all records Codex writes.
#[tokio::test]
#[serial_test::parallel(env)]
async fn fsa8_codex_session_without_a_prompt_is_recognized() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("rollout-no-prompt.jsonl");
    write_jsonl(&path, &codex_no_prompt_records());

    let events = read_all(CodexSessionWatcher::new(path)).await;

    assert!(conversation(&events).is_empty(), "nothing to convert");
    assert!(
        holds_recognized_records(&AgentType::Codex, &events),
        "the records are Codex's own: {events:?}"
    );
}

/// The negative controls: a Codex rollout with a record of a type Codex is
/// not known to write is still suspect, and so is one without its
/// `session_meta` header, which is what says the file is a Codex session.
#[tokio::test]
#[serial_test::parallel(env)]
async fn fsa8_codex_records_without_a_header_or_with_an_unknown_one_are_not_recognized() {
    let dir = TempDir::new().expect("temp dir");

    let unknown = dir.path().join("rollout-unknown.jsonl");
    let mut records = codex_no_prompt_records();
    records.push(
        json!({"timestamp": "2026-10-01T10:00:01.000Z", "type": "fsa8_future_record",
                        "payload": {"marker": "x"}}),
    );
    write_jsonl(&unknown, &records);
    let events = read_all(CodexSessionWatcher::new(unknown)).await;
    assert!(conversation(&events).is_empty(), "nothing to convert");
    assert!(!holds_recognized_records(&AgentType::Codex, &events));

    let headless = dir.path().join("rollout-headless.jsonl");
    write_jsonl(&headless, &codex_no_prompt_records()[1..]);
    let events = read_all(CodexSessionWatcher::new(headless)).await;
    assert!(!holds_recognized_records(&AgentType::Codex, &events));
}

/// A record of the user's input is never one of Codex's non-conversational
/// records, even when it projects to no event (the UI copy of a prompt, a
/// prompt of images only), while each record of a session without a prompt
/// is one.
#[test]
fn fsa8_codex_user_input_is_not_a_non_conversational_record() {
    for record in codex_no_prompt_records() {
        assert!(
            CodexSessionWatcher::is_non_conversational_record(&record),
            "{record}"
        );
        assert!(
            !CodexSessionWatcher::carries_user_input(&record),
            "{record}"
        );
    }
    let user = |content: serde_json::Value| {
        json!({"type": "response_item",
               "payload": {"type": "message", "role": "user", "content": content}})
    };
    for record in [
        json!({"type": "event_msg",
               "payload": {"type": "user_message", "message": "Open the PR."}}),
        json!({"type": "event_msg", "payload": {"type": "user_message", "message": ""}}),
        user(json!([{"type": "input_image", "image_url": "data:image/png;base64,AAAA"}])),
        user(json!([
            {"type": "input_text", "text": "<environment_context>\n</environment_context>"},
            {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
        ])),
        json!({"type": "message", "role": "user", "content": "Open the PR."}),
    ] {
        assert!(CodexSessionWatcher::carries_user_input(&record), "{record}");
        assert!(
            !CodexSessionWatcher::is_non_conversational_record(&record),
            "{record}"
        );
    }
}

/// The record envelope of a Muse `session.jsonl` (`docs/research/Muse-Session-File-Format.md`).
fn muse_record(sequence: u64, payload_type: &str, payload: serde_json::Value) -> serde_json::Value {
    json!({"schema_version": 1, "id": format!("rec-{sequence}"), "sequence": sequence,
           "record_type": "event", "payload_type": payload_type, "payload_schema_version": 1,
           "payload": payload, "durability": "durable", "causation_id": null,
           "recorded_at": 1_790_000_000_000_u64 + sequence,
           "stream": {"kind": "session", "id": "00000000-0000-4000-8000-0000000000d1"}})
}

/// The records Muse writes for a session opened, named and closed without a
/// turn (FSA8 dry run: one such session, structure only): metadata, session
/// lifecycle, the session-name command and task telemetry, each a record the
/// reader knows and converts to nothing, and no `run` event.
fn muse_no_turn_records() -> Vec<serde_json::Value> {
    vec![
        muse_record(
            1,
            "runtime.session.metadata",
            json!({"kind": "metadata", "record": {"workspace_root": "/work/project",
                                                          "provider_id": "p"}}),
        ),
        muse_record(
            2,
            "runtime.session.route_facts",
            json!({"kind": "route_facts"}),
        ),
        muse_record(
            3,
            "session.opened.observed",
            json!({"kind": "session_opened"}),
        ),
        muse_record(
            4,
            "runtime.session",
            json!({"kind": "agent_tree_initialized"}),
        ),
        muse_record(
            5,
            "runtime.command_intake.session_name.received",
            json!({"kind": "command_intake"}),
        ),
        muse_record(6, "runtime.session.task", json!({"state": "proposed"})),
        muse_record(7, "session.name.changed", json!({"name": "synthetic-name"})),
        muse_record(8, "session.end", json!({"kind": "session_end"})),
    ]
}

/// FSA8: a Muse session that never ran a turn yields only its header, and
/// is an empty session; one with a record the reader does not know is not.
#[tokio::test]
#[serial_test::parallel(env)]
async fn fsa8_muse_session_without_a_turn_is_recognized() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("session.jsonl");
    write_jsonl(&path, &muse_no_turn_records());
    let events = read_all(super::MuseSessionWatcher::new(path)).await;
    assert!(conversation(&events).is_empty(), "nothing to convert");
    assert!(
        holds_recognized_records(&AgentType::Muse, &events),
        "the records are Muse's own: {events:?}"
    );

    let unknown = dir.path().join("unknown/session.jsonl");
    std::fs::create_dir_all(unknown.parent().expect("parent")).expect("mkdir");
    let mut records = muse_no_turn_records();
    records.push(muse_record(9, "fsa8.future.record", json!({})));
    write_jsonl(&unknown, &records);
    let events = read_all(super::MuseSessionWatcher::new(unknown)).await;
    assert!(!holds_recognized_records(&AgentType::Muse, &events));
}

// --- Class 3: Claude Code sub-agent transcripts ------------------------------

/// A sub-agent transcript (`<session>/subagents/agent-<id>.jsonl`): every
/// record carries `agentId` and `isSidechain`, and the first record's
/// `parentUuid` names a record in the PARENT session's file, so the whole
/// chain hangs from a parent this file does not hold.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class3_subagent_transcript_yields_its_whole_conversation() {
    let dir = TempDir::new().expect("temp dir");
    let subagents = dir.path().join("00000000-0000-4000-8000-000000000001/subagents");
    std::fs::create_dir_all(&subagents).expect("subagents dir");
    let path = subagents.join("agent-a1b2c3d4.jsonl");
    let sidechain = |mut record: serde_json::Value| {
        record["isSidechain"] = json!(true);
        record["agentId"] = json!("a1b2c3d4");
        record
    };
    let tool_use = json!({
        "parentUuid": "20000000-0000-4000-8000-000000000001", "type": "assistant",
        "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "/work/a.rs"}}
        ]},
        "uuid": "20000000-0000-4000-8000-000000000002", "timestamp": "2026-10-01T10:00:01.000Z"
    });
    let tool_result = json!({
        "parentUuid": "20000000-0000-4000-8000-000000000002", "type": "user",
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "fn a() {}"}
        ]},
        "uuid": "20000000-0000-4000-8000-000000000003", "timestamp": "2026-10-01T10:00:02.000Z"
    });
    let attachment = json!({
        "parentUuid": "20000000-0000-4000-8000-000000000003", "type": "attachment",
        "attachment": {"type": "edited_text_file"},
        "uuid": "20000000-0000-4000-8000-000000000004", "timestamp": "2026-10-01T10:00:03.000Z"
    });
    write_jsonl(
        &path,
        &[
            // The parent of the first record is in the parent session's file.
            sidechain(claude_user(
                "20000000-0000-4000-8000-000000000001",
                Some("30000000-0000-4000-8000-00000000000f"),
                "List the functions",
            )),
            sidechain(tool_use),
            sidechain(tool_result),
            sidechain(attachment),
            sidechain(claude_assistant(
                "20000000-0000-4000-8000-000000000005",
                "20000000-0000-4000-8000-000000000004",
                "One function: a",
            )),
        ],
    );

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(
        conversation(&events),
        vec![
            "user:List the functions",
            "tool:Read",
            "result:fn a() {}",
            "assistant:One function: a",
        ],
        "a sub-agent transcript converts in full, in file order"
    );
}

// --- Class 4: records under a parent the file does not hold ----------------

/// A resumed, forked or compacted session: part-way through the file a record
/// points at a parent the file does not hold, and the rest of the
/// conversation chains from it. Those records must be read, and stay in file
/// order relative to the records around them.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class4_records_under_a_missing_parent_are_kept_in_file_order() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("resumed.jsonl");
    write_jsonl(
        &path,
        &[
            claude_user(
                "40000000-0000-4000-8000-000000000001",
                None,
                "First question",
            ),
            claude_assistant(
                "40000000-0000-4000-8000-000000000002",
                "40000000-0000-4000-8000-000000000001",
                "First answer",
            ),
            // The chain breaks here: this parent is in another file.
            claude_user(
                "40000000-0000-4000-8000-000000000003",
                Some("50000000-0000-4000-8000-0000000000ff"),
                "Second question",
            ),
            claude_assistant(
                "40000000-0000-4000-8000-000000000004",
                "40000000-0000-4000-8000-000000000003",
                "Second answer",
            ),
            json!({"type": "file-history-snapshot", "messageId": "m2", "snapshot": {}}),
            claude_user(
                "40000000-0000-4000-8000-000000000005",
                Some("40000000-0000-4000-8000-000000000004"),
                "Third question",
            ),
            // An unrelated root after the broken chain must not overtake it.
            claude_user(
                "40000000-0000-4000-8000-000000000006",
                None,
                "Fourth question",
            ),
        ],
    );

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(
        conversation(&events),
        vec![
            "user:First question",
            "assistant:First answer",
            "user:Second question",
            "assistant:Second answer",
            "user:Third question",
            "user:Fourth question",
        ]
    );
    assert_eq!(events.len(), 7, "every record is read, metadata included");
}

/// The causal gate still does its job in a complete read: when an answer is
/// written before the question it answers (Claude Code's inverted batches),
/// the question, which the file does hold, is waited for.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_keeps_restoring_causal_order_of_inverted_batches() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("inverted.jsonl");
    write_jsonl(
        &path,
        &[
            claude_assistant(
                "60000000-0000-4000-8000-000000000002",
                "60000000-0000-4000-8000-000000000001",
                "The answer",
            ),
            claude_user("60000000-0000-4000-8000-000000000001", None, "The question"),
        ],
    );

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(
        conversation(&events),
        vec!["user:The question", "assistant:The answer"]
    );
}

/// A corrupt chain, whose parents are in the file but can never be released
/// before their children (a cycle), does not keep a complete read waiting for
/// a parent: the gate still holds both records when the file ends, and
/// stopping the watcher releases them in file order.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_returns_when_a_chain_never_resolves() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("cycle.jsonl");
    write_jsonl(
        &path,
        &[
            claude_user(
                "b0000000-0000-4000-8000-000000000001",
                Some("b0000000-0000-4000-8000-000000000002"),
                "First in the file",
            ),
            claude_assistant(
                "b0000000-0000-4000-8000-000000000002",
                "b0000000-0000-4000-8000-000000000001",
                "Second in the file",
            ),
        ],
    );

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(
        conversation(&events),
        vec!["user:First in the file", "assistant:Second in the file"]
    );
}

/// A last line without a newline (a transcript cut off mid-write) does not
/// keep a complete read waiting for the rest of the line.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_returns_when_the_last_line_is_unterminated() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("cut.jsonl");
    let first = claude_user("70000000-0000-4000-8000-000000000001", None, "Kept");
    std::fs::write(&path, format!("{first}\n{{\"type\":\"assistant\",\"mess")).expect("write");

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(conversation(&events), vec!["user:Kept"]);
}

/// Copilot's watcher reports itself caught up only once a partial last line is
/// complete; a complete read must stop at the end of the bytes instead.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_of_copilot_returns_when_the_last_line_is_unterminated() {
    let dir = TempDir::new().expect("temp dir");
    let session = dir.path().join("session-state/00000000-0000-4000-8000-000000000003");
    std::fs::create_dir_all(&session).expect("session dir");
    let path = session.join("events.jsonl");
    let first = json!({
        "type": "user.message", "data": {"content": "Kept"},
        "id": "a0000000-0000-4000-8000-000000000001",
        "timestamp": "2026-10-01T10:00:00.000Z", "parentId": null
    });
    std::fs::write(&path, format!("{first}\n{{\"type\":\"user.mess")).expect("write");

    let events = read_all(CopilotSessionWatcher::new(path)).await;

    assert_eq!(
        conversation(&events),
        vec!["user:Kept"],
        "the complete record is read and the cut-off one is not: {events:#?}"
    );
}

// --- Class 5: a starved watcher ---------------------------------------------

/// Codex records in the shapes class 5 lost (`function_call`,
/// `function_call_output`, `message/output_text`), each producing one event,
/// enough of them to take several reads of the watcher's 8 KiB buffer.
fn codex_tail_records(count: usize) -> Vec<serde_json::Value> {
    let filler = "x".repeat(160);
    let mut records = Vec::new();
    for index in 0..count {
        let call_id = format!("call_{index}");
        records.push(match index % 3 {
            0 => json!({"timestamp": "2026-10-01T10:00:00.000Z", "type": "response_item",
                        "payload": {"type": "function_call", "name": "exec_command",
                                    "arguments": json!({"cmd": filler}).to_string(),
                                    "call_id": call_id}}),
            1 => json!({"timestamp": "2026-10-01T10:00:00.000Z", "type": "response_item",
                        "payload": {"type": "function_call_output",
                                    "call_id": format!("call_{}", index - 1),
                                    "output": filler}}),
            _ => json!({"timestamp": "2026-10-01T10:00:00.000Z", "type": "response_item",
                        "payload": {"type": "message", "role": "assistant",
                                    "content": [{"type": "output_text",
                                                 "text": format!("Message {index}")}]}}),
        });
    }
    records
}

/// On a loaded host the watcher task is starved between two reads for longer
/// than the read used to wait for the next event, and everything after the
/// first read was lost. A complete read waits for the watcher to reach the end
/// of the file, however long that takes.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class5_starved_codex_watcher_loses_no_tail() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("rollout-2026-10-01T10-00-00-starved.jsonl");
    let records = codex_tail_records(150);
    write_jsonl(&path, &records);
    let bytes = std::fs::metadata(&path).expect("metadata").len();
    assert!(bytes > 3 * 8192, "the fixture takes several reads");

    let watcher = CodexSessionWatcher::new(path).with_read_pause(STARVED_READ_PAUSE);
    let events = read_all(watcher).await;

    assert_eq!(
        events.len(),
        records.len(),
        "one event per record, tail included"
    );
    assert_eq!(
        conversation(&events).last().map(String::as_str),
        Some("assistant:Message 149"),
        "the last record of the file is read"
    );
}

/// The same starvation under the Claude Code watcher.
#[tokio::test]
#[serial_test::parallel(env)]
async fn class5_starved_claude_watcher_loses_no_tail() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("starved.jsonl");
    let filler = "y".repeat(160);
    let mut records = Vec::new();
    let mut parent: Option<String> = None;
    for index in 0..120 {
        let uuid = format!("80000000-0000-4000-8000-{index:012}");
        records.push(if index % 2 == 0 {
            claude_user(
                &uuid,
                parent.as_deref(),
                &format!("Question {index} {filler}"),
            )
        } else {
            claude_assistant(
                &uuid,
                parent.as_deref().expect("a parent"),
                &format!("Answer {index}"),
            )
        });
        parent = Some(uuid);
    }
    write_jsonl(&path, &records);
    assert!(std::fs::metadata(&path).expect("metadata").len() > 3 * 8192);

    let watcher = ClaudeCodeSessionWatcher::new(path).with_read_pause(STARVED_READ_PAUSE);
    let events = read_all(watcher).await;

    assert_eq!(events.len(), records.len());
    assert_eq!(
        conversation(&events).last().map(String::as_str),
        Some("assistant:Answer 119")
    );
}

// --- Sources a watcher cannot read ------------------------------------------

/// The watchers retry a source they cannot open or read, which suits a live
/// session that may still appear. A complete source that cannot be read will
/// not become readable by waiting, so a one-shot read reports it instead of
/// waiting forever.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_of_an_unreadable_file_fails_instead_of_hanging() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("unreadable.jsonl");
    write_jsonl(
        &path,
        &[claude_user(
            "90000000-0000-4000-8000-000000000001",
            None,
            "Hidden",
        )],
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))
        .expect("make the fixture unreadable");
    if std::fs::File::open(&path).is_ok() {
        // Running with CAP_DAC_OVERRIDE (root): permissions cannot make the
        // file unreadable, so there is no unreadable source to test.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok();
        return;
    }

    for mut watcher in [
        Box::new(ClaudeCodeSessionWatcher::new(path.clone())) as Box<dyn SessionFileWatcher>,
        Box::new(CodexSessionWatcher::new(path.clone())),
        Box::new(CopilotSessionWatcher::new(path.clone())),
    ] {
        let result = tokio::time::timeout(HANG_GUARD, read_complete_session_file(watcher.as_mut()))
            .await
            .expect("a one-shot read of an unreadable file must return");
        assert!(
            matches!(&result, Err(super::SessionWatcherError::Io(error))
                if error.kind() == std::io::ErrorKind::PermissionDenied),
            "{:?}: {result:?}",
            watcher.agent_type()
        );
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).ok();
}

/// A directory opens like a file on Unix but cannot be read as one; the read
/// reports that instead of retrying the read forever.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_of_a_directory_fails_instead_of_hanging() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("not-a-file.jsonl");
    std::fs::create_dir(&path).expect("directory");
    std::fs::write(path.join("filler"), "x").expect("make the directory non-empty");

    let mut watcher = ClaudeCodeSessionWatcher::new(path);
    let result = tokio::time::timeout(HANG_GUARD, read_complete_session_file(&mut watcher))
        .await
        .expect("a one-shot read of a directory must return");
    assert!(
        matches!(result, Err(super::SessionWatcherError::Io(_))),
        "{result:?}"
    );
}

/// A source that does not exist is an error, not an empty session.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_of_a_missing_file_fails() {
    let dir = TempDir::new().expect("temp dir");
    let mut watcher = ClaudeCodeSessionWatcher::new(dir.path().join("missing.jsonl"));
    let result = tokio::time::timeout(HANG_GUARD, read_complete_session_file(&mut watcher))
        .await
        .expect("a one-shot read of a missing file must return");
    assert!(
        matches!(&result, Err(super::SessionWatcherError::Io(error))
            if error.kind() == std::io::ErrorKind::NotFound),
        "{result:?}"
    );
}

/// A SQLite store the watcher cannot scan (here, a file that is not a
/// database) is retried forever by a live watcher, which expects a
/// concurrently written store to become readable. A complete read ends
/// instead, and reports that it did not reach the end of the store rather
/// than returning an empty session.
#[tokio::test]
#[serial_test::parallel(env)]
async fn complete_read_of_an_unscannable_sqlite_store_fails_as_stopped() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("sessions.db");
    std::fs::write(&path, "this is not a SQLite database, only bytes\n").expect("write");

    for mut watcher in [
        Box::new(super::GooseSessionWatcher::new_pinned(
            path.clone(),
            "20261001_1".to_string(),
        )) as Box<dyn SessionFileWatcher>,
        Box::new(super::OpenCodeSessionWatcher::new_pinned(
            path.clone(),
            "ses_synthetic".to_string(),
        )),
    ] {
        let result = tokio::time::timeout(HANG_GUARD, read_complete_session_file(watcher.as_mut()))
            .await
            .expect("a one-shot read of an unscannable store must return");
        assert!(
            matches!(result, Err(super::SessionWatcherError::Stopped)),
            "{:?}: {result:?}",
            watcher.agent_type()
        );
    }
}

// --- Ending a live watch: `stop_and_drain` (FSA2 round A2) -----------------

/// Sources that put a live watcher in each of its steady states: waiting for
/// the source to appear, tailing one it has read, and retrying a source it
/// cannot parse. The returned directory owns them.
fn live_watcher_sources() -> (TempDir, [std::path::PathBuf; 3]) {
    let dir = TempDir::new().expect("temp dir");
    let missing = dir.path().join("missing.jsonl");
    let present = dir.path().join("present.jsonl");
    let garbage = dir.path().join("garbage.db");
    write_jsonl(&present, &[claude_user("u1", None, "hello")]);
    std::fs::write(&garbage, "neither JSONL nor SQLite\n").expect("write");
    (dir, [missing, present, garbage])
}

/// Every watcher a live consumer runs (the recorder's `make_watcher`, the
/// in-VM replay's `native_session_watcher`), on `path`.
fn every_live_watcher(path: &Path) -> Vec<Box<dyn SessionFileWatcher>> {
    let path = path.to_path_buf();
    vec![
        Box::new(ClaudeCodeSessionWatcher::new(path.clone())),
        Box::new(CodexSessionWatcher::new(path.clone())),
        Box::new(CopilotSessionWatcher::new(path.clone())),
        Box::new(super::GeminiSessionWatcher::new(path.clone())),
        Box::new(super::QwenSessionWatcher::new(path.clone())),
        Box::new(super::GrokSessionWatcher::new(path.clone())),
        Box::new(super::AntiGravitySessionWatcher::new(path.clone())),
        Box::new(super::GooseSessionWatcher::new(path.clone())),
        Box::new(super::GooseSessionWatcher::new_pinned(
            path.clone(),
            "20261001_1".to_string(),
        )),
        Box::new(super::OpenCodeSessionWatcher::new_pinned(
            path,
            "ses_synthetic".to_string(),
        )),
    ]
}

/// How long a watcher is left running before a test ends the watch, so that
/// it has reached its steady state for the source.
const SETTLE: Duration = Duration::from_millis(200);

/// Every watcher a live consumer runs closes its channel when stopped, so a
/// consumer that drains the channel until it closes after `stop` always
/// returns, in every steady state.
#[tokio::test]
#[serial_test::parallel(env)]
async fn stop_and_drain_returns_for_every_watcher_in_every_state() {
    let (_dir, sources) = live_watcher_sources();
    for path in &sources {
        for mut watcher in every_live_watcher(path) {
            let agent = watcher.agent_type();
            let Ok(mut rx) = watcher.start(false).await else {
                // A watcher that refuses to start has no channel to drain.
                continue;
            };
            tokio::time::sleep(SETTLE).await;
            tokio::time::timeout(HANG_GUARD, super::stop_and_drain(watcher.as_mut(), &mut rx))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "{agent:?} on {}: the channel did not close after stop",
                        path.display()
                    )
                })
                .unwrap_or_else(|error| panic!("{agent:?} on {}: {error}", path.display()));
        }
    }
}

/// Dropping a running watcher without stopping it ends its watch task, in
/// every steady state: the task's end is observed as its channel closing.
///
/// Before this, the task outlived the handle and kept polling its source
/// until it next failed to send an event, which for a source that no longer
/// grows is never. Callers drop watchers this way: the PTY adapter aborts its
/// forwarding task (`pty_running_agent`), and the in-VM `--follow` child ends
/// a file's forwarding task when its output fails.
#[tokio::test]
#[serial_test::parallel(env)]
async fn dropping_a_running_watcher_ends_its_task_in_every_state() {
    let (_dir, sources) = live_watcher_sources();
    for path in &sources {
        for mut watcher in every_live_watcher(path) {
            let agent = watcher.agent_type();
            let Ok(mut rx) = watcher.start(false).await else {
                continue;
            };
            tokio::time::sleep(SETTLE).await;
            drop(watcher);
            tokio::time::timeout(HANG_GUARD, async { while rx.recv().await.is_some() {} })
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "{agent:?} on {}: the watch task outlived its dropped watcher",
                        path.display()
                    )
                });
        }
    }
}

/// A live Claude Code watch ended right after a record whose parent is in
/// another file delivers that record: the live gate holds it for
/// `CAUSAL_HOLD_LIMIT`, and `stop_and_drain` releases it at once, after its
/// predecessor in the file.
#[tokio::test]
#[serial_test::parallel(env)]
async fn stop_and_drain_delivers_what_the_live_causal_gate_holds() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("live.jsonl");
    write_jsonl(
        &path,
        &[
            claude_user("u1", None, "first"),
            claude_user("u2", Some("parent-in-another-file"), "held"),
        ],
    );
    let mut watcher = ClaudeCodeSessionWatcher::new(path.clone());
    let mut rx = watcher.start(false).await.expect("start");
    let read_to_end = tokio::time::timeout(HANG_GUARD, async {
        while !watcher.has_read_to_end() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    read_to_end.await.expect("the live watcher reads the file");
    // The gate now holds "held" (`is_caught_up` is false) until its wall-clock
    // limit; the consumer stops the watcher here rather than wait for it.

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events.extend(
        tokio::time::timeout(HANG_GUARD, super::stop_and_drain(&mut watcher, &mut rx))
            .await
            .expect("stop_and_drain returns")
            .expect("stop"),
    );
    assert_eq!(conversation(&events), ["user:first", "user:held"]);
}

// --- FSA2 round C2: Claude Code records with several content blocks --------

/// Every event a read yields, with what tells the blocks of one record apart:
/// thinking from text, a failed result from a successful one, and each call
/// and result by its ID.
fn blocks(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.entry_type {
            SessionEntryType::UserMessage { content } => Some(format!("user:{content}")),
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } if !content.is_empty() => Some(if *is_thinking {
                format!("thinking:{content}")
            } else {
                format!("assistant:{content}")
            }),
            SessionEntryType::ToolUse {
                tool_name, tool_id, ..
            } => Some(format!(
                "call:{tool_name}:{}",
                tool_id.as_deref().unwrap_or_default()
            )),
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => Some(format!(
                "{}:{tool_id}:{content}",
                if *is_error { "failed" } else { "result" }
            )),
            _ => None,
        })
        .collect()
}

/// A turn whose records each hold several content blocks, as Claude Code
/// before 2.1 and other writers of the format (the Messages API's own shape)
/// write them, and as Claude Code 2.1 still writes a user record that
/// follows a tool result with text: an assistant record with a thinking
/// block, text and two calls, and a user record with both results (the second
/// a failure) and a line of text. Synthetic; only the structure is real.
/// Returns `(prompt, calls, results, answer)`.
fn claude_multi_block_turn() -> [serde_json::Value; 4] {
    let session = "00000000-0000-4000-8000-0000000000c2";
    let record = |kind: &str, uuid: &str, parent: Option<&str>, content: serde_json::Value| {
        json!({
            "parentUuid": parent, "isSidechain": false, "userType": "external",
            "cwd": "/work/project", "sessionId": session, "version": "2.0.15",
            "type": kind, "message": {"role": kind, "content": content},
            "uuid": uuid, "timestamp": "2026-10-01T10:00:00.000Z"
        })
    };
    [
        record("user", "c2-prompt", None, json!("Compare the two files.")),
        record(
            "assistant",
            "c2-calls",
            Some("c2-prompt"),
            json!([
                {"type": "thinking", "thinking": "Both files are needed.", "signature": "sig"},
                {"type": "text", "text": "Reading both."},
                {"type": "tool_use", "id": "toolu_c2_a", "name": "Read", "input": {"file_path": "a.txt"}},
                {"type": "tool_use", "id": "toolu_c2_b", "name": "Read", "input": {"file_path": "b.txt"}}
            ]),
        ),
        record(
            "user",
            "c2-results",
            Some("c2-calls"),
            json!([
                {"type": "tool_result", "tool_use_id": "toolu_c2_a", "content": "alpha"},
                {"type": "tool_result", "tool_use_id": "toolu_c2_b", "content": "no such file", "is_error": true},
                {"type": "text", "text": "Use the first one."}
            ]),
        ),
        record(
            "assistant",
            "c2-answer",
            Some("c2-results"),
            json!([{"type": "text", "text": "Done."}]),
        ),
    ]
}

/// What the multi-block turn converts to: every block, in block order, each
/// record after the record it hangs from.
const MULTI_BLOCK_TURN: [&str; 9] = [
    "user:Compare the two files.",
    "thinking:Both files are needed.",
    "assistant:Reading both.",
    "call:Read:toolu_c2_a",
    "call:Read:toolu_c2_b",
    "result:toolu_c2_a:alpha",
    "failed:toolu_c2_b:no such file",
    "user:Use the first one.",
    "assistant:Done.",
];

/// A complete read yields every block of a record, in block order, and the
/// causal gate keeps a record's blocks together when it puts the records in
/// order: the calls and results are on disk before the prompt they hang from.
#[tokio::test]
#[serial_test::parallel(env)]
async fn c2_complete_read_yields_every_block_of_every_record_in_order() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("multi-block.jsonl");
    let [prompt, calls, results, answer] = claude_multi_block_turn();
    write_jsonl(&path, &[calls, results, prompt, answer]);

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(blocks(&events), MULTI_BLOCK_TURN);
}

/// A live watcher holds a multi-block record whose parent has not reached
/// the file yet, and releases all of its blocks, in block order, when the
/// parent arrives, before the records that hang from it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn c2_live_watcher_releases_every_block_of_a_held_record_in_order() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("multi-block-live.jsonl");
    let [prompt, calls, results, answer] = claude_multi_block_turn();
    write_jsonl(&path, &[calls, results]);
    let mut watcher = ClaudeCodeSessionWatcher::new(path.clone());
    let mut rx = watcher.start(false).await.expect("start");
    tokio::time::timeout(HANG_GUARD, async {
        while !watcher.has_read_to_end() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the live watcher reads the file");
    assert!(
        rx.try_recv().is_err(),
        "records whose parent has not arrived are held"
    );

    let mut text = String::new();
    for record in [&prompt, &answer] {
        text.push_str(&record.to_string());
        text.push('\n');
    }
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
    std::io::Write::write_all(&mut file, text.as_bytes()).expect("append the prompt");
    drop(file);
    let appended = std::time::Instant::now();

    // Caught up: every byte read and nothing held. The prompt released the
    // held records; nothing waited for the hold limit or for `stop`.
    tokio::time::timeout(HANG_GUARD, async {
        while !(watcher.has_read_to_end() && watcher.is_caught_up()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the watcher reads the parent and releases what it held");
    assert!(
        appended.elapsed() < super::CAUSAL_HOLD_LIMIT,
        "the parent released the held records; the hold limit did not"
    );
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let after_stop = super::stop_and_drain(&mut watcher, &mut rx).await.expect("stop");
    assert!(
        blocks(&after_stop).is_empty(),
        "nothing was left for `stop` to release: {after_stop:?}"
    );

    assert_eq!(blocks(&events), MULTI_BLOCK_TURN);
}

/// A live watcher that sees a multi-block record half written converts none
/// of its blocks until the line is complete, and then converts all of them,
/// in block order, once.
#[tokio::test]
#[serial_test::parallel(env)]
async fn c2_live_watcher_converts_a_partly_written_multi_block_record_once_whole() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("multi-block-partial.jsonl");
    let [prompt, calls, results, answer] = claude_multi_block_turn();
    let calls = calls.to_string();
    let (head, tail) = calls.split_at(calls.len() / 2);
    std::fs::write(&path, format!("{prompt}\n{head}")).expect("write a partial record");
    let mut watcher = ClaudeCodeSessionWatcher::new(path.clone());
    let mut rx = watcher.start(false).await.expect("start");

    let mut events = Vec::new();
    tokio::time::timeout(HANG_GUARD, async {
        while events.is_empty() {
            match rx.recv().await {
                Some(event) => events.push(event),
                None => panic!("the watcher stopped"),
            }
        }
    })
    .await
    .expect("the live watcher delivers the complete prompt");
    tokio::time::sleep(SETTLE).await;
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert_eq!(
        blocks(&events),
        [MULTI_BLOCK_TURN[0]],
        "no block of a half-written record is converted"
    );

    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
    std::io::Write::write_all(
        &mut file,
        format!("{tail}\n{results}\n{answer}\n").as_bytes(),
    )
    .expect("finish the record");
    drop(file);
    tokio::time::timeout(HANG_GUARD, async {
        while !(watcher.has_read_to_end() && watcher.is_caught_up()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the watcher reads the rest");
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events.extend(super::stop_and_drain(&mut watcher, &mut rx).await.expect("stop"));

    assert_eq!(blocks(&events), MULTI_BLOCK_TURN);
}

// --- A re-appended Claude Code record (issue 2026-10-22) -------------------

/// The re-appended copies a read yields: `Unknown` events that keep the
/// copy's raw line, in the order of the copies in the file.
fn re_appended_copies(events: &[SessionFileEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|event| {
            matches!(&event.entry_type, SessionEntryType::Unknown { description }
                if description.starts_with("Claude Code record written again"))
        })
        .map(|event| event.raw_json.clone().expect("a copy keeps its raw line"))
        .collect()
}

/// Claude Code 2.1 sometimes writes a transcript record a second time,
/// whole (the same `uuid` and `parentUuid`), far after the first copy. It
/// keys a transcript's messages by `uuid` when it loads one, so the copy is
/// the same message: the read converts it once, at its first place, and
/// hands the copy on as an `Unknown` event that keeps its raw line
/// (Native-Session-Migration.md R2, "A record written again").
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_re_appended_claude_record_converts_once() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("re-appended.jsonl");
    let [prompt, calls, results, answer] = claude_multi_block_turn();
    write_jsonl(
        &path,
        &[
            prompt,
            calls.clone(),
            results.clone(),
            answer,
            results.clone(),
            calls.clone(),
        ],
    );

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    assert_eq!(blocks(&events), MULTI_BLOCK_TURN);
    assert_eq!(
        re_appended_copies(&events),
        [results.to_string(), calls.to_string()],
        "each copy is kept as its raw line, once"
    );
}

/// A watch that starts at a byte offset (a resumed transcript followed from
/// its length) has not read the records before it, but they converted
/// earlier: a copy of one of them appended after the offset converts to
/// nothing new either.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_watch_from_an_offset_does_not_convert_a_copy_of_an_earlier_record() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("re-appended-after-offset.jsonl");
    let [prompt, calls, results, answer] = claude_multi_block_turn();
    write_jsonl(&path, &[prompt, calls, results.clone(), answer]);
    let start = std::fs::metadata(&path).expect("metadata").len();

    let mut watcher = ClaudeCodeSessionWatcher::new(path.clone());
    let mut rx = watcher.start_at(super::WatchStart::Offset(start)).await.expect("start");
    let next = claude_user("c2-next", Some("c2-answer"), "Thanks.");
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).expect("open");
    std::io::Write::write_all(&mut file, format!("{results}\n{next}\n").as_bytes())
        .expect("append");
    drop(file);
    tokio::time::timeout(HANG_GUARD, async {
        while !(watcher.has_read_to_end() && watcher.is_caught_up()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the watcher reads the appended records");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events.extend(super::stop_and_drain(&mut watcher, &mut rx).await.expect("stop"));

    assert_eq!(blocks(&events), ["user:Thanks."]);
    assert_eq!(re_appended_copies(&events), [results.to_string()]);
}

/// Only an identical line is a copy. A record that reuses an earlier
/// record's `uuid` with different content is not shown to be the same
/// message, so it converts as written: treating it as a copy would drop its
/// content (Native-Session-Migration.md R2, "A record written again").
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_record_reusing_a_uuid_with_other_content_converts_as_written() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("reused-uuid.jsonl");
    let [prompt, calls, results, answer] = claude_multi_block_turn();
    let mut reused = answer.clone();
    reused["message"]["content"] = json!([{"type": "text", "text": "Done, and checked."}]);
    write_jsonl(&path, &[prompt, calls, results, answer, reused]);

    let events = read_all(ClaudeCodeSessionWatcher::new(path)).await;

    let mut expected = MULTI_BLOCK_TURN.map(str::to_string).to_vec();
    expected.push("assistant:Done, and checked.".to_string());
    assert_eq!(blocks(&events), expected);
    assert!(re_appended_copies(&events).is_empty(), "{events:?}");
}
