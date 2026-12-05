// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: `daemon.sqlite` opened under the daemon key through the production
//! open path (`Database::open_sqlite_path_keyed`): an existing plaintext file
//! is refused and left unchanged (no open converts one, SDS-AREQ14), a new
//! file is created encrypted, every pool is keyed, and the daemon key does not
//! make the process the history-key holder.
//!
//! CRITICAL SAFETY: every database is an invented fixture in a temporary
//! directory, and every key is a fixed test constant or generated here. The
//! loader test uses `keyring_core`'s mock store, the crate's own double of the
//! OS credential store (the real store cannot be driven headlessly and must
//! never be touched by a test), with a key file in the temporary directory.
//! Everything else is real: SQLCipher, the migration runner, the hardened
//! foreign open.

use std::sync::Arc;

use ah_foreign_sqlite::isolation::is_history_key_holder;
use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use ah_local_db::history::migration::{
    DAEMON_DB_KEY_FILE_NAME, DAEMON_DB_KEYCHAIN_ACCOUNT, DAEMON_DB_KEYCHAIN_SERVICE,
    daemon_database_key_loader,
};
use ah_local_db::{
    ChatHistoryKeyStorage, Database, KeyStoreSource, PoolConfig, sqlite_file_is_plaintext,
};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const DAEMON_KEY: [u8; 32] = [0x33; 32];
const SENTINEL: &str = "fixture-sentinel-daemon-row-7d1e";

async fn write_sentinel(db: &Database) {
    sqlx::query("CREATE TABLE IF NOT EXISTS fixture_notes (id INTEGER PRIMARY KEY, body TEXT)")
        .execute(db.pool())
        .await
        .expect("create the fixture table");
    sqlx::query("INSERT INTO fixture_notes (id, body) VALUES (1, ?)")
        .bind(SENTINEL)
        .execute(db.pool())
        .await
        .expect("insert the sentinel");
}

async fn read_sentinel(db: &Database) -> String {
    sqlx::query("SELECT body FROM fixture_notes WHERE id = 1")
        .fetch_one(db.pool())
        .await
        .expect("read the sentinel")
        .try_get("body")
        .expect("body")
}

/// Whether `needle` occurs in the database file or its `-wal`.
fn on_disk(path: &std::path::Path, needle: &str) -> bool {
    ["", "-wal"].iter().any(|suffix| {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        std::fs::read(&name)
            .map(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
            .unwrap_or(false)
    })
}

/// SDS-AREQ14: a keyed open of an existing plaintext `daemon.sqlite` does not
/// convert it. It fails with `Error::PlaintextNotConverted`, naming the file,
/// and the file is byte-identical afterwards, still plaintext, with no
/// journal created; an unkeyed open still serves it.
#[tokio::test]
async fn a_keyed_open_refuses_an_existing_plaintext_database_and_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let plain = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("open plaintext");
    write_sentinel(&plain).await;
    plain.close().await;
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "the fixture is plaintext"
    );
    let before = std::fs::read(&path).expect("read the plaintext file");

    let error = Database::open_sqlite_path_keyed(
        &path,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(DAEMON_KEY),
    )
    .await
    .expect_err("a keyed open never converts an existing plaintext file");
    assert!(
        matches!(&error, ah_local_db::Error::PlaintextNotConverted { path: refused } if refused == &path),
        "a refusal naming the file: {error}"
    );
    assert!(
        error.to_string().contains("ah server encrypt-database"),
        "the refusal names the gated step: {error}"
    );
    assert_eq!(
        std::fs::read(&path).expect("read again"),
        before,
        "the file is byte-identical"
    );
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    assert!(
        !std::path::Path::new(&wal).exists(),
        "no journal was created"
    );

    let unkeyed = Database::open_sqlite_path(&path, &PoolConfig::default())
        .await
        .expect("an unkeyed open still serves it");
    assert_eq!(read_sentinel(&unkeyed).await, SENTINEL);
    unkeyed.close().await;
    assert!(
        sqlite_file_is_plaintext(&path).expect("header"),
        "still plaintext"
    );
}

#[tokio::test]
async fn a_keyed_open_creates_a_new_database_encrypted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let db = Database::open_sqlite_path_keyed(
        &path,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(DAEMON_KEY),
    )
    .await
    .expect("keyed open creates");
    // `chat_sessions` is created by migration 20261028000100, so its presence
    // shows the migration set ran on the keyed file.
    let migrated: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = 'chat_sessions'",
    )
    .fetch_one(db.pool())
    .await
    .expect("read the schema")
    .try_get("n")
    .expect("n");
    assert_eq!(migrated, 1, "the migration set was applied");
    write_sentinel(&db).await;
    let through_reader: String = sqlx::query("SELECT body FROM fixture_notes WHERE id = 1")
        .fetch_one(db.read_pool())
        .await
        .expect("the read pool is keyed")
        .try_get("body")
        .expect("body");
    assert_eq!(through_reader, SENTINEL);
    db.close().await;
    assert!(!sqlite_file_is_plaintext(&path).expect("header"));
    assert!(!on_disk(&path, SENTINEL));

    let again = Database::open_sqlite_path_keyed(
        &path,
        &PoolConfig::default(),
        SymmetricKey::from_bytes(DAEMON_KEY),
    )
    .await
    .expect("a second keyed open");
    assert_eq!(read_sentinel(&again).await, SENTINEL);
    again.close().await;
    assert!(
        Database::open_sqlite_path(&path, &PoolConfig::default()).await.is_err(),
        "an unkeyed open of the encrypted file fails"
    );
    assert!(
        Database::open_sqlite_path_keyed(
            &path,
            &PoolConfig::default(),
            SymmetricKey::from_bytes([0x34; 32])
        )
        .await
        .is_err(),
        "a wrong key fails"
    );
}

/// Keying `daemon.sqlite` does not declare the process the history-key
/// holder: a foreign store still opens afterwards (the recorder, the CLI and
/// the daemon all do both).
#[tokio::test]
async fn the_daemon_key_does_not_make_the_process_a_history_key_holder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path_keyed(
        &dir.path().join("daemon.sqlite"),
        &PoolConfig::default(),
        SymmetricKey::from_bytes(DAEMON_KEY),
    )
    .await
    .expect("keyed open");
    write_sentinel(&db).await;
    assert!(
        !is_history_key_holder(),
        "the daemon key is not the history key"
    );
    let foreign = dir.path().join("Cookies");
    rusqlite::Connection::open(&foreign)
        .and_then(|conn| conn.execute_batch("CREATE TABLE cookies (host_key TEXT, name TEXT)"))
        .expect("create an invented foreign store");
    open_foreign_sqlite(&foreign, ForeignOpenOptions::default())
        .expect("a foreign open still works in the process");
    db.close().await;
}

/// The daemon-key loader keeps the key under its own entry and key file: it
/// provisions one key into the (mock) OS store, returns the same key on the
/// next load, and writes no key file while the store holds it.
#[test]
fn the_daemon_key_loader_uses_its_own_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store: Arc<keyring_core::CredentialStore> =
        keyring_core::mock::Store::new().expect("mock store");
    let loader = daemon_database_key_loader(
        ChatHistoryKeyStorage::OsStore,
        &dir.path().join("daemon.sqlite"),
    )
    .with_store(KeyStoreSource::Explicit(Arc::clone(&store)));
    assert_eq!(
        loader.key_file(),
        Some(dir.path().join(DAEMON_DB_KEY_FILE_NAME).as_path())
    );
    let first = loader.load_or_provision().expect("provision");
    let second = loader.load_or_provision().expect("load");
    assert_eq!(first.as_bytes(), second.as_bytes(), "one key per database");
    let stored = store
        .build(DAEMON_DB_KEYCHAIN_SERVICE, DAEMON_DB_KEYCHAIN_ACCOUNT, None)
        .expect("entry")
        .get_secret()
        .expect("the key is in the store");
    assert_eq!(stored, first.as_bytes().to_vec());
    assert!(
        !dir.path().join(DAEMON_DB_KEY_FILE_NAME).exists(),
        "no key file is written"
    );
}
