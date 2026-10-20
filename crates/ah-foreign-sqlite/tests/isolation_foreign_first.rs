// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: a process that has opened a foreign database cannot become the holder
//! of the history key.
//!
//! The tripwire is process-global and never resets, so this direction lives in
//! its own test binary (`isolation_key_holder_first.rs` holds the other one),
//! and the binary has exactly one test. No mocks: the real tripwire and the
//! real hardened open against an invented fixture in a temporary directory.

#[path = "support/test_log.rs"]
mod test_log;

use ah_foreign_sqlite::isolation::{
    ForeignDatabaseAlreadyOpened, declare_history_key_holder, has_opened_foreign_database,
    is_history_key_holder,
};
use ah_foreign_sqlite::{ForeignOpenOptions, ForeignSqliteError, open_foreign_sqlite};
use test_log::TestLog;

#[test]
fn test_foreign_open_process_cannot_become_key_holder() {
    let mut log = TestLog::new("test_foreign_open_process_cannot_become_key_holder");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("cookies.sqlite");
    rusqlite::Connection::open(&path)
        .and_then(|conn| conn.execute_batch("CREATE TABLE moz_cookies (host TEXT, name TEXT)"))
        .expect("create invented fixture");

    assert!(!has_opened_foreign_database());
    let conn = open_foreign_sqlite(&path, ForeignOpenOptions::new()).expect("open before the key");
    drop(conn);
    assert!(has_opened_foreign_database());

    let error = declare_history_key_holder()
        .expect_err("a process that parsed a foreign file must not take the key");
    log.record(format!("declare: {error}"));
    assert_eq!(error, ForeignDatabaseAlreadyOpened);

    // The failed declaration still fails closed: later foreign opens refuse.
    assert!(is_history_key_holder());
    let later = open_foreign_sqlite(&path, ForeignOpenOptions::new())
        .expect_err("after a declaration attempt, foreign opens refuse");
    assert!(
        matches!(later, ForeignSqliteError::KeyHolderProcess { .. }),
        "{later}"
    );
}
