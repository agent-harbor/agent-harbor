// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Cursor IDE's conversations, in its global state database
//! (`<Cursor user dir>/globalStorage/state.vscdb`).
//!
//! The IDE is a VS Code fork. Besides VS Code's `ItemTable`, its
//! `state.vscdb` has a key-value table `cursorDiskKV(key TEXT UNIQUE ON
//! CONFLICT REPLACE, value BLOB)` (values are JSON text or binary) and, since
//! 2026, a `composerHeaders` index of it. A conversation ("composer") is:
//!
//! - `composerData:<composerId>`: a JSON object with `_v` (the schema
//!   version), `composerId`, `name`, `createdAt` and `lastUpdatedAt` (ms),
//!   `isDraft`, `modelConfig.modelName`, `unifiedMode`/`forceMode`,
//!   `workspaceIdentifier.id` (the `workspaceStorage/<id>` directory of its
//!   workspace) and the conversation in one of three forms:
//!   - `conversationState`: `"~"` followed by the base64 of an
//!     `agent.v1.ConversationStateStructure` ([`super::conversation`]) whose
//!     blobs are rows `agentKv:blob:<hex id>` of `cursorDiskKV` (binary, or
//!     hex text; a single zero byte stands for an empty blob). This is the
//!     agent's own state, the same structure the CLI keeps; `"~"` alone is
//!     an empty one.
//!   - `fullConversationHeadersOnly`: `[{bubbleId, type}]`, each message a row
//!     `bubbleId:<composerId>:<bubbleId>` holding one JSON "bubble": `type` 1
//!     (user) or 2 (assistant), `text`, `thinking.text`, `toolFormerData`
//!     (`name`, `toolCallId`, `rawArgs`/`params`, `result`, `status`),
//!     `createdAt`.
//!   - `conversation`: the same bubbles inline (`_v` before the headers
//!     moved them out, 2025).
//!
//! The IDE's own conversation search (`conversationSearchMain.js`, Cursor
//! 3.14) reads exactly these keys. When a composer has a non-empty
//! `conversationState`, that is what is read: the bubbles are the UI's copy
//! of the same turns. Otherwise its bubbles are, by headers, else inline.
//! A draft or a composer with no message is an empty session.

use crate::session_watchers::store_value_bounds::{
    CappedValueReader, MAX_RECORD_VALUE_BYTES, StoreValue, read_capped,
};
use crate::session_watchers::{JsonlFramingLimits, check_parse_cost};
use std::path::{Path, PathBuf};

use ah_foreign_sqlite::ForeignOpenOptions;
use base64::Engine as _;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Map, Value, json};

use super::conversation::{
    BlobSource, ConversationState, CursorRecord, CursorStoreError, Renderer, SessionFacts,
    render_messages, render_session, rfc3339_millis,
};
use super::paths;

/// The `cursorDiskKV` key prefix of a composer's data.
const COMPOSER_DATA_PREFIX: &str = "composerData:";

/// The `cursorDiskKV` key prefix of an agent-state blob.
const AGENT_BLOB_PREFIX: &str = "agentKv:blob:";

/// One conversation of the IDE store, as a store-wide reader lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorIdeComposer {
    /// The `composerId`.
    pub id: String,
    /// The workspace directory, when its `workspaceStorage` entry names one.
    pub cwd: Option<String>,
    /// How many messages it holds; 0 for a draft or an empty composer.
    pub message_count: u64,
    /// `lastUpdatedAt`, else `createdAt` (ms).
    pub updated_at_ms: Option<i64>,
}

/// What one read of an IDE composer holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeComposerRead {
    /// The `composerId`.
    pub session_id: String,
    /// The rendered records, in order.
    pub records: Vec<CursorRecord>,
}

/// Open the IDE store read-only, without creating a file beside it
/// ([`super::conversation::open_store`]). `quick_check` covers only the
/// table read: the database also holds every other VS Code setting and can
/// be large.
fn open(path: &Path, polling: bool) -> Result<Connection, CursorStoreError> {
    let options = if polling {
        ForeignOpenOptions::new().polling()
    } else {
        ForeignOpenOptions::new().checking_tables(&["cursorDiskKV"])
    };
    super::conversation::open_store(path, options)
}

fn query_error(path: &Path) -> impl Fn(rusqlite::Error) -> CursorStoreError + '_ {
    move |source| CursorStoreError::Query {
        path: path.display().to_string(),
        source,
    }
}

/// The value of `key`, if the table holds it.
fn get(
    connection: &Connection,
    path: &Path,
    key: &str,
) -> Result<Option<Vec<u8>>, CursorStoreError> {
    // The value is fetched through a capped reader, never selected: one
    // longer than a record is not read, and reads as missing (SEC-681).
    connection
        .query_row(
            "SELECT rowid, typeof(value) FROM cursorDiskKV WHERE key = ?1",
            [key],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .and_then(|row| match row {
            Some((rowid, value_type)) => {
                read_capped(connection, "cursorDiskKV", "value", rowid, &value_type)
            }
            None => Ok(None),
        })
        .map_err(query_error(path))
}

/// The agent-state blobs of `cursorDiskKV` as a [`BlobSource`].
struct AgentBlobs<'a> {
    connection: &'a Connection,
    path: &'a Path,
}

impl BlobSource for AgentBlobs<'_> {
    fn blob(&self, id: &[u8]) -> Result<Option<Vec<u8>>, CursorStoreError> {
        let Some(bytes) = get(
            self.connection,
            self.path,
            &format!("{AGENT_BLOB_PREFIX}{}", hex::encode(id)),
        )?
        else {
            return Ok(None);
        };
        // A single zero byte stands for an empty blob; a text value is hex
        // (the IDE's `ComposerBlobStore.getBlob`).
        if bytes == [0] {
            return Ok(Some(Vec::new()));
        }
        if let Ok(text) = std::str::from_utf8(&bytes) {
            if let Ok(decoded) = hex::decode(text.trim()) {
                return Ok(Some(decoded));
            }
        }
        Ok(Some(bytes))
    }
}

/// Every composer's `composerData` object, in key order.
fn composer_data(
    connection: &Connection,
    path: &Path,
) -> Result<Vec<(String, Value)>, CursorStoreError> {
    let mut statement = connection
        .prepare(
            "SELECT key, rowid, typeof(value) FROM cursorDiskKV WHERE key >= 'composerData:' \
             AND key < 'composerData;' ORDER BY key",
        )
        .map_err(query_error(path))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(query_error(path))?;
    // Each value is fetched through a capped reader, never selected, and
    // parsed only within the parse budget (SEC-681).
    let mut values =
        CappedValueReader::new(connection, "cursorDiskKV", "value", MAX_RECORD_VALUE_BYTES);
    let mut composers = Vec::new();
    for row in rows {
        let (key, rowid, value_type) = row.map_err(query_error(path))?;
        let value = match values.read(rowid, &value_type).map_err(query_error(path))? {
            StoreValue::Bytes(bytes) => Some(bytes),
            StoreValue::Missing | StoreValue::OverCap(_) => None,
        };
        let id = key.trim_start_matches(COMPOSER_DATA_PREFIX).to_string();
        let data = value
            .filter(|bytes| check_parse_cost(bytes, &JsonlFramingLimits::SESSION_WATCHERS).is_ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .unwrap_or(Value::Null);
        composers.push((id, data));
    }
    Ok(composers)
}

/// The conversation state a composer carries in `conversationState`, when
/// it is a non-empty `"~<base64>"`.
fn composer_state(data: &Value) -> Option<Result<ConversationState, super::wire::WireError>> {
    let encoded = data.get("conversationState")?.as_str()?.strip_prefix('~')?;
    if encoded.is_empty() {
        return None;
    }
    let engines = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ];
    let bytes = engines.iter().find_map(|engine| engine.decode(encoded).ok())?;
    if bytes.is_empty() {
        return None;
    }
    Some(ConversationState::decode(&bytes))
}

/// The bubble ids a composer's headers list, in order.
fn header_bubbles(data: &Value) -> Vec<String> {
    data.get("fullConversationHeadersOnly")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|header| header.get("bubbleId").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// The inline bubbles of an older composer.
fn inline_bubbles(data: &Value) -> Vec<Value> {
    data.get("conversation").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// How many messages a composer holds, without reading its blobs: its
/// state's messages, else its headers, else its inline bubbles.
fn message_count(data: &Value) -> u64 {
    if let Some(Ok(state)) = composer_state(data) {
        if !state.is_empty() {
            return (state.root_prompt_messages.len() + state.summary_archives.len()).max(1) as u64;
        }
    }
    let headers = header_bubbles(data).len();
    let count = if headers > 0 {
        headers
    } else {
        inline_bubbles(data).len()
    };
    count as u64
}

/// The most of a workspace's `workspace.json` read: VS Code writes one
/// `folder` (or `workspace`) URI in it.
const WORKSPACE_MANIFEST_LIMIT: u64 = 64 * 1024;

/// The workspace directory a composer's `workspaceIdentifier.id` names: the
/// `folder` URI of `<User>/workspaceStorage/<id>/workspace.json`.
fn composer_cwd(store: &Path, data: &Value) -> Option<String> {
    let id = data.pointer("/workspaceIdentifier/id")?.as_str()?;
    if id.is_empty() || id.contains(['/', '\\']) || id == ".." {
        return None;
    }
    let user_dir: PathBuf = store.parent()?.parent()?.to_path_buf();
    let manifest = user_dir.join("workspaceStorage").join(id).join("workspace.json");
    // A few hundred bytes in practice: read through the session-file open
    // (no symlink, no FIFO) and never past `WORKSPACE_MANIFEST_LIMIT`
    // (SEC-681).
    let bytes = crate::session_watchers::read_bounded_blocking(&manifest, WORKSPACE_MANIFEST_LIMIT)
        .ok()??;
    let manifest: Value = crate::session_watchers::parse_json_checked(&bytes)?;
    let folder = manifest.get("folder")?.as_str()?;
    paths::file_uri_path(folder).map(|path| path.to_string_lossy().into_owned())
}

fn millis(data: &Value, key: &str) -> Option<i64> {
    data.get(key).and_then(Value::as_i64).filter(|ms| *ms > 0)
}

/// List the IDE store's composers.
///
/// # Errors
///
/// [`CursorStoreError`] when the store cannot be opened or read.
pub fn list_ide_composers(path: &Path) -> Result<Vec<CursorIdeComposer>, CursorStoreError> {
    if paths::CursorSourceKind::of_path(path) != Some(paths::CursorSourceKind::IdeStore) {
        return Err(CursorStoreError::NotAStore(path.display().to_string()));
    }
    let connection = open(path, false)?;
    Ok(composer_data(&connection, path)?
        .into_iter()
        .map(|(id, data)| CursorIdeComposer {
            message_count: message_count(&data),
            cwd: composer_cwd(path, &data),
            updated_at_ms: millis(&data, "lastUpdatedAt").or_else(|| millis(&data, "createdAt")),
            id,
        })
        .collect())
}

/// Read one composer of the IDE store; `None` reads the most recently
/// updated composer that holds messages.
///
/// # Errors
///
/// [`CursorStoreError`] when the store cannot be read, holds no such
/// composer (or none with messages), or the composer's state is undecodable.
pub fn read_ide_composer(
    path: &Path,
    composer_id: Option<&str>,
    polling: bool,
) -> Result<IdeComposerRead, CursorStoreError> {
    if paths::CursorSourceKind::of_path(path) != Some(paths::CursorSourceKind::IdeStore) {
        return Err(CursorStoreError::NotAStore(path.display().to_string()));
    }
    let connection = open(path, polling)?;
    let composers = composer_data(&connection, path)?;
    let chosen = match composer_id {
        Some(id) => composers.into_iter().find(|(candidate, _)| candidate == id),
        None => composers.into_iter().filter(|(_, data)| message_count(data) > 0).max_by_key(
            |(_, data)| millis(data, "lastUpdatedAt").or_else(|| millis(data, "createdAt")),
        ),
    };
    let Some((id, data)) = chosen else {
        return Err(CursorStoreError::NoSuchConversation {
            path: path.display().to_string(),
            id: composer_id.unwrap_or("<any>").to_string(),
        });
    };
    let text = |key: &str| data.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    let cwd = composer_cwd(path, &data);
    let facts = SessionFacts {
        store: "ide",
        session_id: text("composerId").unwrap_or(&id).to_string(),
        title: text("name").map(str::to_string),
        created_at_ms: millis(&data, "createdAt"),
        model: data
            .pointer("/modelConfig/modelName")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
            .map(str::to_string),
        mode: text("unifiedMode").or_else(|| text("forceMode")).map(str::to_string),
        cwd_source: cwd.as_ref().map(|_| "workspace-storage"),
        cwd,
    };
    let mut renderer = Renderer::default();
    match composer_state(&data) {
        Some(Ok(state)) if !state.is_empty() => {
            render_session(&mut renderer, &facts, &state);
            let blobs = AgentBlobs {
                connection: &connection,
                path,
            };
            render_messages(&mut renderer, &blobs, &state, None, 0)?;
        }
        Some(Err(source)) => {
            return Err(CursorStoreError::Undecodable {
                path: path.display().to_string(),
                source: Box::new(source),
            });
        }
        _ => {
            render_session(&mut renderer, &facts, &ConversationState::default());
            render_bubbles(&mut renderer, &connection, path, &id, &data)?;
        }
    }
    Ok(IdeComposerRead {
        session_id: facts.session_id,
        records: renderer.finish(),
    })
}

/// Render a composer's bubbles: by its headers, else inline.
fn render_bubbles(
    renderer: &mut Renderer,
    connection: &Connection,
    path: &Path,
    composer_id: &str,
    data: &Value,
) -> Result<(), CursorStoreError> {
    let headers = header_bubbles(data);
    if headers.is_empty() {
        for (index, bubble) in inline_bubbles(data).into_iter().enumerate() {
            let id = bubble
                .get("bubbleId")
                .and_then(Value::as_str)
                .map_or_else(|| format!("inline-{index}"), str::to_string);
            renderer.push(format!("bubble:{id}"), &bubble_record(&id, bubble));
        }
        return Ok(());
    }
    for bubble_id in headers {
        let key = format!("bubbleId:{composer_id}:{bubble_id}");
        // A bubble too costly to parse (SEC-681) reads as missing.
        let bubble = get(connection, path, &key)?
            .and_then(|bytes| crate::session_watchers::parse_json_checked::<Value>(&bytes))
            .filter(Value::is_object);
        match bubble {
            Some(bubble) => renderer.push(
                format!("bubble:{bubble_id}"),
                &bubble_record(&bubble_id, bubble),
            ),
            None => renderer.push(
                format!("missing_bubble:{bubble_id}"),
                &json!({"type": "missing_bubble", "bubble_id": bubble_id}),
            ),
        }
    }
    Ok(())
}

/// A `bubble` record: the bubble verbatim, with its time when it has one.
fn bubble_record(bubble_id: &str, bubble: Value) -> Value {
    let mut record = Map::new();
    record.insert("type".into(), json!("bubble"));
    record.insert("bubble_id".into(), json!(bubble_id));
    let timestamp = match bubble.get("createdAt") {
        Some(Value::Number(ms)) => ms.as_i64().and_then(rfc3339_millis),
        Some(Value::String(text)) => chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        _ => None,
    };
    if let Some(timestamp) = timestamp {
        record.insert("timestamp".into(), json!(timestamp));
    }
    record.insert("bubble".into(), bubble);
    Value::Object(record)
}

#[cfg(test)]
pub(crate) mod fixture {
    //! A synthetic IDE state database.

    use std::path::{Path, PathBuf};

    /// Create `<user>/globalStorage/state.vscdb` with `rows` in
    /// `cursorDiskKV`, and an `ItemTable` as VS Code has.
    pub(crate) fn write_state(user_dir: &Path, rows: &[(String, Vec<u8>)]) -> PathBuf {
        let dir = user_dir.join("globalStorage");
        std::fs::create_dir_all(&dir).expect("create globalStorage");
        let path = dir.join("state.vscdb");
        let connection = rusqlite::Connection::open(&path).expect("create state database");
        connection
            .execute_batch(
                "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
                 CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);",
            )
            .expect("create tables");
        for (key, value) in rows {
            connection
                .execute(
                    "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                    rusqlite::params![key, value],
                )
                .expect("insert row");
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::super::conversation::fixture::{State, blob, json_blob};
    use super::fixture::write_state;
    use super::*;

    fn kinds(read: &IdeComposerRead) -> Vec<String> {
        read.records
            .iter()
            .map(|record| {
                let value: Value = serde_json::from_str(&record.json).expect("JSON");
                value["type"].as_str().unwrap_or_default().to_string()
            })
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn composers_are_read_from_bubbles_state_or_inline_and_drafts_are_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join("Cursor").join("User");
        let workspace = user.join("workspaceStorage").join("ws1");
        std::fs::create_dir_all(&workspace).expect("workspace dir");
        std::fs::write(
            workspace.join("workspace.json"),
            r#"{"folder":"file:///work/ide"}"#,
        )
        .expect("workspace.json");
        let message = json_blob(&json!({"role": "user", "content": "from the agent state"}));
        let state = blob(
            State {
                prompt: vec![&message],
                ..State::default()
            }
            .encode(),
        );
        let encoded = format!(
            "~{}",
            base64::engine::general_purpose::STANDARD.encode(&state.bytes)
        );
        let rows = vec![
            (
                "composerData:bubbles".to_string(),
                json!({"_v": 10, "composerId": "bubbles", "name": "Chat", "createdAt": 1_767_225_600_000_i64,
                    "workspaceIdentifier": {"id": "ws1"}, "conversationState": "~",
                    "fullConversationHeadersOnly": [{"bubbleId": "b1", "type": 1}, {"bubbleId": "b2", "type": 2}, {"bubbleId": "gone", "type": 2}]})
                .to_string()
                .into_bytes(),
            ),
            (
                "bubbleId:bubbles:b1".to_string(),
                json!({"type": 1, "bubbleId": "b1", "text": "hello"}).to_string().into_bytes(),
            ),
            (
                "bubbleId:bubbles:b2".to_string(),
                json!({"type": 2, "bubbleId": "b2", "text": "hi"}).to_string().into_bytes(),
            ),
            (
                "composerData:agent".to_string(),
                json!({"_v": 17, "composerId": "agent", "lastUpdatedAt": 1_767_225_700_000_i64,
                    "conversationState": encoded, "fullConversationHeadersOnly": []})
                .to_string()
                .into_bytes(),
            ),
            (format!("agentKv:blob:{}", hex::encode(&message.id)), message.bytes.clone()),
            (
                "composerData:inline".to_string(),
                json!({"_v": 1, "composerId": "inline", "conversation": [{"type": 1, "text": "old"}]})
                    .to_string()
                    .into_bytes(),
            ),
            (
                "composerData:draft".to_string(),
                json!({"_v": 17, "composerId": "draft", "isDraft": true, "conversationState": "~",
                    "fullConversationHeadersOnly": []})
                .to_string()
                .into_bytes(),
            ),
        ];
        let path = write_state(&user, &rows);
        let composers = list_ide_composers(&path).expect("lists");
        let counts: Vec<(&str, u64)> =
            composers.iter().map(|c| (c.id.as_str(), c.message_count)).collect();
        assert_eq!(
            counts,
            vec![("agent", 1), ("bubbles", 3), ("draft", 0), ("inline", 1)]
        );
        assert_eq!(
            composers.iter().find(|c| c.id == "bubbles").and_then(|c| c.cwd.as_deref()),
            Some("/work/ide")
        );

        let bubbles = read_ide_composer(&path, Some("bubbles"), false).expect("reads");
        assert_eq!(
            kinds(&bubbles),
            vec!["session", "bubble", "bubble", "missing_bubble"]
        );
        let agent = read_ide_composer(&path, Some("agent"), false).expect("reads");
        assert_eq!(kinds(&agent), vec!["session", "message"]);
        let inline = read_ide_composer(&path, Some("inline"), false).expect("reads");
        assert_eq!(kinds(&inline), vec!["session", "bubble"]);
        // Unpinned: the most recently updated composer with messages.
        assert_eq!(
            read_ide_composer(&path, None, false).expect("reads").session_id,
            "agent"
        );
        assert_eq!(
            read_ide_composer(&path, Some("absent"), false)
                .expect_err("no such composer")
                .class(),
            "no-such-conversation"
        );
    }

    /// The IDE's `state.vscdb` belongs to the running IDE: listing and reading
    /// its conversations creates and writes no file beside it (FSA2m class
    /// M6).
    #[test]
    #[serial_test::parallel(env)]
    fn reading_the_store_creates_and_writes_no_file_beside_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join("Cursor").join("User");
        let rows = vec![
            (
                "composerData:chat".to_string(),
                json!({"_v": 10, "composerId": "chat", "createdAt": 1_767_225_600_000_i64,
                    "fullConversationHeadersOnly": [{"bubbleId": "b1", "type": 1}]})
                .to_string()
                .into_bytes(),
            ),
            (
                "bubbleId:chat:b1".to_string(),
                json!({"type": 1, "bubbleId": "b1", "text": "hello"}).to_string().into_bytes(),
            ),
        ];
        let path = write_state(&user, &rows);
        crate::test_support::assert_reads_leave_store_untouched(
            "cursor_ide_store",
            &path,
            |path| {
                assert_eq!(list_ide_composers(path).expect("lists").len(), 1);
                for polling in [false, true] {
                    let read = read_ide_composer(path, Some("chat"), polling).expect("reads");
                    assert_eq!(kinds(&read), vec!["session", "bubble"]);
                }
            },
        );
    }
}

#[cfg(all(test, unix))]
mod workspace_manifest_tests {
    use super::*;
    use serde_json::json;

    /// A workspace's `workspace.json` is read as a session file is
    /// (SEC-681): not through a symlink, and not when it is larger than a
    /// manifest may be; a regular one still gives its folder.
    #[test]
    #[serial_test::parallel(env)]
    fn the_workspace_manifest_is_read_bounded_and_not_through_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join("Cursor").join("User");
        let store = user.join("globalStorage").join("state.vscdb");
        let data = |id: &str| json!({"workspaceIdentifier": {"id": id}});
        let manifest = |id: &str| {
            let workspace = user.join("workspaceStorage").join(id);
            std::fs::create_dir_all(&workspace).expect("workspace dir");
            workspace.join("workspace.json")
        };
        std::fs::write(manifest("plain"), r#"{"folder":"file:///work/plain"}"#).expect("write");
        assert_eq!(
            composer_cwd(&store, &data("plain")).as_deref(),
            Some("/work/plain")
        );

        let elsewhere = dir.path().join("elsewhere.json");
        std::fs::write(&elsewhere, r#"{"folder":"file:///work/linked"}"#).expect("write");
        std::os::unix::fs::symlink(&elsewhere, manifest("linked")).expect("symlink");
        assert_eq!(
            composer_cwd(&store, &data("linked")),
            None,
            "the manifest was read through a symlink"
        );

        let padded = format!(
            "{{\"folder\":\"file:///work/padded\"{}}}",
            " ".repeat(128 * 1024)
        );
        std::fs::write(manifest("padded"), padded).expect("write");
        assert_eq!(
            composer_cwd(&store, &data("padded")),
            None,
            "a manifest larger than the limit was read"
        );
    }
}
