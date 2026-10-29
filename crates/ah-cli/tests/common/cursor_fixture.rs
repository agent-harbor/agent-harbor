// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Synthetic Cursor session stores, in the layouts and shapes
//! `docs/research/Cursor-Session-File-Format.md` documents:
//!
//! - the CLI's `~/.cursor/chats/<md5(cwd)>/<id>/store.db` (SQLite tables
//!   `blobs(id, data)` and `meta(key, value)`, content-addressed blobs whose
//!   root is an `agent.v1.ConversationStateStructure` protobuf message, and
//!   the conversation as AI SDK `CoreMessage` JSON blobs);
//! - its agent transcripts, `~/.cursor/projects/<slug(cwd)>/agent-transcripts/<id>/<id>.jsonl`,
//!   written whole without a trailing newline as Cursor writes them;
//! - the IDE's `Cursor/User/globalStorage/state.vscdb` (`cursorDiskKV` rows
//!   `composerData:<id>` and `bubbleId:<id>:<bubble>`).
//!
//! All content is synthetic; no real Cursor data is read or copied.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// A content-addressed blob: its id is the SHA-256 of its bytes.
#[derive(Debug, Clone)]
pub struct Blob {
    pub id: Vec<u8>,
    pub bytes: Vec<u8>,
}

pub fn blob(bytes: Vec<u8>) -> Blob {
    Blob {
        id: Sha256::digest(&bytes).to_vec(),
        bytes,
    }
}

pub fn json_blob(value: &Value) -> Blob {
    blob(value.to_string().into_bytes())
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// A length-delimited protobuf field.
pub fn bytes_field(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
    varint(out, (u64::from(number) << 3) | 2);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// A varint protobuf field.
pub fn varint_field(out: &mut Vec<u8>, number: u32, value: u64) {
    varint(out, u64::from(number) << 3);
    varint(out, value);
}

fn map_entry(out: &mut Vec<u8>, number: u32, key: &str, value: &[u8]) {
    let mut entry = Vec::new();
    bytes_field(&mut entry, 1, key.as_bytes());
    bytes_field(&mut entry, 2, value);
    bytes_field(out, number, &entry);
}

/// A `ConversationSummaryArchive` of `messages` (field 1).
pub fn summary_archive(messages: &[&Blob]) -> Blob {
    let mut bytes = Vec::new();
    for message in messages {
        bytes_field(&mut bytes, 1, &message.id);
    }
    bytes_field(&mut bytes, 2, b"synthetic summary");
    blob(bytes)
}

/// A `ConversationStateStructure`: current messages (field 1), archives
/// (13), workspace URIs (9), one inline sub-agent (16, with its run in 30)
/// and the start time (26).
pub fn state(
    prompt: &[&Blob],
    archives: &[&Blob],
    workspace_uris: &[&str],
    subagent: Option<(&str, &str, &[&Blob])>,
) -> Blob {
    let mut bytes = Vec::new();
    for message in prompt {
        bytes_field(&mut bytes, 1, &message.id);
    }
    for uri in workspace_uris {
        bytes_field(&mut bytes, 9, uri.as_bytes());
    }
    for archive in archives {
        bytes_field(&mut bytes, 13, &archive.id);
    }
    if let Some((id, parent_call, messages)) = subagent {
        let mut sub_state = Vec::new();
        for message in messages {
            bytes_field(&mut sub_state, 1, &message.id);
        }
        let mut persisted = Vec::new();
        bytes_field(&mut persisted, 1, &sub_state);
        varint_field(&mut persisted, 2, 1_767_225_700_000);
        map_entry(&mut bytes, 16, id, &persisted);
        let mut run = Vec::new();
        bytes_field(&mut run, 1, parent_call.as_bytes());
        bytes_field(&mut run, 2, id.as_bytes());
        map_entry(&mut bytes, 30, parent_call, &run);
    }
    varint_field(&mut bytes, 26, 1_767_225_600_000);
    blob(bytes)
}

/// Write `<home>/.cursor/chats/<workspace_hash>/<id>/store.db` holding
/// `blobs`, its metadata naming `root`.
pub fn write_cli_store(
    home: &Path,
    workspace_hash: &str,
    id: &str,
    blobs: &[&Blob],
    root: &Blob,
) -> PathBuf {
    let dir = home.join(".cursor/chats").join(workspace_hash).join(id);
    std::fs::create_dir_all(&dir).expect("create the store directory");
    let path = dir.join("store.db");
    let connection = rusqlite::Connection::open(&path).expect("create the store");
    connection.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(())).expect("WAL");
    connection
        .execute_batch(
            "CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
        )
        .expect("create the tables");
    for item in blobs.iter().chain(std::iter::once(&root)) {
        connection
            .execute(
                "INSERT OR IGNORE INTO blobs (id, data) VALUES (?1, ?2)",
                rusqlite::params![hex::encode(&item.id), item.bytes],
            )
            .expect("insert a blob");
    }
    let meta = json!({
        "agentId": id,
        "latestRootBlobId": hex::encode(&root.id),
        "name": "Synthetic Cursor chat",
        "createdAt": 1_767_225_600_000_i64,
        "mode": "default",
        "lastUsedModel": "synthetic-model",
    });
    connection
        .execute(
            "INSERT INTO meta (key, value) VALUES ('0', ?1)",
            [hex::encode(meta.to_string())],
        )
        .expect("insert the metadata");
    connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .expect("checkpoint");
    path
}

/// Cursor's project directory name for `cwd`.
pub fn project_slug(cwd: &str) -> String {
    let mut slug = String::new();
    for character in cwd.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// Write `<home>/.cursor/projects/<slug(cwd)>/agent-transcripts/<id>/<id>.jsonl`
/// with `lines`, joined by newlines and without a trailing one, as Cursor's
/// transcript writer writes a whole transcript.
pub fn write_transcript(home: &Path, cwd: &str, id: &str, lines: &[Value]) -> PathBuf {
    let dir = home
        .join(".cursor/projects")
        .join(project_slug(cwd))
        .join("agent-transcripts")
        .join(id);
    std::fs::create_dir_all(&dir).expect("create the transcript directory");
    let path = dir.join(format!("{id}.jsonl"));
    let text = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    std::fs::write(&path, text).expect("write the transcript");
    path
}

/// The macOS Cursor user directory of `home`.
pub fn ide_user_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Cursor/User")
}

/// Write the IDE's `globalStorage/state.vscdb` with `rows` in `cursorDiskKV`.
pub fn write_ide_state(home: &Path, rows: &[(String, Value)]) -> PathBuf {
    let dir = ide_user_dir(home).join("globalStorage");
    std::fs::create_dir_all(&dir).expect("create globalStorage");
    let path = dir.join("state.vscdb");
    let connection = rusqlite::Connection::open(&path).expect("create state.vscdb");
    connection
        .execute_batch(
            "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
             CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
        )
        .expect("create the tables");
    for (key, value) in rows {
        connection
            .execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, value.to_string()],
            )
            .expect("insert a row");
    }
    path
}

/// The working directory of the sample CLI store, and the MD5 that names
/// its chats directory (`printf %s /work/cursor-store | md5`).
pub const STORE_CWD: &str = "/work/cursor-store";
pub const STORE_CWD_MD5: &str = "6211b3110c15caa2ff75aa4a8a590983";
pub const STORE_ID: &str = "0c0e2f8e-5555-4666-8777-000000000001";
pub const TRANSCRIPT_CWD: &str = "/work/cursor-transcript";
pub const TRANSCRIPT_ID: &str = "0c0e2f8e-5555-4666-8777-000000000002";
pub const IDE_COMPOSER: &str = "0c0e2f8e-5555-4666-8777-000000000003";
pub const IDE_DRAFT: &str = "0c0e2f8e-5555-4666-8777-000000000004";

/// What the sample stores hold, for the expected counts.
pub struct CursorSample {
    pub store: PathBuf,
    /// The transcript Cursor wrote from the store: a duplicate copy.
    pub store_transcript: PathBuf,
    pub transcript: PathBuf,
    pub ide_state: PathBuf,
    /// Records rendered from the CLI store.
    pub store_records: u64,
    /// Of those, not converted by design.
    pub store_ignored: u64,
    pub transcript_records: u64,
    pub transcript_ignored: u64,
    /// Records of the IDE conversation with messages.
    pub ide_records: u64,
}

/// Write the sample stores under `home`, with the CLI store's workspace
/// hashed to `store_hash` (the MD5 of `store_cwd`).
pub fn write_sample(
    home: &Path,
    store_cwd: &str,
    store_hash: &str,
    transcript_cwd: &str,
    marker: &str,
) -> CursorSample {
    let system = json_blob(&json!({"role": "system", "content": "You are a synthetic agent."}));
    let context = json_blob(&json!({"role": "user", "content": [{"type": "text",
        "text": format!("<user_info>\nOS Version: synthetic\nWorkspace Path: {store_cwd}\n</user_info>")}]}));
    let first = json_blob(&json!({"role": "user", "content": [{"type": "text",
        "text": format!("<user_query>\nlist the files {marker}\n</user_query>")}]}));
    let call = json_blob(&json!({"role": "assistant", "id": "a1", "content": [
        {"type": "reasoning", "text": "Run ls.", "signature": "sig"},
        {"type": "text", "text": "Listing the files."},
        {"type": "tool-call", "toolCallId": "call-1", "toolName": "Shell",
         "args": {"command": "ls", "working_directory": store_cwd}}]}));
    let result = json_blob(&json!({"role": "tool", "id": "t1", "content": [
        {"type": "tool-result", "toolCallId": "call-1", "toolName": "Shell",
         "result": "see https://github.com/example/repo/pull/7",
         "experimental_content": [{"type": "text", "text": "see https://github.com/example/repo/pull/7"}]}]}));
    let summary = json_blob(
        &json!({"role": "user", "content": "The user listed the files.",
        "providerOptions": {"cursor": {"isSummary": true}}}),
    );
    let second = json_blob(&json!({"role": "user", "content": [{"type": "text",
        "text": "<user_query>now summarize them</user_query>"}]}));
    let redacted = json_blob(&json!({"role": "assistant", "id": "a2",
        "content": [{"type": "redacted-reasoning", "data": "opaque"}]}));
    let answer = json_blob(&json!({"role": "assistant", "id": "a3",
        "content": [{"type": "text", "text": "Two files."}]}));
    let reverted =
        json_blob(&json!({"role": "assistant", "id": "a9", "content": "an abandoned draft"}));
    let sub_message = json_blob(&json!({"role": "assistant", "content": "sub-agent findings"}));
    let archive = summary_archive(&[&first, &call, &result]);
    let root = state(
        &[&system, &context, &summary, &second, &redacted, &answer],
        &[&archive],
        &[],
        Some(("sub-1", "call-task", &[&sub_message])),
    );
    let store = write_cli_store(
        home,
        store_hash,
        STORE_ID,
        &[
            &system,
            &context,
            &first,
            &call,
            &result,
            &summary,
            &second,
            &redacted,
            &answer,
            &reverted,
            &sub_message,
            &archive,
        ],
        &root,
    );
    // The transcript Cursor writes from that store (no results, no context).
    let store_transcript = write_transcript(
        home,
        store_cwd,
        STORE_ID,
        &[
            json!({"role": "user", "message": {"content": [{"type": "text",
                "text": format!("<user_query>\nlist the files {marker}\n</user_query>")}]}}),
            json!({"role": "assistant", "message": {"content": [{"type": "text", "text": "Listing the files.\n\nRun ls."},
                {"type": "tool_use", "name": "Shell", "input": {"command": "ls"}}]}}),
        ],
    );
    // A conversation only its transcript holds; the last line unterminated.
    let transcript = write_transcript(
        home,
        transcript_cwd,
        TRANSCRIPT_ID,
        &[
            json!({"role": "user", "message": {"content": [{"type": "text",
                "text": "<user_query>\nfix the build\n</user_query>"}]}}),
            json!({"type": "turn_ended", "status": "success"}),
            json!({"role": "assistant", "message": {"content": [{"type": "text", "text": "Fixed."},
                {"type": "tool_use", "name": "Shell",
                 "input": {"command": "make", "working_directory": transcript_cwd}}]}}),
        ],
    );
    // The IDE: one conversation of bubbles in a workspace, one draft.
    let workspace = ide_user_dir(home).join("workspaceStorage/ws-1");
    std::fs::create_dir_all(&workspace).expect("create workspaceStorage");
    std::fs::write(
        workspace.join("workspace.json"),
        json!({"folder": "file:///work/cursor-ide"}).to_string(),
    )
    .expect("write workspace.json");
    let ide_state = write_ide_state(
        home,
        &[
            (
                format!("composerData:{IDE_COMPOSER}"),
                json!({"_v": 10, "composerId": IDE_COMPOSER, "name": "IDE chat",
                    "createdAt": 1_767_225_600_000_i64, "workspaceIdentifier": {"id": "ws-1"},
                    "conversationState": "~",
                    "fullConversationHeadersOnly": [{"bubbleId": "b1", "type": 1}, {"bubbleId": "b2", "type": 2}]}),
            ),
            (
                format!("bubbleId:{IDE_COMPOSER}:b1"),
                json!({"type": 1, "bubbleId": "b1", "text": "rename the module", "createdAt": 1_767_225_601_000_i64}),
            ),
            (
                format!("bubbleId:{IDE_COMPOSER}:b2"),
                json!({"type": 2, "bubbleId": "b2", "text": "Renamed.",
                    "toolFormerData": {"name": "run_terminal_cmd", "toolCallId": "tc-1",
                        "rawArgs": "{\"command\":\"git mv a b\"}", "result": "{\"output\":\"\"}", "status": "completed"}}),
            ),
            (
                format!("composerData:{IDE_DRAFT}"),
                json!({"_v": 17, "composerId": IDE_DRAFT, "isDraft": true, "conversationState": "~",
                    "fullConversationHeadersOnly": []}),
            ),
        ],
    );
    CursorSample {
        store,
        store_transcript,
        transcript,
        ide_state,
        // session + 3 archived + 6 current + sub-agent + its message + the
        // unreferenced draft.
        store_records: 13,
        // system, context, summary, redacted, sub-agent, unreferenced.
        store_ignored: 6,
        transcript_records: 3,
        transcript_ignored: 1,
        // session + 2 bubbles.
        ide_records: 3,
    }
}
