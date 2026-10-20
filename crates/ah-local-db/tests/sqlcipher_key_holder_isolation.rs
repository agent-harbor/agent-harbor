// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: keying a history connection makes the process the history-key
//! holder, and a key-holding process opens no foreign SQLite database
//! (`specs/Encrypted-Chat-History-Database.md`, the security note on the
//! engine downgrade).
//!
//! The tripwire is process-global and never resets, so this binary has exactly
//! one test; `sqlcipher_foreign_first_isolation.rs` holds the other direction.
//! No mocks: real keyed SQLx options, a real hardened open, and an invented
//! fixture in a temporary directory. The key is generated and never printed.

#[path = "support/test_log.rs"]
mod test_log;

use ah_foreign_sqlite::isolation::is_history_key_holder;
use ah_foreign_sqlite::{ForeignOpenOptions, ForeignSqliteError, open_foreign_sqlite};
use ah_local_db::sqlcipher::keyed_sqlite_connect_options;
use ah_vault_crypto::SymmetricKey;
use sqlx::sqlite::SqliteConnectOptions;
use test_log::TestLog;

#[test]
fn test_keyed_options_make_process_refuse_foreign_opens() {
    let mut log = TestLog::new("test_keyed_options_make_process_refuse_foreign_opens");
    let dir = tempfile::tempdir().expect("temporary directory");
    let foreign = dir.path().join("Cookies");
    rusqlite::Connection::open(&foreign)
        .and_then(|conn| conn.execute_batch("CREATE TABLE cookies (host_key TEXT, name TEXT)"))
        .expect("create invented fixture");

    assert!(!is_history_key_holder());
    let _options = keyed_sqlite_connect_options(
        SqliteConnectOptions::new().filename(dir.path().join("history.sqlite")),
        &SymmetricKey::generate(),
    )
    .expect("a fresh process may hold the key");
    assert!(
        is_history_key_holder(),
        "keying must declare the key holder"
    );

    let error = open_foreign_sqlite(&foreign, ForeignOpenOptions::new())
        .expect_err("a key-holding process must refuse a foreign open");
    log.record(format!("foreign open after keying: {error}"));
    assert!(
        matches!(error, ForeignSqliteError::KeyHolderProcess { .. }),
        "{error}"
    );
}
