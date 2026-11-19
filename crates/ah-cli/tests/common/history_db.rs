// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a test inspects of a device's chat history store, now that the
//! sessions live in the page-encrypted `history.sqlite` beside
//! `daemon.sqlite` and the sync state stays in `daemon.sqlite` (SDS3
//! cutover; `specs/Encrypted-Chat-History-Database.md` § "Page-level
//! encryption of the history database (SDS2, SDS3)", "The cutover").
//!
//! [`open_history_view`] opens `history.sqlite` under the key the store
//! derives from the device's master key file, with `daemon.sqlite` attached
//! as `daemon`, so one statement sees both: an unqualified table name finds
//! `history.sqlite`'s first (`chat_sessions`, `chat_session_tokens`) and
//! `daemon.sqlite`'s otherwise (the sync state). [`history_sql`] rewrites the
//! SDS8 store's sealed-column names to `history.sqlite`'s frames, so a test's
//! statement keeps its meaning. A device whose store was never opened by the
//! CLI has no `history.sqlite` yet: then `daemon.sqlite` is opened alone and
//! statements are left as they are.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// `history.sqlite` beside `daemon`.
pub fn history_path(daemon: &Path) -> PathBuf {
    daemon.with_file_name("history.sqlite")
}

/// Whether the device's store has moved to `history.sqlite`.
pub fn has_history(daemon: &Path) -> bool {
    history_path(daemon).exists()
}

/// The SQLCipher key of `history.sqlite`, from the hex master key in
/// `key_file` (`AH_CHAT_HISTORY_KEY_FILE`).
pub fn history_key_hex(key_file: &Path) -> String {
    // The file holds the key raw (32 bytes) or in hex, as the loader reads it.
    let raw = std::fs::read(key_file).expect("read the master key file");
    let bytes: [u8; 32] = match <[u8; 32]>::try_from(raw.as_slice()) {
        Ok(bytes) => bytes,
        Err(_) => hex::decode(String::from_utf8_lossy(&raw).trim())
            .expect("a hex master key")
            .try_into()
            .expect("a 32-byte master key"),
    };
    let key =
        ah_local_db::history::history_database_key(&ah_local_db::SymmetricKey::from_bytes(bytes));
    hex::encode(key.as_bytes())
}

/// Key `db` with the raw SQLCipher key `hex` (`PRAGMA key` answers a row,
/// which `execute` refuses, so it is run as a query), and read the schema so
/// a wrong key fails here.
fn key_connection(db: &rusqlite::Connection, hex: &str) {
    let mut statement = db
        .prepare(&format!("PRAGMA key = \"x'{hex}'\""))
        .expect("prepare the key pragma");
    let mut rows = statement.query([]).expect("key history.sqlite");
    while rows.next().expect("key history.sqlite").is_some() {}
    db.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
        row.get::<_, i64>(0)
    })
    .expect("history.sqlite opens under the derived key");
}

/// The SQLCipher key of `history.sqlite` for the master key `master`.
pub fn history_key_hex_of(master: [u8; 32]) -> String {
    let key =
        ah_local_db::history::history_database_key(&ah_local_db::SymmetricKey::from_bytes(master));
    hex::encode(key.as_bytes())
}

/// `history.sqlite` beside `daemon`, read-only, keyed for the master key
/// `master`; `None` when the store never moved there.
pub fn open_history_with_master(daemon: &Path, master: [u8; 32]) -> Option<rusqlite::Connection> {
    if !has_history(daemon) {
        return None;
    }
    let db = rusqlite::Connection::open_with_flags(
        history_path(daemon),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open history.sqlite");
    key_connection(&db, &history_key_hex_of(master));
    Some(db)
}

/// A connection that sees the device's whole store (see the module
/// documentation).
pub fn open_history_view(daemon: &Path, key_file: &Path, read_only: bool) -> rusqlite::Connection {
    let flags = if read_only {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    if !has_history(daemon) {
        return rusqlite::Connection::open_with_flags(daemon, flags).expect("open daemon.sqlite");
    }
    let db = rusqlite::Connection::open_with_flags(history_path(daemon), flags)
        .expect("open history.sqlite");
    key_connection(&db, &history_key_hex(key_file));
    db.execute(
        "ATTACH DATABASE ?1 AS daemon KEY ''",
        [daemon.to_str().expect("UTF-8 path")],
    )
    .expect("attach daemon.sqlite");
    db
}

/// `sql` with the SDS8 store's sealed columns named as `history.sqlite`'s
/// frames, when the device's store is `history.sqlite`.
pub fn history_sql(daemon: &Path, sql: &str) -> String {
    if !has_history(daemon) {
        return sql.to_string();
    }
    sql.replace("encrypted_payload_blob", "payload_frame")
        .replace("encrypted_summary_blob", "summary_frame")
        .replace("encrypted_source_blob", "source_frame")
}

/// Run `sql` against the device's store, writable: on `history.sqlite`
/// (rewritten by [`history_sql`]) when it names the sessions'
/// `chat_sessions`, else on `daemon.sqlite`, which keeps the sync state (a
/// trigger must live in its table's own file).
pub fn exec_on_store(daemon: &Path, key_file: &Path, sql: &str) {
    if has_history(daemon) && sql.contains("chat_sessions") {
        open_history_view(daemon, key_file, false)
            .execute_batch(&history_sql(daemon, sql))
            .expect("alter the chat history store");
    } else {
        rusqlite::Connection::open(daemon)
            .expect("open daemon.sqlite for writing")
            .execute_batch(sql)
            .expect("alter the chat history store");
    }
}
