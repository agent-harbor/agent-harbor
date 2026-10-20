// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: a process that has opened a foreign SQLite database refuses to key a
//! history connection (`specs/Encrypted-Chat-History-Database.md`, the
//! security note on the engine downgrade): the earlier parse of a hostile
//! file may already have corrupted the process.
//!
//! The tripwire is process-global and never resets, so this binary has exactly
//! one test; `sqlcipher_key_holder_isolation.rs` holds the other direction.
//! No mocks: a real hardened open, real keyed SQLx options and a real SQLx
//! connection, against invented files in a temporary directory. The key is
//! generated and never printed.

#[path = "support/test_log.rs"]
mod test_log;

use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use ah_local_db::sqlcipher::{key_connection, keyed_sqlite_connect_options};
use ah_vault_crypto::SymmetricKey;
use sqlx::ConnectOptions as _;
use sqlx::sqlite::SqliteConnectOptions;
use test_log::TestLog;

#[tokio::test]
async fn test_process_that_opened_foreign_database_refuses_to_key() {
    let mut log = TestLog::new("test_process_that_opened_foreign_database_refuses_to_key");
    let dir = tempfile::tempdir().expect("temporary directory");
    let foreign = dir.path().join("Cookies");
    rusqlite::Connection::open(&foreign)
        .and_then(|conn| conn.execute_batch("CREATE TABLE cookies (host_key TEXT, name TEXT)"))
        .expect("create invented fixture");
    drop(open_foreign_sqlite(&foreign, ForeignOpenOptions::new()).expect("foreign open"));

    let key = SymmetricKey::generate();
    let history = dir.path().join("history.sqlite");
    // Not `expect_err`: on failure it would print the keyed options, and with
    // them the key pragma.
    let options_error = match keyed_sqlite_connect_options(
        SqliteConnectOptions::new().filename(&history).create_if_missing(true),
        &key,
    ) {
        Ok(_) => panic!("keyed options must be refused after a foreign open"),
        Err(error) => error,
    };
    log.record(format!("keyed options: {options_error}"));

    let mut connection = SqliteConnectOptions::new()
        .filename(&history)
        .create_if_missing(true)
        .disable_statement_logging()
        .connect()
        .await
        .expect("open an unkeyed connection to key");
    let key_error = key_connection(&mut connection, &key)
        .await
        .expect_err("key_connection must refuse after a foreign open");
    log.record(format!("key_connection: {key_error}"));
    assert!(
        key_error.to_string().contains("already opened a foreign SQLite database"),
        "{key_error}"
    );
}
