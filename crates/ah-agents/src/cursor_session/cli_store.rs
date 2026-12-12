// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Cursor CLI's conversation store, `chats/<md5(cwd)>/<agentId>/store.db`.
//!
//! `cursor-agent` (`@anysphere/agent-kv`) keeps one SQLite database per
//! conversation, in WAL mode, with two tables:
//!
//! - `blobs(id TEXT PRIMARY KEY, data BLOB)`: the content-addressed blobs, `id`
//!   the lower-case hex SHA-256 of `data`. Model messages are JSON
//!   ([`super::message`]); the conversation state and turn structure are
//!   protobuf ([`super::conversation`]); file contents the agent read are
//!   stored as blobs too.
//! - `meta(key TEXT PRIMARY KEY, value TEXT)`: one row, key `0`, whose value
//!   is the hex encoding of a JSON object: `agentId`, `latestRootBlobId` (the
//!   hex id of the latest `ConversationStateStructure` checkpoint), `name`,
//!   `createdAt` (ms), `mode`, `lastUsedModel`, and in some releases
//!   `isRunEverything`, `approvalMode`, `currentPlanUri`, `subagentInfo`.
//!
//! The store is read with the untrusted-database hardening of
//! `ah-foreign-sqlite`, read-only and honouring the WAL a running agent may
//! be writing, and without creating or writing any file beside the store
//! ([`super::conversation::open_store`]).

use crate::session_watchers::store_value_bounds::{
    CappedValueReader, MAX_RECORD_VALUE_BYTES, StoreValue, read_capped,
};
use crate::session_watchers::{JsonlFramingLimits, check_parse_cost};
use std::path::Path;
use std::sync::OnceLock;

use ah_foreign_sqlite::ForeignOpenOptions;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::Value;

use super::conversation::{
    BlobSource, ConversationState, CursorRecord, CursorStoreError, Renderer, SessionFacts,
    as_model_message, message_record, render_messages, render_session,
};
use super::paths;

/// What one read of a CLI store holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliStoreRead {
    /// The conversation id (`agentId`).
    pub session_id: String,
    /// The rendered records ([`super::conversation`]), in order.
    pub records: Vec<CursorRecord>,
    /// How many model messages the conversation holds.
    pub message_count: usize,
}

/// How a store is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliReadMode {
    /// Read once, completely: the message blobs no checkpoint references are
    /// rendered too (`origin: "unreferenced"`), and the whole file is checked
    /// with `PRAGMA quick_check` first.
    Complete,
    /// One poll of a live store: only what the latest checkpoint references,
    /// since a message written moments ago may not be referenced *yet*.
    Poll,
}

/// Open a CLI store read-only (see the module docs and
/// [`super::conversation::open_store`]).
fn open(path: &Path, mode: CliReadMode) -> Result<Connection, CursorStoreError> {
    let options = match mode {
        CliReadMode::Complete => ForeignOpenOptions::new(),
        CliReadMode::Poll => ForeignOpenOptions::new().polling(),
    };
    super::conversation::open_store(path, options)
}

/// The `blobs` table as a [`BlobSource`].
struct Blobs<'a> {
    connection: &'a Connection,
    path: &'a Path,
}

impl BlobSource for Blobs<'_> {
    fn blob(&self, id: &[u8]) -> Result<Option<Vec<u8>>, CursorStoreError> {
        // The blob is fetched through a capped reader, never selected: one
        // longer than a record is not read, and reads as missing (SEC-681).
        self.connection
            .query_row(
                "SELECT rowid, typeof(data) FROM blobs WHERE id = ?1",
                [hex::encode(id)],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .and_then(|row| match row {
                Some((rowid, value_type)) => {
                    read_capped(self.connection, "blobs", "data", rowid, &value_type)
                }
                None => Ok(None),
            })
            .map_err(|source| CursorStoreError::Query {
                path: self.path.display().to_string(),
                source,
            })
    }
}

/// The store's metadata object (`meta` row `0`, hex-encoded JSON; a plain
/// JSON value is accepted too).
fn read_metadata(connection: &Connection, path: &Path) -> Result<Value, CursorStoreError> {
    let metadata_error = |detail| CursorStoreError::Metadata {
        path: path.display().to_string(),
        detail,
    };
    // Fetched through a capped reader, never selected (SEC-681).
    let value: Option<Vec<u8>> = connection
        .query_row(
            "SELECT rowid, typeof(value) FROM meta WHERE key = '0'",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .and_then(|row| match row {
            Some((rowid, value_type)) => {
                read_capped(connection, "meta", "value", rowid, &value_type)
            }
            None => Ok(None),
        })
        .map_err(|source| CursorStoreError::Query {
            path: path.display().to_string(),
            source,
        })?;
    let value = value.ok_or_else(|| metadata_error("no metadata row"))?;
    let value = String::from_utf8(value).map_err(|_| metadata_error("metadata is not UTF-8"))?;
    let text = match hex::decode(value.trim()) {
        Ok(bytes) => {
            String::from_utf8(bytes).map_err(|_| metadata_error("metadata is not UTF-8"))?
        }
        Err(_) => value,
    };
    check_parse_cost(text.as_bytes(), &JsonlFramingLimits::SESSION_WATCHERS)
        .map_err(|_| metadata_error("metadata is too costly to parse"))?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| metadata_error("metadata is not a JSON object"))
}

/// Read a CLI store: its `session` record and every message ([`CliReadMode`]).
///
/// # Errors
///
/// [`CursorStoreError`] when the store cannot be opened or queried, its
/// metadata is not `cursor-agent`'s, or its latest checkpoint is missing or
/// undecodable. A store whose metadata names no checkpoint yet holds an empty
/// conversation (`cursor-agent` starts every conversation that way).
pub fn read_cli_store(path: &Path, mode: CliReadMode) -> Result<CliStoreRead, CursorStoreError> {
    if paths::CursorSourceKind::of_path(path) != Some(paths::CursorSourceKind::CliStore) {
        return Err(CursorStoreError::NotAStore(path.display().to_string()));
    }
    let connection = open(path, mode)?;
    let metadata = read_metadata(&connection, path)?;
    let text = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let session_id = text("agentId")
        .map(str::to_string)
        .or_else(|| paths::conversation_id_from_path(path))
        .unwrap_or_default();
    let blobs = Blobs {
        connection: &connection,
        path,
    };
    let state = match text("latestRootBlobId") {
        Some(root) => {
            let root_id = hex::decode(root).map_err(|_| CursorStoreError::Metadata {
                path: path.display().to_string(),
                detail: "latestRootBlobId is not hex",
            })?;
            let bytes = blobs.blob(&root_id)?.ok_or_else(|| CursorStoreError::MissingRoot {
                path: path.display().to_string(),
            })?;
            ConversationState::decode(&bytes).map_err(|source| CursorStoreError::Undecodable {
                path: path.display().to_string(),
                source: Box::new(source),
            })?
        }
        None => ConversationState::default(),
    };
    let (cwd, cwd_source) = cli_store_cwd(path, &blobs, &state)?;
    let facts = SessionFacts {
        store: "cli",
        session_id: session_id.clone(),
        title: text("name").map(str::to_string),
        created_at_ms: metadata.get("createdAt").and_then(Value::as_i64),
        model: text("lastUsedModel").map(str::to_string),
        mode: text("mode").map(str::to_string),
        cwd,
        cwd_source,
    };
    let mut renderer = Renderer::default();
    render_session(&mut renderer, &facts, &state);
    render_messages(&mut renderer, &blobs, &state, None, 0)?;
    if mode == CliReadMode::Complete {
        render_unreferenced(&mut renderer, &connection, path)?;
    }
    let records = renderer.finish();
    let message_count = records.iter().filter(|record| record.key.starts_with("message:")).count();
    Ok(CliStoreRead {
        session_id,
        records,
        message_count,
    })
}

/// Render the model messages no checkpoint references, in the order they
/// were written (`rowid`), as `origin: "unreferenced"` records.
fn render_unreferenced(
    renderer: &mut Renderer,
    connection: &Connection,
    path: &Path,
) -> Result<(), CursorStoreError> {
    let query_error = |source| CursorStoreError::Query {
        path: path.display().to_string(),
        source,
    };
    // Each blob is fetched through a capped reader, never selected (SEC-681).
    let mut statement = connection
        .prepare("SELECT rowid, id, typeof(data) FROM blobs ORDER BY rowid")
        .map_err(query_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(query_error)?;
    let mut values = CappedValueReader::new(connection, "blobs", "data", MAX_RECORD_VALUE_BYTES);
    let mut unreferenced = Vec::new();
    for row in rows {
        let (rowid, id, value_type) = row.map_err(query_error)?;
        let Ok(id) = hex::decode(&id) else {
            continue;
        };
        if renderer.has_rendered(&id) {
            continue;
        }
        let StoreValue::Bytes(data) = values.read(rowid, &value_type).map_err(query_error)? else {
            continue;
        };
        if let Some(message) = as_model_message(&data) {
            unreferenced.push((id, message));
        }
    }
    for (id, message) in unreferenced {
        renderer.push(
            format!("message:{}", hex::encode(&id)),
            &message_record("unreferenced", &id, None, None, message),
        );
    }
    Ok(())
}

/// Lines of the `<user_info>` block that name the workspace.
fn workspace_line_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?m)^\s*(?:Workspace Path|Current working directory)\s*:\s*(\S.*?)\s*$")
            .expect("a fixed pattern compiles")
    })
}

/// The working directory of a CLI store's conversation, and how it was
/// established.
///
/// The candidates are the recorded workspace URIs (state field 9), then the
/// `Workspace Path:` and `Current working directory:` lines of the
/// `<user_info>` block Cursor injects into the first user message. The first
/// candidate whose MD5 is the store's `chats/<md5>` directory is the
/// directory `cursor-agent` ran in (`verified`); without one, the first
/// workspace URI (`workspace-uri`), else the first `<user_info>` path
/// (`user-info`), is taken as recorded.
fn cli_store_cwd(
    path: &Path,
    blobs: &dyn BlobSource,
    state: &ConversationState,
) -> Result<(Option<String>, Option<&'static str>), CursorStoreError> {
    let mut uris: Vec<String> = Vec::new();
    for uri in &state.workspace_uris {
        if let Some(path) = paths::file_uri_path(uri) {
            uris.push(path.to_string_lossy().into_owned());
        }
    }
    let mut injected: Vec<String> = Vec::new();
    // The context block opens the conversation: in the first archive once it
    // was compacted, else among the current messages.
    let mut message_ids: Vec<Vec<u8>> = Vec::new();
    if let Some(archive_id) = state.summary_archives.first() {
        if let Some(archive) = blobs.blob(archive_id)? {
            if let Ok(fields) = super::wire::fields(&archive) {
                message_ids
                    .extend(super::wire::bytes_of(&fields, 1).into_iter().map(<[u8]>::to_vec));
            }
        }
    }
    message_ids.extend(state.root_prompt_messages.iter().cloned());
    for id in &message_ids {
        let Some(bytes) = blobs.blob(id)? else {
            continue;
        };
        let Some(message) = as_model_message(&bytes) else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        for text in message_texts(&message) {
            for captures in workspace_line_pattern().captures_iter(&text) {
                if let Some(found) = captures.get(1) {
                    injected.push(found.as_str().to_string());
                }
            }
        }
        if !injected.is_empty() {
            break;
        }
    }
    if let Some(hash) = paths::cli_store_workspace_hash(path) {
        if let Some(verified) = uris
            .iter()
            .chain(&injected)
            .find(|candidate| paths::workspace_hash(candidate) == hash)
        {
            return Ok((Some(verified.clone()), Some("verified")));
        }
    }
    if let Some(uri) = uris.into_iter().next() {
        return Ok((Some(uri), Some("workspace-uri")));
    }
    Ok(match injected.into_iter().next() {
        Some(path) => (Some(path), Some("user-info")),
        None => (None, None),
    })
}

/// The texts of a model message's content.
fn message_texts(message: &Value) -> Vec<String> {
    match message.get("content") {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
pub(crate) mod fixture {
    //! A synthetic CLI store, written as `cursor-agent` writes one.

    use std::path::{Path, PathBuf};

    use super::super::conversation::fixture::Blob;

    /// Create `<chats>/<md5(cwd)>/<id>/store.db` holding `blobs`, with
    /// metadata naming `root` (or no checkpoint).
    pub(crate) fn write_store(
        chats: &Path,
        cwd: &str,
        id: &str,
        blobs: &[&Blob],
        root: Option<&Blob>,
        extra_meta: serde_json::Value,
    ) -> PathBuf {
        let dir = chats.join(super::paths::workspace_hash(cwd)).join(id);
        std::fs::create_dir_all(&dir).expect("create store directory");
        let path = dir.join("store.db");
        let connection = rusqlite::Connection::open(&path).expect("create store");
        // `cursor-agent` keeps its stores in WAL mode.
        connection
            .query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
            .expect("enable WAL");
        connection
            .execute_batch(
                "CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
                 CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
            )
            .expect("create tables");
        for blob in blobs {
            connection
                .execute(
                    "INSERT OR IGNORE INTO blobs (id, data) VALUES (?1, ?2)",
                    rusqlite::params![hex::encode(&blob.id), blob.bytes],
                )
                .expect("insert blob");
        }
        let mut meta = serde_json::json!({
            "agentId": id,
            "name": "Synthetic chat",
            "createdAt": 1_767_225_600_000_i64,
            "mode": "default",
        });
        if let Some(root) = root {
            meta["latestRootBlobId"] = serde_json::json!(hex::encode(&root.id));
        }
        if let (Some(meta), Some(extra)) = (meta.as_object_mut(), extra_meta.as_object()) {
            for (key, value) in extra {
                meta.insert(key.clone(), value.clone());
            }
        }
        connection
            .execute(
                "INSERT INTO meta (key, value) VALUES ('0', ?1)",
                [hex::encode(meta.to_string())],
            )
            .expect("insert meta");
        // Fold the WAL into the main file, as a closed store is.
        connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .expect("checkpoint");
        drop(connection);
        path
    }
}

#[cfg(test)]
mod tests {
    use super::super::conversation::fixture::{
        State, agent_turn, json_blob, summary_archive, user_message,
    };
    use super::fixture::write_store;
    use super::*;
    use serde_json::json;

    fn records(read: &CliStoreRead) -> Vec<Value> {
        read.records
            .iter()
            .map(|record| serde_json::from_str(&record.json).expect("record is JSON"))
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_compacted_conversation_renders_archives_then_current_messages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = "/work/project";
        let system = json_blob(&json!({"role": "system", "content": "You are an agent."}));
        let context = json_blob(&json!({"role": "user", "content": [
            {"type": "text", "text": format!("<user_info>\nWorkspace Path: {cwd}\n</user_info>")}]}));
        let first = json_blob(&json!({"role": "user", "content": [
            {"type": "text", "text": "<user_query>\nfirst prompt\n</user_query>"}]}));
        let call = json_blob(&json!({"role": "assistant", "id": "a1", "content": [
            {"type": "tool-call", "toolCallId": "call-1", "toolName": "Shell", "args": {"command": "ls"}}]}));
        let result = json_blob(&json!({"role": "tool", "id": "t1", "content": [
            {"type": "tool-result", "toolCallId": "call-1", "toolName": "Shell", "result": "a\nb"}]}));
        let summary = json_blob(&json!({"role": "user", "content": "summary of the above",
            "providerOptions": {"cursor": {"isSummary": true}}}));
        let second = json_blob(&json!({"role": "user", "content": [
            {"type": "text", "text": "<user_query>second prompt</user_query>"}]}));
        let reverted = json_blob(&json!({"role": "assistant", "id": "a9", "content": "reverted"}));
        let archive = summary_archive(&[&first, &call, &result]);
        let first_user = user_message("first prompt", 1_767_225_660_000);
        let first_turn = agent_turn(&first_user);
        let state = State {
            prompt: vec![&system, &context, &summary, &second],
            turns: vec![&first_turn],
            archives: vec![&archive],
            workspace_uris: vec![],
            branch: Some("main"),
            started_at_ms: Some(1_767_225_600_000),
            subagents: vec![],
        };
        let root = super::super::conversation::fixture::blob(state.encode());
        let path = write_store(
            &dir.path().join("chats"),
            cwd,
            "11111111-2222-4333-8444-555555555555",
            &[
                &system,
                &context,
                &first,
                &call,
                &result,
                &summary,
                &second,
                &archive,
                &first_user,
                &first_turn,
                &reverted,
                &root,
            ],
            Some(&root),
            json!({"lastUsedModel": "synthetic-model"}),
        );
        let read = read_cli_store(&path, CliReadMode::Complete).expect("store reads");
        let records = records(&read);
        let kinds: Vec<(&str, &str)> = records
            .iter()
            .map(|record| {
                (
                    record["type"].as_str().unwrap_or_default(),
                    record["origin"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("session", ""),
                ("message", "summary-archive"),
                ("message", "summary-archive"),
                ("message", "summary-archive"),
                ("message", "prompt"),
                ("message", "prompt"),
                ("message", "prompt"),
                ("message", "prompt"),
                ("message", "unreferenced"),
            ]
        );
        let session = &records[0];
        assert_eq!(
            session["session_id"],
            "11111111-2222-4333-8444-555555555555"
        );
        assert_eq!(session["cwd"], cwd);
        assert_eq!(session["cwd_source"], "verified");
        assert_eq!(session["gitBranch"], "main");
        assert_eq!(session["model"], "synthetic-model");
        assert_eq!(session["timestamp"], "2026-01-01T00:00:00.000Z");
        // The first prompt takes its turn's start time.
        assert_eq!(records[1]["timestamp"], "2026-01-01T00:01:00.000Z");
        assert_eq!(read.message_count, 8);

        // A poll renders only what the checkpoint references.
        let poll = read_cli_store(&path, CliReadMode::Poll).expect("store polls");
        assert_eq!(poll.records.len(), 8);
        assert_eq!(
            poll.records,
            read.records[..8].to_vec(),
            "polls render the same records"
        );

        // Reading a closed store (no `-wal`) never creates a file beside it.
        for side in ["store.db-wal", "store.db-shm"] {
            assert!(
                !path.with_file_name(side).exists(),
                "reading created {side} beside the store"
            );
        }
    }

    /// The m4 breach (FSA2m class M6): a store is read, completely and as a
    /// poll, and checked for the one-copy rule, without creating or writing a
    /// file beside it, whether it is closed or has the empty `-wal` and
    /// `-shm` a plain read-only open left behind.
    #[test]
    #[serial_test::parallel(env)]
    fn reading_a_store_creates_and_writes_no_file_beside_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let message = json_blob(&json!({"role": "user", "content": "hi"}));
        let root = super::super::conversation::fixture::blob(
            State {
                prompt: vec![&message],
                ..State::default()
            }
            .encode(),
        );
        let path = write_store(
            &dir.path().join("chats"),
            "/w",
            "conv",
            &[&message, &root],
            Some(&root),
            json!({}),
        );
        crate::test_support::assert_reads_leave_store_untouched(
            "cursor_cli_store",
            &path,
            |path| {
                for mode in [CliReadMode::Complete, CliReadMode::Poll] {
                    let read = read_cli_store(path, mode).expect("the store reads");
                    assert_eq!(read.message_count, 1, "{mode:?}");
                }
                let (kept, dropped) =
                    super::super::keep_one_copy_per_conversation(vec![path.to_path_buf()]);
                assert_eq!((kept.len(), dropped), (1, 0));
            },
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_blobs_and_subagents_are_rendered_not_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = json_blob(&json!({"role": "user", "content": "go"}));
        let lost = json_blob(&json!({"role": "assistant", "content": "never stored"}));
        let sub_message = json_blob(&json!({"role": "assistant", "content": "sub-agent work"}));
        let sub_state = State {
            prompt: vec![&sub_message],
            ..State::default()
        }
        .encode();
        let state = State {
            prompt: vec![&user, &lost],
            workspace_uris: vec!["file:///work/other"],
            subagents: vec![("sub-1", "call-task", sub_state)],
            ..State::default()
        };
        let root = super::super::conversation::fixture::blob(state.encode());
        let path = write_store(
            &dir.path().join("chats"),
            "/work/elsewhere",
            "abc",
            &[&user, &sub_message, &root],
            Some(&root),
            json!({}),
        );
        let records = records(&read_cli_store(&path, CliReadMode::Complete).expect("reads"));
        let kinds: Vec<&str> =
            records.iter().map(|r| r["type"].as_str().unwrap_or_default()).collect();
        assert_eq!(
            kinds,
            vec!["session", "message", "missing_blob", "subagent", "message"]
        );
        // Not the store's directory, so recorded rather than verified.
        assert_eq!(records[0]["cwd"], "/work/other");
        assert_eq!(records[0]["cwd_source"], "workspace-uri");
        assert_eq!(records[3]["parent_tool_call_id"], "call-task");
        assert_eq!(records[4]["subagent_id"], "call-task");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_store_without_a_checkpoint_is_an_empty_conversation_and_a_lost_one_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let chats = dir.path().join("chats");
        let empty = write_store(&chats, "/w", "empty", &[], None, json!({}));
        let read = read_cli_store(&empty, CliReadMode::Complete).expect("reads");
        assert_eq!(read.records.len(), 1, "only the session record");
        assert_eq!(read.message_count, 0);

        let root = super::super::conversation::fixture::blob(State::default().encode());
        let lost = write_store(&chats, "/w", "lost", &[], Some(&root), json!({}));
        let error = read_cli_store(&lost, CliReadMode::Complete).expect_err("root is missing");
        assert_eq!(error.class(), "missing-root");

        let not_a_store = dir.path().join("store.db");
        std::fs::write(&not_a_store, b"x").expect("write");
        assert_eq!(
            read_cli_store(&not_a_store, CliReadMode::Complete)
                .expect_err("not a store")
                .class(),
            "not-a-store"
        );
    }
}
