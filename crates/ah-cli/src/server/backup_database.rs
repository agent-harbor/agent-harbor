// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server backup-database`: an online, transactionally consistent copy of
//! `daemon.sqlite` that stays encrypted under the daemon key
//! (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
//! item 11).
//!
//! The fleet hub's hourly snapshot unit used `sqlite3 … VACUUM INTO`, which
//! cannot read a `daemon.sqlite` encrypted at rest: `sqlite3` has no key. This
//! command opens the file as every other `ah` opener does — loading the daemon
//! key from the host's key storage when the file is encrypted
//! (`ah_local_db::daemon_db_key`) — and runs `VACUUM INTO` on that keyed,
//! read-only connection. SQLCipher writes the copy under the key of the
//! connection's main database, so the backup is as encrypted as the file it
//! copies, under the same key; a plaintext file (keying not switched on yet)
//! is copied plaintext.
//!
//! `VACUUM INTO` reads one read transaction's snapshot while the hub keeps
//! writing (WAL readers do not block writers):
//! <https://www.sqlite.org/lang_vacuum.html#vacuuminto>. The output must not
//! exist; the caller picks a fresh path and moves the finished copy into
//! place.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use clap::Args;

/// Arguments of `ah server backup-database`.
#[derive(Args, Debug, Clone)]
pub struct BackupDatabaseArgs {
    /// The `daemon.sqlite` to copy. Required: a backup never guesses which
    /// database it copies.
    #[arg(long, value_name = "PATH")]
    pub db_path: PathBuf,
    /// Where to write the copy. Must not exist.
    #[arg(long, value_name = "PATH")]
    pub output: PathBuf,
}

/// What a backup wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupEncryption {
    /// The source and the copy are encrypted under the daemon key.
    Encrypted,
    /// The source is plaintext, and so is the copy.
    Plaintext,
}

impl BackupDatabaseArgs {
    /// Write the copy.
    #[allow(clippy::disallowed_methods)] // user-facing result (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        let encryption = backup_database(&self.db_path, &self.output).await?;
        println!(
            "wrote {} ({})",
            self.output.display(),
            match encryption {
                BackupEncryption::Encrypted => "encrypted under the daemon key",
                BackupEncryption::Plaintext => "plaintext, as the source is",
            }
        );
        Ok(())
    }
}

/// A read-only connection to the daemon database at `database` (an absolute
/// path to an existing file), keyed as the file needs: the path is declared
/// a daemon's database, whatever this process's own default is, so its key
/// is loaded for it — read-only, as an opener never creates or replaces a
/// key. Shared by `backup-database` and `import-census`, the two commands
/// that read a daemon's database they do not own.
///
/// # Errors
///
/// When the file is encrypted and no daemon key can be loaded for it, or the
/// connection fails.
pub(crate) async fn connect_daemon_database_read_only(
    database: &std::path::Path,
) -> Result<sqlx::SqliteConnection> {
    use sqlx::Connection as _;
    ah_local_db::daemon_db_key::declare_daemon_database(database);
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(database)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::from_secs(30));
    let options = ah_local_db::daemon_db_key::keyed_sqlite_connect_options(database, options)
        .await
        .with_context(|| format!("opening {}", database.display()))?;
    sqlx::SqliteConnection::connect_with(&options)
        .await
        .with_context(|| format!("connecting to {}", database.display()))
}

/// Copy `database` to `output` with `VACUUM INTO` on a connection keyed as
/// the file needs, and check the copy is encrypted exactly when the source
/// is.
///
/// # Errors
///
/// When the source is missing, the output exists, the source is encrypted and
/// no daemon key can be loaded for it, or the copy fails; a partial output is
/// removed.
pub async fn backup_database(
    database: &std::path::Path,
    output: &std::path::Path,
) -> Result<BackupEncryption> {
    use sqlx::Connection as _;
    let database = std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf());
    if !database.is_file() {
        bail!("no database at {}", database.display());
    }
    if output.exists() {
        bail!(
            "{} exists; a backup is written to a new path",
            output.display()
        );
    }
    let output_text = output
        .to_str()
        .with_context(|| format!("{} is not UTF-8", output.display()))?
        .to_string();
    let source_plaintext = ah_local_db::sqlite_file_is_plaintext(&database)
        .with_context(|| format!("reading the header of {}", database.display()))?;
    let mut connection = connect_daemon_database_read_only(&database).await?;
    let copied = async {
        sqlx::query("VACUUM INTO ?").bind(&output_text).execute(&mut connection).await?;
        connection.close().await
    }
    .await;
    if let Err(error) = copied {
        let _ = std::fs::remove_file(output);
        return Err(anyhow::Error::new(error).context(format!(
            "copying {} into {}",
            database.display(),
            output.display()
        )));
    }
    let copy_plaintext = ah_local_db::sqlite_file_is_plaintext(output)
        .with_context(|| format!("reading the header of {}", output.display()))?;
    if copy_plaintext != source_plaintext {
        let _ = std::fs::remove_file(output);
        bail!(
            "the copy of {} is {} while the source is {}; it was removed",
            database.display(),
            if copy_plaintext {
                "plaintext"
            } else {
                "encrypted"
            },
            if source_plaintext {
                "plaintext"
            } else {
                "encrypted"
            },
        );
    }
    Ok(if source_plaintext {
        BackupEncryption::Plaintext
    } else {
        BackupEncryption::Encrypted
    })
}
