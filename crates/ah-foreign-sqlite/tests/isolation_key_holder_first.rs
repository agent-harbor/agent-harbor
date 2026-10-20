// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: a process that holds the history key opens no foreign database.
//!
//! The tripwire is process-global and never resets, so this direction lives in
//! its own test binary (`isolation_foreign_first.rs` holds the other one), and
//! the binary has exactly one test. No mocks: the real tripwire and the real
//! hardened open against an invented fixture in a temporary directory.

#[path = "support/test_log.rs"]
mod test_log;

use ah_foreign_sqlite::isolation::{
    declare_history_key_holder, has_opened_foreign_database, is_history_key_holder,
};
use ah_foreign_sqlite::{ForeignOpenOptions, ForeignSqliteError, open_foreign_sqlite};
use test_log::TestLog;

#[test]
fn test_key_holder_process_refuses_foreign_open() {
    let mut log = TestLog::new("test_key_holder_process_refuses_foreign_open");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cookies.sqlite");
    rusqlite::Connection::open(&path)
        .and_then(|conn| conn.execute_batch("CREATE TABLE moz_cookies (host TEXT, name TEXT)"))
        .expect("create invented fixture");

    assert!(!is_history_key_holder() && !has_opened_foreign_database());
    declare_history_key_holder().expect("a fresh process may hold the key");
    declare_history_key_holder().expect("declaring twice is idempotent");

    for options in [
        ForeignOpenOptions::new(),
        ForeignOpenOptions::new().immutable(),
    ] {
        let error = open_foreign_sqlite(&path, options)
            .expect_err("a key-holding process must refuse every foreign open");
        log.record(format!("{options:?}: {error}"));
        assert!(
            matches!(error, ForeignSqliteError::KeyHolderProcess { .. }),
            "{error}"
        );
    }
    let snapshot = ah_foreign_sqlite::PrivateSnapshot::validated_copy(&path, "moz_cookies")
        .expect_err("a private snapshot is a foreign open too");
    assert!(
        matches!(snapshot, ForeignSqliteError::KeyHolderProcess { .. }),
        "{snapshot}"
    );
}
