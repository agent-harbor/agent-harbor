// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: converting a plaintext SQLite database (`daemon.sqlite`) to a
//! SQLCipher page-encrypted one with `sqlcipher_export`, the path SDS2 proved.
//!
//! CRITICAL SAFETY: the fixture database is built in a temp dir with invented
//! data; no real user database is touched. No mocks: a real plaintext SQLite
//! file is encrypted in place and verified against the real SQLCipher engine.

use std::str::FromStr as _;

use ah_local_db::daemon_db_conversion::{ConversionRequest, convert_database};
use ah_vault_crypto::SymmetricKey;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, Executor as _, Row as _};

const DAEMON_KEY: [u8; 32] = [0x33; 32];
const SENTINEL: &str = "fixture-sentinel-row-a1b2c3";

/// A plaintext (unkeyed) database cannot be keyed in place; its contents are
/// exported into a fresh keyed database that then replaces it. Afterwards the
/// file has no plaintext SQLite header, an unkeyed open cannot read it, and the
/// right key reads the sentinel row back.
#[tokio::test]
async fn test_plaintext_daemon_sqlite_is_encrypted_with_sqlcipher_export() {
    sqlx::any::install_default_drivers();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");

    // Build a plaintext database with a sentinel row.
    {
        let mut conn = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .expect("options")
            .create_if_missing(true)
            .disable_statement_logging()
            .connect()
            .await
            .expect("create plaintext db");
        // WAL, as every `Database::open` leaves `daemon.sqlite`: only a WAL
        // database shows another connection as a held lock.
        conn.execute("PRAGMA journal_mode = WAL").await.expect("enter WAL mode");
        conn.execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
            .await
            .expect("create table");
        sqlx::query("INSERT INTO notes (id, body) VALUES (1, ?)")
            .bind(SENTINEL)
            .execute(&mut conn)
            .await
            .expect("insert sentinel");
        conn.close().await.expect("close");
    }

    // The plaintext file starts with the SQLite magic.
    let before = std::fs::read(&path).expect("read before");
    assert!(
        before.starts_with(b"SQLite format 3\0"),
        "fixture is not plaintext SQLite"
    );

    // Encrypt in place through the gated step (SDS-AREQ14): an escrow of
    // the key outside the database's directory, and a new backup path.
    let key = SymmetricKey::from_bytes(DAEMON_KEY);
    let elsewhere = tempfile::tempdir().expect("escrow tempdir");
    let escrow = elsewhere.path().join("daemon-db.key.escrow");
    std::fs::write(&escrow, DAEMON_KEY).expect("write the escrow");
    let backup = elsewhere.path().join("daemon.sqlite.backup");
    convert_database(&ConversionRequest {
        database: &path,
        backup: &backup,
        key_escrow: ah_local_db::daemon_db_conversion::KeyEscrow::File(&escrow),
        key: &key,
        progress: &|_| {},
        progress_interval: std::time::Duration::from_secs(30),
    })
    .await
    .expect("encrypt in place");

    // The header is gone (page 1 is encrypted).
    let after = std::fs::read(&path).expect("read after");
    assert!(
        !after.starts_with(b"SQLite format 3\0"),
        "the encrypted file must not start with the plaintext header"
    );
    // The sentinel text is nowhere in the encrypted bytes.
    assert!(
        !after.windows(SENTINEL.len()).any(|w| w == SENTINEL.as_bytes()),
        "the sentinel must not appear in the encrypted file"
    );

    // An unkeyed open cannot read it.
    {
        let mut conn = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .expect("options")
            .connect()
            .await
            .expect("connect unkeyed");
        let result = conn.fetch_optional("SELECT body FROM notes WHERE id = 1").await;
        assert!(
            result.is_err(),
            "an unkeyed read must fail on the encrypted file"
        );
        let _ = conn.close().await;
    }

    // The right key reads the sentinel back.
    {
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .expect("options");
        let options = ah_local_db::sqlcipher::keyed_sqlite_connect_options(options, &key)
            .expect("key options");
        let mut conn = options.connect().await.expect("connect keyed");
        let row = sqlx::query("SELECT body FROM notes WHERE id = 1")
            .fetch_one(&mut conn)
            .await
            .expect("read keyed");
        let body: String = row.try_get("body").expect("decode body");
        assert_eq!(body, SENTINEL, "the decrypted row must match the original");
        let _ = conn.close().await;
    }
}
