// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production 0.6.18 HF9: [`Database::side_read_connection`], the read-only
//! connection the REST server's `PRAGMA data_version` probes poll on (the
//! account-limits view's freshness probe, the wait facts' and ended cards'
//! watcher), is keyed like the database's pools. Built from the database URL
//! alone, it opened an encrypted `daemon.sqlite` unkeyed and every read failed
//! with `SQLITE_NOTADB` (code 26, "file is not a database").
//!
//! CRITICAL SAFETY: every database is an invented fixture in a temporary
//! directory, and the key is a fixed test constant.

use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;

const KEY: [u8; 32] = [0x39; 32];
const SENTINEL: &str = "fixture-sentinel-hf9-side-read";

/// An encrypted file database in `dir` with one fixture row.
async fn encrypted(dir: &std::path::Path) -> (Database, std::path::PathBuf) {
    let path = dir.join("daemon.sqlite");
    let db = Database::open_sqlite_path_keyed(
        &path,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(KEY),
    )
    .await
    .expect("a keyed open");
    sqlx::query("CREATE TABLE fixture_notes (id INTEGER PRIMARY KEY, body TEXT)")
        .execute(db.pool())
        .await
        .expect("the fixture table");
    sqlx::query("INSERT INTO fixture_notes (id, body) VALUES (1, ?)")
        .bind(SENTINEL)
        .execute(db.pool())
        .await
        .expect("the fixture row");
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).expect("read the header"),
        "the fixture is encrypted"
    );
    (db, path)
}

fn is_not_a_database(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Database(db) => {
            db.code().as_deref() == Some("26") || db.message().contains("not a database")
        }
        other => other.to_string().contains("not a database"),
    }
}

/// The side connection over an encrypted database reads `data_version` and
/// the tables, and writes nothing (`query_only`). The revert check is the
/// connection HF9 replaced, built from the URL alone: on the same file its
/// first read fails with code 26.
///
/// @tag ah-local-db
/// @tag unit
#[tokio::test]
async fn the_side_read_connection_is_keyed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (db, path) = encrypted(dir.path()).await;

    let side = db.side_read_connection().expect("a file database has one");
    let version: i64 = sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(&side)
        .await
        .expect("data_version over the keyed side connection");
    assert!(version >= 1);
    let body: String = sqlx::query_scalar("SELECT body FROM fixture_notes WHERE id = 1")
        .fetch_one(&side)
        .await
        .expect("a table over the keyed side connection");
    assert_eq!(body, SENTINEL);
    assert!(
        sqlx::query("INSERT INTO fixture_notes (id, body) VALUES (2, 'x')")
            .execute(&side)
            .await
            .is_err(),
        "query_only"
    );
    side.close().await;

    // The revert check: the connection as it was built before HF9.
    sqlx::any::install_default_drivers();
    let unkeyed = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect_lazy(&format!("sqlite:{}?mode=ro", path.display()))
        .expect("a lazy pool");
    let error = sqlx::query_scalar::<_, String>("SELECT body FROM fixture_notes WHERE id = 1")
        .fetch_one(&unkeyed)
        .await
        .expect_err("the revert check: unkeyed, the read fails");
    assert!(
        is_not_a_database(&error),
        "the revert check: unkeyed, the file is not a database ({error})"
    );
    unkeyed.close().await;
    db.close().await;
}

/// An in-memory database has no file another connection could change, and
/// no side connection.
///
/// @tag ah-local-db
/// @tag unit
#[tokio::test]
async fn an_in_memory_database_has_no_side_connection() {
    let db = Database::open_in_memory().await.expect("in memory");
    assert!(db.side_read_connection().is_none());
    db.close().await;
}
