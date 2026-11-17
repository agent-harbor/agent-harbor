// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SQLCipher page-level encryption: keying a connection and proving the engine.
//!
//! The workspace links SQLCipher instead of plain SQLite (`libsqlite3-sys`
//! `bundled-sqlcipher` with CommonCrypto on macOS, and
//! `bundled-sqlcipher-vendored-openssl` elsewhere; see this crate's
//! `Cargo.toml`). An unkeyed connection behaves as plain SQLite, so every
//! existing database keeps working. A keyed connection encrypts every page of
//! the main file and of its WAL, including FTS5 shadow tables.
//! See `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
//! the history database" for the design this module serves.
//!
//! Three rules govern keyed databases, and the helpers below encode them:
//!
//! 1. **The key is the first statement the connection runs against the file.**
//!    SQLCipher derives the page cipher when page 1 is first read; a statement
//!    that reads the schema before `PRAGMA key` leaves the connection unkeyed.
//!    `SqliteConnectOptions` orders a `key` pragma ahead of every other pragma
//!    it sends (sqlx-sqlite 0.8 `SqliteConnectOptions::new`). A runtime
//!    `AnyPool` cannot carry SQLite pragmas, so it keys in `after_connect`
//!    through [`key_connection`]; the only statement SQLx runs before that hook
//!    is `PRAGMA foreign_keys = ON`, which does not read the file.
//! 2. **Keys are passed raw** (`x'<64 hex digits>'`), which skips SQLCipher's
//!    PBKDF2 derivation (256,000 iterations) on every open. The key is already
//!    a uniformly random 256-bit secret held by the OS key store, so the KDF
//!    would add latency and no strength.
//!    <https://www.zetetic.net/sqlcipher/sqlcipher-api/#key>
//! 3. **Fail closed when the engine is not SQLCipher.** Plain SQLite treats
//!    `PRAGMA key` as an unknown pragma and silently ignores it, so a build that
//!    lost the SQLCipher feature would write the "encrypted" database in
//!    plaintext. [`key_connection`] refuses unless `PRAGMA cipher_version`
//!    answers, and then proves the key by reading the schema.
//!
//! Key material never reaches a log. SQLx logs the text of every statement a
//! connection runs (target `sqlx::query`), and the `PRAGMA key` text contains
//! the key. [`keyed_sqlite_connect_options`] therefore disables statement
//! logging on the options it keys, and [`keyed_any_connect_options`] does the
//! same for an `AnyPool` that keys in `after_connect`. [`key_connection`]
//! cannot see the logging settings of the connection it is handed, so an
//! `AnyPool` that uses it must be built from [`keyed_any_connect_options`];
//! `tests/sqlcipher_compat.rs` captures every tracing event of a keyed pool and
//! asserts that the key never appears.
//!
//! A process that keys a history connection holds the unlocked history key,
//! and the SDS2 decision in the spec forbids such a process to open a foreign
//! SQLite database (a browser cookie store, a third-party agent's session
//! store): a memory-corruption bug triggered by a malformed foreign file must
//! not be able to reach the key. [`keyed_sqlite_connect_options`] and
//! [`key_connection`] therefore declare the process the history-key holder
//! through `ah_foreign_sqlite::isolation`, which makes every later foreign open
//! in the process fail, and they refuse to key at all in a process that has
//! already opened a foreign database.

use ah_foreign_sqlite::isolation::{ForeignDatabaseAlreadyOpened, declare_history_key_holder};
use ah_vault_crypto::SymmetricKey;
use sqlx::any::AnyConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ColumnIndex, ConnectOptions, Database, Decode, Executor, Row, Type};
use zeroize::Zeroizing;

/// The crypto provider SQLCipher must report on this platform.
///
/// macOS links Apple's CommonCrypto (no OpenSSL in the binary); Linux and
/// Windows link a statically vendored OpenSSL. `libsqlite3-sys` falls back to
/// a system OpenSSL on macOS when `OPENSSL_DIR` (or both `OPENSSL_LIB_DIR` and
/// `OPENSSL_INCLUDE_DIR`) is set at build time, so the tests assert this value
/// rather than trusting the feature selection.
pub const EXPECTED_CIPHER_PROVIDER: &str = if cfg!(target_os = "macos") {
    "commoncrypto"
} else {
    "openssl"
};

/// What a connection reports about the SQLite engine it runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineIdentity {
    /// `sqlite_version()`, e.g. `3.39.4` for SQLCipher 4.5.3.
    pub sqlite_version: String,
    /// `PRAGMA cipher_version`; `None` on plain SQLite.
    pub cipher_version: Option<String>,
    /// `PRAGMA cipher_provider`; SQLCipher answers it only on a keyed
    /// connection, so `None` on unkeyed connections and on plain SQLite.
    pub cipher_provider: Option<String>,
}

impl EngineIdentity {
    /// Whether the engine is SQLCipher (whether or not this connection is keyed).
    pub fn is_sqlcipher(&self) -> bool {
        self.cipher_version.is_some()
    }
}

/// The SQL literal SQLCipher accepts as a raw 256-bit key: `"x'<hex>'"`.
///
/// The double quotes make the whole `x'…'` form the pragma's string argument,
/// which is how SQLCipher distinguishes a raw key from a passphrase.
fn raw_key_literal(key: &SymmetricKey) -> Zeroizing<String> {
    let hex = Zeroizing::new(hex::encode(key.as_bytes()));
    Zeroizing::new(format!("\"x'{}'\"", hex.as_str()))
}

/// The complete `PRAGMA key` statement for `key`, wiped from memory on drop.
fn key_statement(key: &SymmetricKey) -> Zeroizing<String> {
    Zeroizing::new(format!("PRAGMA key = {}", raw_key_literal(key).as_str()))
}

/// Add `key` to SQLite connect options, so every physical connection the
/// resulting pool opens is keyed before anything else touches the file.
///
/// SQLx sends the `key` pragma first regardless of the order the builder calls
/// are made in. Statement logging is disabled because SQLx logs the pragma
/// text, which contains the key. The options keep a (non-zeroizing) copy of
/// the literal for as long as the pool lives, because the pool re-runs the
/// pragmas for every connection it opens.
///
/// Declares this process the history-key holder (see the module
/// documentation), and fails if the process has already opened a foreign
/// SQLite database.
pub fn keyed_sqlite_connect_options(
    options: SqliteConnectOptions,
    key: &SymmetricKey,
) -> Result<SqliteConnectOptions, ForeignDatabaseAlreadyOpened> {
    declare_history_key_holder()?;
    Ok(daemon_keyed_sqlite_connect_options(options, key))
}

/// Prepare `AnyPool` connect options for a pool whose connections are keyed in
/// `after_connect` with [`key_connection`].
///
/// The key itself cannot travel in `AnyConnectOptions` (they carry no SQLite
/// pragmas), so this only does the half that must happen before the pool
/// connects: it turns statement logging off, both the per-statement level and
/// the slow-statement warning, because the `PRAGMA key` statement
/// [`key_connection`] runs would otherwise be logged with the key in it. Do not
/// re-enable logging on the returned options.
pub fn keyed_any_connect_options(options: AnyConnectOptions) -> AnyConnectOptions {
    options.disable_statement_logging()
}

/// Read one text value, `None` when the statement returns no row or NULL.
async fn query_optional_text<DB, C>(connection: &mut C, sql: &str) -> sqlx::Result<Option<String>>
where
    DB: Database,
    C: Send,
    for<'c> &'c mut C: Executor<'c, Database = DB>,
    String: for<'r> Decode<'r, DB> + Type<DB>,
    Option<String>: for<'r> Decode<'r, DB> + Type<DB>,
    usize: ColumnIndex<DB::Row>,
{
    let row = (&mut *connection).fetch_optional(sql).await?;
    match row {
        Some(row) => row.try_get::<Option<String>, usize>(0),
        None => Ok(None),
    }
}

/// Report the engine behind `connection`: SQLite version, and the SQLCipher
/// version and crypto provider when present.
pub async fn engine_identity<DB, C>(connection: &mut C) -> sqlx::Result<EngineIdentity>
where
    DB: Database,
    C: Send,
    for<'c> &'c mut C: Executor<'c, Database = DB>,
    String: for<'r> Decode<'r, DB> + Type<DB>,
    Option<String>: for<'r> Decode<'r, DB> + Type<DB>,
    usize: ColumnIndex<DB::Row>,
{
    let sqlite_version = query_optional_text(connection, "SELECT sqlite_version()")
        .await?
        .ok_or_else(|| sqlx::Error::Protocol("sqlite_version() returned no value".into()))?;
    let cipher_version = query_optional_text(connection, "PRAGMA cipher_version")
        .await?
        .filter(|version| !version.is_empty());
    let cipher_provider = query_optional_text(connection, "PRAGMA cipher_provider")
        .await?
        .filter(|provider| !provider.is_empty());
    Ok(EngineIdentity {
        sqlite_version,
        cipher_version,
        cipher_provider,
    })
}

/// Key a freshly opened connection and prove that the key took effect.
///
/// Runs `PRAGMA key` with the raw key, refuses when the engine is not
/// SQLCipher (plain SQLite would ignore the pragma and store plaintext), and
/// reads the schema so a wrong key fails here ("file is not a database")
/// instead of on the first query. Intended for `AnyPoolOptions::after_connect`
/// and for any connection not built from [`keyed_sqlite_connect_options`]; it
/// must be the first thing the caller runs on the connection, and the
/// connection's options must have statement logging off (build an `AnyPool`'s
/// options with [`keyed_any_connect_options`]), or SQLx logs the key.
///
/// Declares this process the history-key holder (see the module
/// documentation), and refuses, before the key touches the connection, if the
/// process has already opened a foreign SQLite database.
pub async fn key_connection<DB, C>(
    connection: &mut C,
    key: &SymmetricKey,
) -> sqlx::Result<EngineIdentity>
where
    DB: Database,
    C: Send,
    for<'c> &'c mut C: Executor<'c, Database = DB>,
    String: for<'r> Decode<'r, DB> + Type<DB>,
    Option<String>: for<'r> Decode<'r, DB> + Type<DB>,
    usize: ColumnIndex<DB::Row>,
{
    declare_history_key_holder().map_err(|refusal| sqlx::Error::Protocol(refusal.to_string()))?;
    key_and_prove(connection, key).await
}

/// [`key_connection`] for `daemon.sqlite`, keyed with the **daemon key**
/// (SDS3): the same keying and the same proofs (SQLCipher engine, right key),
/// without declaring the process the history-key holder.
///
/// The SDS2 isolation rule protects the history key, which SDS4 lets the user
/// lock; it keeps a process that parses foreign SQLite files from holding it.
/// The daemon key is always available to every process that opens
/// `daemon.sqlite` (`specs/Encrypted-Chat-History-Database.md` § "Encrypting
/// `daemon.sqlite` (SDS3)"): it protects the file against readers of the
/// disk, not against a process that already has the database open, so a
/// foreign-file exploit in such a process gains nothing from the key it could
/// not read through the open connection. The recorder, the CLI and the daemon
/// all open foreign stores and `daemon.sqlite`, so the daemon key must not
/// trip the rule.
pub async fn key_daemon_connection<DB, C>(
    connection: &mut C,
    key: &SymmetricKey,
) -> sqlx::Result<EngineIdentity>
where
    DB: Database,
    C: Send,
    for<'c> &'c mut C: Executor<'c, Database = DB>,
    String: for<'r> Decode<'r, DB> + Type<DB>,
    Option<String>: for<'r> Decode<'r, DB> + Type<DB>,
    usize: ColumnIndex<DB::Row>,
{
    key_and_prove(connection, key).await
}

/// [`keyed_sqlite_connect_options`] for `daemon.sqlite` and the daemon key:
/// see [`key_daemon_connection`] for why it does not declare the process the
/// history-key holder.
pub fn daemon_keyed_sqlite_connect_options(
    options: SqliteConnectOptions,
    key: &SymmetricKey,
) -> SqliteConnectOptions {
    options
        .pragma("key", raw_key_literal(key).to_string())
        .disable_statement_logging()
}

/// Key `connection` with `key` and prove it: the shared body of
/// [`key_connection`] and [`key_daemon_connection`].
async fn key_and_prove<DB, C>(
    connection: &mut C,
    key: &SymmetricKey,
) -> sqlx::Result<EngineIdentity>
where
    DB: Database,
    C: Send,
    for<'c> &'c mut C: Executor<'c, Database = DB>,
    String: for<'r> Decode<'r, DB> + Type<DB>,
    Option<String>: for<'r> Decode<'r, DB> + Type<DB>,
    usize: ColumnIndex<DB::Row>,
{
    let statement = key_statement(key);
    // `fetch_optional`, not `execute`: SQLCipher 4 answers `PRAGMA key` with
    // a one-row result ("ok"), and the row must be consumed either way.
    (&mut *connection).fetch_optional(statement.as_str()).await?;
    drop(statement);

    let identity = engine_identity(connection).await?;
    if !identity.is_sqlcipher() {
        return Err(sqlx::Error::Protocol(
            "the linked SQLite engine is not SQLCipher; refusing to use a database \
             that would be written in plaintext"
                .into(),
        ));
    }
    // Reading the schema decrypts page 1; a wrong key fails here with
    // SQLITE_NOTADB ("file is not a database"). Only the error matters, so the
    // count itself is not decoded.
    (&mut *connection).fetch_one("SELECT count(*) FROM sqlite_master").await?;
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The raw-key literal is the exact form SQLCipher documents for a 256-bit
    /// key: a double-quoted blob literal of 64 hex digits, no passphrase.
    #[test]
    fn test_raw_key_literal_is_documented_blob_form() {
        let key = SymmetricKey::from_bytes([0xA5; 32]);
        let literal = raw_key_literal(&key);
        assert_eq!(literal.len(), 3 + 64 + 2);
        assert!(literal.starts_with("\"x'") && literal.ends_with("'\""));
        assert_eq!(&literal[3..67], "a5".repeat(32));
        assert_eq!(
            key_statement(&key).as_str(),
            format!("PRAGMA key = {}", literal.as_str())
        );
    }
}
