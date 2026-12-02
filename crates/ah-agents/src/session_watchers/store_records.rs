// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native records of a session that is not one JSONL file, read once,
//! whole and in a fixed order.
//!
//! Goose keeps its sessions in a SQLite `sessions.db`, and OpenCode in a
//! SQLite `opencode.db` or, before 1.2, in a tree of JSON files
//! (`storage/session/`, `storage/message/`, `storage/part/`). The watchers
//! read these stores as they change and project only what maps to a session
//! event. `ah session import` must keep every record of the session instead,
//! the ones that map to nothing included (`specs/Fleet-Session-Archive.md`
//! Goal 3 and §3 "Upload format"), so it reads the records themselves here
//! and projects each one with the watchers' shared projections
//! ([`GooseSessionWatcher::project_sqlite_block`],
//! [`OpenCodeSessionWatcher::project_part`]).
//!
//! Each record is a JSON object `{"type": <record type>, "row": {…}}`:
//!
//! - a SQLite row is `row` column by column (text as a string, integers and
//!   reals as numbers, a blob as `{"blob_hex": "…"}`), so a column this code
//!   does not know is still kept;
//! - an OpenCode storage file is `row` `{"file": <file name>, "data": <the
//!   file's text>}`, the same `data` key the SQLite `message` and `part`
//!   tables use for the same documents.
//!
//! An OpenCode part record also names its message's `role`, so a part
//! projects on its own. The records are in conversation order: the session
//! row first, then each message (by creation time, then id) followed by its
//! parts (by creation time, then id; in storage, by file name, which OpenCode
//! makes ascending). These records, as JSON Lines, are the _covered bytes_ of a
//! database-held session (`specs/Fleet-Session-Archive.md` §3 "Native-file
//! check").

use std::path::{Path, PathBuf};

use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use serde_json::{Map, Value, json};

use super::{OpenCodeSessionWatcher, SessionWatcherError, SessionWatcherResult};

/// `type` of a Goose `sessions` row record.
pub const GOOSE_SESSION_RECORD: &str = "goose_session";
/// `type` of a Goose `messages` row record.
pub const GOOSE_MESSAGE_RECORD: &str = "goose_message";
/// `type` of an OpenCode session record (a `session` row or session file).
pub const OPENCODE_SESSION_RECORD: &str = "opencode_session";
/// `type` of an OpenCode message record (a `message` row or message file).
pub const OPENCODE_MESSAGE_RECORD: &str = "opencode_message";
/// `type` of an OpenCode part record (a `part` row or part file).
pub const OPENCODE_PART_RECORD: &str = "opencode_part";

/// The records of one stored session.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreSessionRecords {
    /// The session's id in its store.
    pub session_id: String,
    /// The records, in the order of the module documentation.
    pub records: Vec<Value>,
}

fn sqlite_error(error: impl std::fmt::Display) -> SessionWatcherError {
    SessionWatcherError::Io(std::io::Error::other(error.to_string()))
}

/// One SQLite row as a JSON object, column by column.
fn row_object(row: &rusqlite::Row<'_>, names: &[String]) -> rusqlite::Result<Value> {
    use rusqlite::types::ValueRef;
    let mut object = Map::new();
    for (index, name) in names.iter().enumerate() {
        let value = match row.get_ref(index)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(number) => json!(number),
            ValueRef::Real(number) => json!(number),
            ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
            ValueRef::Blob(bytes) => {
                let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                json!({ "blob_hex": hex })
            }
        };
        object.insert(name.clone(), value);
    }
    Ok(Value::Object(object))
}

/// The rows `sql` selects with `params`, each as `{"type": record_type,
/// "row": …}`.
fn query_records(
    conn: &rusqlite::Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
    record_type: &str,
) -> SessionWatcherResult<Vec<Value>> {
    let mut stmt = conn.prepare(sql).map_err(sqlite_error)?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_string).collect();
    let rows = stmt.query_map(params, |row| row_object(row, &names)).map_err(sqlite_error)?;
    rows.map(|row| row.map(|row| json!({ "type": record_type, "row": row })).map_err(sqlite_error))
        .collect()
}

/// The records of one session of a Goose `sessions.db`: the session named
/// `session_id`, or the most recently updated one (the session the Goose
/// watcher reads when it is not pinned). `None` for a store without that
/// session (or without any).
pub fn goose_sqlite_records(
    db_path: &Path,
    session_id: Option<&str>,
) -> SessionWatcherResult<Option<StoreSessionRecords>> {
    // A one-shot read of a foreign file: full untrusted-database hardening,
    // and the agent's store is left as it was found, no `-wal` or `-shm`
    // created or written (`specs/Fleet-Session-Archive.md` §6 "Read-only on
    // native stores"; `ForeignOpenMode::NoSideFiles`).
    let conn = open_foreign_sqlite(db_path, ForeignOpenOptions::new().without_side_files())
        .map_err(sqlite_error)?;
    let session_id = match session_id {
        Some(id) => id.to_string(),
        None => match conn.query_row(
            "SELECT id FROM sessions ORDER BY updated_at DESC, created_at DESC, id DESC LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        ) {
            Ok(id) => id,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(error) => return Err(sqlite_error(error)),
        },
    };
    let mut records = query_records(
        &conn,
        "SELECT * FROM sessions WHERE id = ?1",
        &[&session_id],
        GOOSE_SESSION_RECORD,
    )?;
    if records.is_empty() {
        return Ok(None);
    }
    records.extend(query_records(
        &conn,
        "SELECT * FROM messages WHERE session_id = ?1 ORDER BY created_timestamp, id",
        &[&session_id],
        GOOSE_MESSAGE_RECORD,
    )?);
    Ok(Some(StoreSessionRecords {
        session_id,
        records,
    }))
}

/// The role a message document (`message.data`) gives its parts; `assistant`
/// when it names none, as the OpenCode watcher assumes.
fn opencode_role(message_data: &str) -> String {
    serde_json::from_str::<Value>(message_data)
        .ok()
        .and_then(|data| data.get("role").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| "assistant".to_string())
}

/// The records of one session of an OpenCode `opencode.db`: the session
/// named `session_id`, or the most recently updated one
/// ([`OpenCodeSessionWatcher::select_sqlite_session`]). `None` for a store
/// without that session (or without any).
pub fn opencode_sqlite_records(
    db_path: &Path,
    session_id: Option<&str>,
) -> SessionWatcherResult<Option<StoreSessionRecords>> {
    let session = match session_id {
        Some(id) => OpenCodeSessionWatcher::sqlite_session_by_id(db_path, id)?,
        None => OpenCodeSessionWatcher::select_sqlite_session(db_path)?,
    };
    let Some(session) = session else {
        return Ok(None);
    };
    let session_id = session.id;
    // As the Goose read above: hardened, and no side file created or written.
    let conn = open_foreign_sqlite(db_path, ForeignOpenOptions::new().without_side_files())
        .map_err(sqlite_error)?;
    let mut records = query_records(
        &conn,
        "SELECT * FROM session WHERE id = ?1",
        &[&session_id],
        OPENCODE_SESSION_RECORD,
    )?;
    let messages = query_records(
        &conn,
        "SELECT * FROM message WHERE session_id = ?1 ORDER BY time_created, id",
        &[&session_id],
        OPENCODE_MESSAGE_RECORD,
    )?;
    for message in messages {
        let message_id = message["row"]["id"].as_str().unwrap_or_default().to_string();
        let role = opencode_role(message["row"]["data"].as_str().unwrap_or_default());
        records.push(message);
        for mut part in query_records(
            &conn,
            "SELECT * FROM part WHERE session_id = ?1 AND message_id = ?2 \
             ORDER BY time_created, id",
            &[&session_id, &message_id],
            OPENCODE_PART_RECORD,
        )? {
            part["role"] = json!(role);
            records.push(part);
        }
    }
    Ok(Some(StoreSessionRecords {
        session_id,
        records,
    }))
}

/// The `.json` files of `dir`, sorted by name; empty when `dir` does not
/// exist.
fn json_files(dir: &Path) -> SessionWatcherResult<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(SessionWatcherError::Io(error)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(SessionWatcherError::Io)?.path();
        if path.extension().is_some_and(|extension| extension == "json") && path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// A storage file as a record: `{"type", "row": {"file", "data"}}`.
fn storage_record(record_type: &str, path: &Path) -> SessionWatcherResult<Value> {
    let bytes = std::fs::read(path).map_err(SessionWatcherError::Io)?;
    let file = path.file_name().map(|name| name.to_string_lossy().into_owned());
    Ok(json!({
        "type": record_type,
        "row": {"file": file, "data": String::from_utf8_lossy(&bytes)},
    }))
}

/// The creation time (`time.created`, Unix ms) of a message document; a
/// document without one sorts first.
fn storage_message_created(record: &Value) -> i64 {
    record["row"]["data"]
        .as_str()
        .and_then(|data| serde_json::from_str::<Value>(data).ok())
        .and_then(|data| data.pointer("/time/created").and_then(Value::as_i64))
        .unwrap_or(i64::MIN)
}

/// The records of the OpenCode 1.1.x session whose session file is
/// `session_file` (`<storage>/session/<project>/<session>.json`): the
/// session file, then each message file of `<storage>/message/<session>/`
/// (by `time.created`, then file name) followed by the part files of
/// `<storage>/part/<message>/` (by file name). A file that is not JSON is
/// still a record; the session id is the session file's `id`, else its file
/// stem.
pub fn opencode_storage_records(session_file: &Path) -> SessionWatcherResult<StoreSessionRecords> {
    let session = storage_record(OPENCODE_SESSION_RECORD, session_file)?;
    let session_id = session["row"]["data"]
        .as_str()
        .and_then(|data| serde_json::from_str::<Value>(data).ok())
        .and_then(|data| data.get("id").and_then(Value::as_str).map(str::to_string))
        .or_else(|| session_file.file_stem().map(|stem| stem.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let storage = session_file
        .parent() // <project>
        .and_then(Path::parent) // session
        .and_then(Path::parent) // storage
        .ok_or_else(|| {
            SessionWatcherError::Io(std::io::Error::other(format!(
                "{} is not under an OpenCode storage/session/<project>/ directory",
                session_file.display()
            )))
        })?;
    let mut messages = json_files(&storage.join("message").join(&session_id))?
        .iter()
        .map(|path| storage_record(OPENCODE_MESSAGE_RECORD, path))
        .collect::<SessionWatcherResult<Vec<_>>>()?;
    // Stable: equal creation times keep file-name order.
    messages.sort_by_key(storage_message_created);
    let mut records = vec![session];
    for message in messages {
        let data = message["row"]["data"].as_str().unwrap_or_default();
        let role = opencode_role(data);
        let message_id = serde_json::from_str::<Value>(data)
            .ok()
            .and_then(|data| data.get("id").and_then(Value::as_str).map(str::to_string))
            .or_else(|| {
                message["row"]["file"]
                    .as_str()
                    .and_then(|file| file.strip_suffix(".json"))
                    .map(str::to_string)
            })
            .unwrap_or_default();
        records.push(message);
        if message_id.is_empty() {
            continue;
        }
        for path in json_files(&storage.join("part").join(&message_id))? {
            let mut part = storage_record(OPENCODE_PART_RECORD, &path)?;
            part["role"] = json!(role);
            records.push(part);
        }
    }
    Ok(StoreSessionRecords {
        session_id,
        records,
    })
}
