// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `json_extract` usable from a foreign schema under `trusted_schema = OFF` on
//! engines that wrongly refuse it.
//!
//! SQLite before 3.45 declares its built-in JSON functions with
//! `SQLITE_INNOCUOUS` in the internal function table, where that bit means the
//! opposite, `SQLITE_FUNC_UNSAFE` (the two share `0x00200000`; see the comment
//! at `SQLITE_FUNC_UNSAFE` in `sqlite3.c`, "opposite meanings!!!"). With
//! `trusted_schema = OFF` such an engine refuses every schema that uses one in
//! an index, trigger or view: `malformed database schema (<index>) - unsafe use
//! of json_extract()`. 3.45.0 declares them without the bit
//! (`JFUNCTION` in `sqlite3.c`). The engine every Agent Harbor binary that
//! opens a foreign database links is SQLCipher 4.5.3, SQLite 3.39.4, so ZCode's
//! session store, whose `dwf_event_artifact_idx` indexes
//! `json_extract(payload_json, '$.artifactId')`, could not be opened.
//!
//! On such an engine [`register`] defines an application `json_extract`,
//! which takes precedence over the built-in, declared deterministic and
//! innocuous, which the real function is. It forwards every call to the
//! engine's own built-in on a private in-memory connection that holds no
//! schema, so its results, errors included, are the built-in's. An index the
//! file's owner built with the built-in therefore stays consistent when rows
//! are written through the hardened connection.
//!
//! Only `json_extract` is defined: it is the one JSON function a foreign
//! schema Agent Harbor opens is known to use. Another one still makes the open
//! fail, as before.

use std::cell::RefCell;

use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};

/// The first SQLite version whose built-in JSON functions a schema may use
/// with `trusted_schema = OFF`.
const FIXED_IN: i32 = 3_045_000;

/// The most arguments `json_extract` is forwarded with (the JSON and up to
/// this many paths minus one). SQLite's default `SQLITE_MAX_FUNCTION_ARG` is
/// 127.
const MAX_ARGS: usize = 127;

thread_local! {
    /// The schema-less connection the built-in runs on, one per thread.
    static BUILTIN: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

/// Whether the linked engine needs the override.
pub(crate) fn needed() -> bool {
    rusqlite::version_number() < FIXED_IN
}

/// Define the forwarding `json_extract` on `connection` when the engine needs
/// it (see the module documentation); a no-op on a fixed engine.
pub(crate) fn register(connection: &Connection) -> rusqlite::Result<()> {
    if !needed() {
        return Ok(());
    }
    connection.create_scalar_function(
        "json_extract",
        -1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        forward,
    )
}

/// Run the built-in `json_extract` over the call's arguments.
fn forward(context: &Context<'_>) -> rusqlite::Result<Value> {
    let count = context.len();
    if count == 0 || count > MAX_ARGS {
        return Err(rusqlite::Error::UserFunctionError(
            format!("json_extract takes 1 to {MAX_ARGS} arguments, got {count}").into(),
        ));
    }
    let arguments: Vec<Value> =
        (0..count).map(|index| Value::from(context.get_raw(index))).collect();
    let placeholders = (1..=count).map(|index| format!("?{index}")).collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT json_extract({placeholders})");
    BUILTIN.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(Connection::open_in_memory()?);
        }
        let builtin = slot.as_ref().expect("the connection was just opened");
        let mut statement = builtin.prepare_cached(&sql)?;
        let value = statement.query_row(params_from_iter(arguments), |row| row.get::<_, Value>(0));
        // The cached statement borrows `slot`; release it before the guard.
        drop(statement);
        value
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store whose index uses `json_extract`, as ZCode's `dwf_event` table
    /// does, written with the engine's built-in.
    fn store(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("store.sqlite");
        let conn = Connection::open(&path).expect("create the store");
        conn.execute_batch(
            "CREATE TABLE event(id INTEGER PRIMARY KEY, payload TEXT);
             CREATE INDEX event_artifact ON event(json_extract(payload, '$.artifactId'));
             INSERT INTO event(payload) VALUES ('{\"artifactId\":\"a1\"}'), ('{\"n\":1}');",
        )
        .expect("fill the store");
        path
    }

    /// With `trusted_schema = OFF` the store opens, its index stays
    /// consistent through writes, and lookups through the index find the
    /// rows: the override computes what the built-in computed.
    #[test]
    fn a_json_index_survives_trusted_schema_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = store(dir.path());
        let conn = Connection::open(&path).expect("open");
        register(&conn).expect("register");
        conn.execute_batch("PRAGMA trusted_schema = OFF").expect("untrusted schema");
        conn.execute(
            "INSERT INTO event(payload) VALUES (?1)",
            ["{\"artifactId\":\"a2\"}"],
        )
        .expect("insert through the index");
        conn.execute("DELETE FROM event WHERE id = 1", [])
            .expect("delete through the index");
        let check: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .expect("integrity_check");
        assert_eq!(check, "ok");
        let found: i64 = conn
            .query_row(
                "SELECT id FROM event WHERE json_extract(payload, '$.artifactId') = 'a2'",
                [],
                |row| row.get(0),
            )
            .expect("look up through the index");
        assert_eq!(found, 3);
    }

    /// Without the override an affected engine refuses the store, which is
    /// why it exists; a fixed engine opens it either way.
    #[test]
    fn an_affected_engine_refuses_the_store_without_the_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = store(dir.path());
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch("PRAGMA trusted_schema = OFF").expect("untrusted schema");
        let read = conn.query_row("SELECT count(*) FROM event", [], |row| row.get::<_, i64>(0));
        if needed() {
            let error = read.expect_err("the engine refuses the JSON index").to_string();
            assert!(error.contains("unsafe use of json_extract"), "{error}");
        } else {
            assert_eq!(read.expect("a fixed engine reads it"), 2);
        }
    }

    /// The override returns the built-in's values and errors.
    #[test]
    fn the_override_is_the_builtin() {
        let conn = Connection::open_in_memory().expect("open");
        register(&conn).expect("register");
        let one = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, Value>(0));
        assert_eq!(
            one("SELECT json_extract('{\"a\":\"x\"}', '$.a')").unwrap(),
            Value::Text("x".into())
        );
        assert_eq!(
            one("SELECT json_extract('{\"a\":2}', '$.a')").unwrap(),
            Value::Integer(2)
        );
        assert_eq!(
            one("SELECT json_extract('{\"a\":2}', '$.b')").unwrap(),
            Value::Null
        );
        assert_eq!(
            one("SELECT json_extract('{\"a\":1,\"b\":[2]}', '$.a', '$.b')").unwrap(),
            Value::Text("[1,[2]]".into())
        );
        assert!(one("SELECT json_extract('not json', '$.a')").is_err());
    }
}
