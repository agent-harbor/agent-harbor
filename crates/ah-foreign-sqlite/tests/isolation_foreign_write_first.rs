// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2: a process that has opened a foreign database **read-write** cannot
//! become the holder of the history key.
//!
//! `isolation_foreign_first.rs` proves this for a read-only open. The
//! read-write open is a separate entry point, so it gets its own proof that it
//! trips the same process-global flag. The flag never resets, so this lives in
//! its own test binary with exactly one test. No mocks: the real tripwire and
//! the real hardened open against an invented fixture in a temporary
//! directory.

#[path = "support/test_log.rs"]
mod test_log;

use ah_foreign_sqlite::isolation::{
    ForeignDatabaseAlreadyOpened, declare_history_key_holder, has_opened_foreign_database,
};
use ah_foreign_sqlite::{ForeignWriteOptions, open_foreign_sqlite_read_write};
use test_log::TestLog;

#[test]
fn test_read_write_foreign_open_process_cannot_become_key_holder() {
    let mut log = TestLog::new("test_read_write_foreign_open_process_cannot_become_key_holder");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("sessions.db");
    rusqlite::Connection::open(&path)
        .and_then(|conn| conn.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY)"))
        .expect("create invented fixture");

    assert!(!has_opened_foreign_database());
    let conn = open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
        .expect("read-write open before the key");
    conn.execute("INSERT INTO sessions (id) VALUES ('20261020_1')", [])
        .expect("write through the hardened connection");
    drop(conn);
    assert!(
        has_opened_foreign_database(),
        "a read-write foreign open must trip the isolation flag"
    );

    let error = declare_history_key_holder()
        .expect_err("a process that wrote a foreign file must not take the key");
    log.record(format!("declare: {error}"));
    assert_eq!(error, ForeignDatabaseAlreadyOpened);
}
