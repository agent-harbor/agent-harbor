// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An online, transactionally consistent copy of `history.sqlite`, encrypted
//! under the same history key (`ah server backup-history-database`; operator
//! decision 2026-11-26, to stage a hub release on a copy of a production
//! history database without stopping the hub).
//!
//! `history.sqlite` is page-encrypted by SQLCipher under the history key,
//! [`super::fts_store::history_database_key`] of the chat history master key
//! (`chat-history.master.key` where the key is file-backed). `sqlite3` has no
//! key, so `sqlite3 … VACUUM INTO` or `.backup` cannot read it. This opens the
//! file read-only on one connection keyed with the history key (statement
//! logging off, so the key never reaches a log), proves the key opens it, and
//! runs `VACUUM INTO` there, as `ah server backup-database` does for
//! `daemon.sqlite` (`crate::daemon_db_key`).
//!
//! Consistency: `VACUUM INTO` reads one read transaction's snapshot; in WAL
//! mode a reader neither blocks the hub's writers nor is blocked by them, so
//! the copy is the database as of one commit, whatever the hub writes
//! meanwhile (<https://www.sqlite.org/lang_vacuum.html#vacuuminto>,
//! <https://www.sqlite.org/wal.html#concurrency>).
//!
//! Encryption: SQLCipher writes the `VACUUM INTO` target under the key of the
//! connection's main database, so the copy is encrypted under the same history
//! key. The copy is checked before it is kept: its header must not be
//! plaintext, and it must open under the key with the source's schema. Any
//! failure removes the partial output.
//!
//! Why `VACUUM INTO` and not the SQLite online backup API between two keyed
//! connections: the backup API copies pages as they are and needs the two
//! files' cipher settings and key material to match, while `VACUUM INTO`
//! writes the target through the source connection's own codec and needs no
//! second connection; it is also what `ah server backup-database` uses.

use std::path::{Path, PathBuf};

use sqlx::{Connection as _, Row as _};

use ah_vault_crypto::key::SymmetricKey;

/// Why a backup failed. The message names files, never a key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HistoryBackupError(String);

/// The result of [`backup_history_database`].
pub type HistoryBackupResult<T> = Result<T, HistoryBackupError>;

/// What a backup wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryBackup {
    /// The copy.
    pub output: PathBuf,
    /// The copy's size in bytes.
    pub bytes: u64,
    /// How many schema objects (tables, indexes, triggers, views) the copy
    /// holds: the source's.
    pub schema_objects: i64,
}

/// Copy the `history.sqlite` at `source` to `output`, which must not exist,
/// keyed with `key` (the history key, [`super::fts_store::history_database_key`]
/// of the master key), while the hub may keep writing it.
///
/// Declares this process the history-key holder
/// (`ah_foreign_sqlite::isolation`), as every opener of `history.sqlite` does.
///
/// # Errors
///
/// When the source is missing or plaintext, the output exists, the key does
/// not open the source, the copy fails, or the copy does not open under the
/// key with the source's schema. A partial output is removed. No message
/// carries the key.
pub async fn backup_history_database(
    source: &Path,
    output: &Path,
    key: &SymmetricKey,
) -> HistoryBackupResult<HistoryBackup> {
    let source = std::path::absolute(source).unwrap_or_else(|_| source.to_path_buf());
    if !source.is_file() {
        return Err(failure(format!(
            "no history database at {}",
            source.display()
        )));
    }
    if output.exists() {
        return Err(failure(format!(
            "{} exists; a backup is written to a new path",
            output.display()
        )));
    }
    let output_text = output
        .to_str()
        .ok_or_else(|| failure(format!("{} is not UTF-8", output.display())))?
        .to_string();
    let plaintext = crate::sqlite_file_is_plaintext(&source).map_err(|error| {
        failure(format!(
            "reading the header of {}: {error}",
            source.display()
        ))
    })?;
    if plaintext {
        return Err(failure(format!(
            "{} is a plaintext SQLite file; a history database is always encrypted",
            source.display()
        )));
    }

    let mut connection = keyed_connection(&source, key, true).await?;
    let schema_objects = count_schema_objects(&mut connection).await.map_err(|error| {
        failure(format!(
            "the key does not open {} ({error})",
            source.display()
        ))
    })?;
    let copied = sqlx::query("VACUUM INTO ?").bind(&output_text).execute(&mut connection).await;
    let _ = connection.close().await;
    if let Err(error) = copied {
        let _ = std::fs::remove_file(output);
        return Err(failure(format!(
            "copying {} into {}: {error}",
            source.display(),
            output.display()
        )));
    }
    match check_copy(output, key, schema_objects).await {
        Ok(backup) => Ok(backup),
        Err(error) => {
            let _ = std::fs::remove_file(output);
            Err(error)
        }
    }
}

/// The copy is encrypted, owner-only, and opens under `key` with the
/// source's `schema_objects`.
async fn check_copy(
    output: &Path,
    key: &SymmetricKey,
    schema_objects: i64,
) -> HistoryBackupResult<HistoryBackup> {
    let plaintext = crate::sqlite_file_is_plaintext(output).map_err(|error| {
        failure(format!(
            "reading the header of {}: {error}",
            output.display()
        ))
    })?;
    if plaintext {
        return Err(failure(format!(
            "the copy {} is plaintext; it was removed",
            output.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(output, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| failure(format!("making {} owner-only: {error}", output.display())))?;
    }
    let mut copy = keyed_connection(output, key, true).await?;
    let copied_objects = count_schema_objects(&mut copy).await.map_err(|error| {
        failure(format!(
            "the copy {} does not open under the history key ({error}); it was removed",
            output.display()
        ))
    });
    let _ = copy.close().await;
    let copied_objects = copied_objects?;
    if copied_objects != schema_objects {
        return Err(failure(format!(
            "the copy {} holds {copied_objects} schema objects, the source {schema_objects}; \
             it was removed",
            output.display()
        )));
    }
    let bytes = std::fs::metadata(output)
        .map_err(|error| failure(format!("reading {}: {error}", output.display())))?
        .len();
    Ok(HistoryBackup {
        output: output.to_path_buf(),
        bytes,
        schema_objects,
    })
}

/// One connection to `path`, keyed with `key` before anything else runs on
/// it, statement logging off.
pub(crate) async fn keyed_connection(
    path: &Path,
    key: &SymmetricKey,
    read_only: bool,
) -> HistoryBackupResult<sqlx::SqliteConnection> {
    crate::db_status::ensure_registered();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(read_only)
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::from_secs(30));
    let options = crate::sqlcipher::keyed_sqlite_connect_options(options, key)
        .map_err(|refusal| failure(refusal.to_string()))?;
    let mut connection = sqlx::SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| failure(format!("opening {}: {error}", path.display())))?;
    // The backup's page-cache readings (`crate::db_status`).
    crate::db_status::name_connection(&mut connection, crate::db_status::Pool::Backup).await;
    Ok(connection)
}

/// How many schema objects the database holds: reading the schema is what
/// fails ("file is not a database") when the key is wrong.
async fn count_schema_objects(connection: &mut sqlx::SqliteConnection) -> sqlx::Result<i64> {
    sqlx::query("SELECT count(*) AS n FROM sqlite_master")
        .fetch_one(connection)
        .await?
        .try_get::<i64, _>("n")
}

fn failure(message: String) -> HistoryBackupError {
    HistoryBackupError(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::fts_store::{Fts5HistoryStore, history_database_key};
    use sqlx::Executor as _;

    fn history_key(byte: u8) -> SymmetricKey {
        history_database_key(&SymmetricKey::from_bytes([byte; 32]))
    }

    /// A history database with a probe table of `rows` rows, keyed with
    /// `key`.
    async fn history_with_rows(path: &Path, key: &SymmetricKey, rows: i64) -> Fts5HistoryStore {
        let store = Fts5HistoryStore::open(path, key.clone()).await.expect("open history");
        store
            .pool()
            .execute("CREATE TABLE backup_probe (n INTEGER NOT NULL, pad TEXT NOT NULL)")
            .await
            .expect("probe table");
        let mut written = 0;
        while written < rows {
            let mut tx = store.pool().begin().await.expect("tx");
            for _ in 0..500.min(rows - written) {
                written += 1;
                sqlx::query("INSERT INTO backup_probe (n, pad) VALUES (?, ?)")
                    .bind(written)
                    .bind("x".repeat(200))
                    .execute(&mut *tx)
                    .await
                    .expect("insert");
            }
            tx.commit().await.expect("commit");
        }
        store
    }

    async fn probe_rows(store: &Fts5HistoryStore) -> (i64, i64) {
        let row = sqlx::query("SELECT count(*) AS c, coalesce(max(n), 0) AS m FROM backup_probe")
            .fetch_one(store.pool())
            .await
            .expect("count");
        (
            row.try_get::<i64, _>("c").expect("c"),
            row.try_get::<i64, _>("m").expect("m"),
        )
    }

    /// A copy taken while the history is written opens under the history
    /// key, is encrypted, and is one commit's snapshot: its rows are the
    /// first N of the source, with no row missing in between.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_copy_taken_while_the_history_is_written_opens_under_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("history.sqlite");
        let key = history_key(7);
        let store = history_with_rows(&source, &key, 20_000).await;

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let pool = store.pool().clone();
            let stop = std::sync::Arc::clone(&stop);
            tokio::spawn(async move {
                let mut n = 20_000_i64;
                let mut commits = 0_u32;
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    let mut tx = pool.begin().await.expect("tx");
                    for _ in 0..50 {
                        n += 1;
                        sqlx::query("INSERT INTO backup_probe (n, pad) VALUES (?, ?)")
                            .bind(n)
                            .bind("y".repeat(200))
                            .execute(&mut *tx)
                            .await
                            .expect("insert");
                    }
                    tx.commit().await.expect("commit");
                    commits += 1;
                }
                commits
            })
        };
        // Let the writer commit before the copy starts, and keep it writing
        // throughout.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let output = dir.path().join("history-copy.sqlite");
        let backup = backup_history_database(&source, &output, &key).await.expect("backup");
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let commits = writer.await.expect("writer");
        assert!(commits > 0, "the hub kept writing during the copy");

        assert_eq!(backup.output, output);
        assert!(backup.bytes > 0);
        assert!(
            !crate::sqlite_file_is_plaintext(&output).expect("header"),
            "the copy is encrypted"
        );
        let copy = Fts5HistoryStore::open(&output, key.clone()).await.expect("the copy opens");
        let (copied, copied_max) = probe_rows(&copy).await;
        let (now, _) = probe_rows(&store).await;
        assert!(
            copied >= 20_000,
            "the copy has every row from before it began"
        );
        assert!(copied <= now, "and nothing the source does not have");
        assert_eq!(
            copied, copied_max,
            "a snapshot: rows 1..=N, none missing in between"
        );
        let check: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(copy.pool())
            .await
            .expect("integrity check");
        assert_eq!(check, "ok");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&output).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the copy is owner-only");
        }
    }

    /// Without the right key there is no copy, and the copy itself does not
    /// open without the key.
    #[tokio::test]
    async fn no_copy_without_the_key_and_the_copy_needs_the_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("history.sqlite");
        let key = history_key(7);
        let _store = history_with_rows(&source, &key, 100).await;

        let refused = dir.path().join("refused.sqlite");
        let error = backup_history_database(&source, &refused, &history_key(8))
            .await
            .expect_err("another key opens nothing");
        assert!(
            error.to_string().contains("the key does not open"),
            "{error}"
        );
        assert!(!refused.exists(), "no partial output is left");

        let output = dir.path().join("copy.sqlite");
        backup_history_database(&source, &output, &key).await.expect("backup");
        assert!(
            Fts5HistoryStore::open(&output, history_key(8)).await.is_err(),
            "the copy does not open under another key"
        );
    }

    /// A backup never overwrites a file and never copies a plaintext file.
    #[tokio::test]
    async fn an_existing_output_or_a_plaintext_source_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source = dir.path().join("history.sqlite");
        let key = history_key(7);
        let _store = history_with_rows(&source, &key, 10).await;

        let taken = dir.path().join("taken.sqlite");
        std::fs::write(&taken, b"already here").expect("write");
        let error = backup_history_database(&source, &taken, &key).await.expect_err("exists");
        assert!(error.to_string().contains("exists"), "{error}");
        assert_eq!(std::fs::read(&taken).expect("read"), b"already here");

        let plain = dir.path().join("plain.sqlite");
        let mut connection = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&plain)
                .create_if_missing(true),
        )
        .await
        .expect("plaintext database");
        connection.execute("CREATE TABLE t (x)").await.expect("table");
        connection.close().await.expect("close");
        let error = backup_history_database(&plain, &dir.path().join("p.sqlite"), &key)
            .await
            .expect_err("plaintext");
        assert!(error.to_string().contains("plaintext"), "{error}");

        let error =
            backup_history_database(&dir.path().join("missing"), &dir.path().join("m"), &key)
                .await
                .expect_err("missing");
        assert!(error.to_string().contains("no history database"), "{error}");
    }

    /// The master key file is read as the loader reads it (raw or hex), and
    /// left as it is: a backup reads a production key file and must not
    /// change it.
    #[test]
    fn the_master_key_file_is_read_and_left_as_it_is() {
        let dir = tempfile::tempdir().expect("tempdir");
        let raw = dir.path().join("raw.key");
        std::fs::write(&raw, [9u8; 32]).expect("write");
        let hex = dir.path().join("hex.key");
        std::fs::write(&hex, format!("{}\n", "09".repeat(32))).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&hex, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        }
        let from_raw = crate::read_master_key_file(&raw).expect("raw key");
        let from_hex = crate::read_master_key_file(&hex).expect("hex key");
        assert_eq!(from_raw.as_bytes(), from_hex.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&hex).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o640, "the key file is not changed");
        }
        let missing =
            crate::read_master_key_file(&dir.path().join("missing")).expect_err("missing");
        assert!(
            missing.to_string().contains("could not read the key file"),
            "{missing}"
        );
        let bad = dir.path().join("bad.key");
        std::fs::write(&bad, b"not a key").expect("write");
        assert!(crate::read_master_key_file(&bad).is_err());
    }
}
