// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A process that declared it must not parse foreign databases refuses an
//! operation it has no helper for, instead of running it in process
//! (`ah_foreign_helper`). Its own binary, because the flag is
//! process-global and never resets.

use ah_foreign_helper::{HelperError, require_isolation, run_or_inline};

#[test]
fn an_isolated_process_without_a_helper_refuses_instead_of_parsing_in_process() {
    require_isolation();
    let mut ran_inline = false;
    let result = run_or_inline("read-cookies", (), |()| {
        ran_inline = true;
        Ok::<u32, String>(1)
    });
    assert!(!ran_inline, "the operation must not run in this process");
    assert_eq!(
        result,
        Err(HelperError::NoHelper {
            operation: "read-cookies".to_string()
        }
        .to_string())
    );
}

#[test]
fn an_isolated_process_refuses_a_direct_foreign_open() {
    require_isolation();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("Cookies");
    rusqlite::Connection::open(&path)
        .and_then(|conn| conn.execute_batch("CREATE TABLE cookies (x)"))
        .expect("fixture database");
    let error =
        ah_foreign_sqlite::open_foreign_sqlite(&path, ah_foreign_sqlite::ForeignOpenOptions::new())
            .expect_err("an isolated process must not open a foreign database");
    assert!(
        matches!(
            error,
            ah_foreign_sqlite::ForeignSqliteError::IsolatedProcess { .. }
        ),
        "{error}"
    );
    assert!(
        !ah_foreign_sqlite::isolation::has_opened_foreign_database(),
        "a refused open must not count as a foreign parse"
    );
}
