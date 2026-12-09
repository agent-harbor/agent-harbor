// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server encrypt-database`: the gated, operator-run conversion of an
//! existing plaintext `daemon.sqlite` to encryption at rest under the daemon
//! key (`specs/Encrypted-Chat-History-Database.md` § "Converting an existing
//! database is a gated step (SDS-AREQ14, SDS-AREQ15)").
//!
//! No start converts an existing database (SDS-AREQ14). This command is the
//! one way a plaintext `daemon.sqlite` becomes encrypted, and an operator runs
//! it in a planned window with the server stopped:
//!
//! ```text
//! ah server encrypt-database --db-path <daemon.sqlite> --backup <new path> \
//!     --key-escrow <file outside the database's directory> --server-is-stopped
//! ```
//!
//! The escrow is checked before the key is loaded or anything is locked or
//! written (SDS-AREQ15); the key is the daemon's, loaded from the host's key
//! storage as the daemon loads it (`[history] key-storage`), and must equal
//! the escrow's. The conversion itself, with its verified backup and progress
//! reports, is [`ah_local_db::daemon_db_conversion::convert_database`].

use std::path::PathBuf;

use ah_local_db::daemon_db_conversion::{
    ConversionProgress, ConversionRequest, KeyEscrow, PROGRESS_INTERVAL, convert_database,
    read_key_escrow,
};
use anyhow::{Context as _, Result, bail};
use clap::Args;

/// Arguments of `ah server encrypt-database`.
#[derive(Args, Debug, Clone)]
#[command(group(clap::ArgGroup::new("escrow").required(true).args(["key_escrow", "key_escrow_declared"])))]
pub struct EncryptDatabaseArgs {
    /// The plaintext `daemon.sqlite` to convert in place. Required: the
    /// conversion never guesses which database it changes.
    #[arg(long, value_name = "PATH")]
    pub db_path: PathBuf,
    /// Where to write the verified plaintext backup taken before the
    /// conversion. Must not exist. Keep it as privately as the database, and
    /// delete it once the converted database has served.
    #[arg(long, value_name = "PATH")]
    pub backup: PathBuf,
    /// A file outside the database's directory holding the daemon key (32
    /// raw bytes or 64 hexadecimal characters, as `daemon-db.key`): the key's
    /// escrow (SDS-AREQ15), such as the hub's agenix secret mount. Read only.
    #[arg(long, value_name = "PATH")]
    pub key_escrow: Option<PathBuf>,
    /// A declared escrow instead (SDS-AREQ15, workstations): the age file
    /// `ah server export-key` wrote, with its `.fingerprint`, committed and
    /// pushed in the infra repository's checkout. It is not decrypted.
    #[arg(long, value_name = "PATH")]
    pub key_escrow_declared: Option<PathBuf>,
    /// Confirms that no server, recorder or other `ah` process has the
    /// database open. The conversion also refuses when SQLite reports
    /// another connection.
    #[arg(long)]
    pub server_is_stopped: bool,
}

impl EncryptDatabaseArgs {
    /// Run the conversion, printing each phase to standard error.
    #[allow(clippy::disallowed_methods)] // user-facing progress (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        if !self.server_is_stopped {
            bail!(
                "stop the server first and pass --server-is-stopped: the conversion locks the \
                 database exclusively and refuses while any process has it open"
            );
        }
        let database = std::path::absolute(&self.db_path).unwrap_or_else(|_| self.db_path.clone());
        let escrow = match (&self.key_escrow, &self.key_escrow_declared) {
            (Some(file), None) => KeyEscrow::File(file),
            (None, Some(declared)) => KeyEscrow::Declared(declared),
            _ => bail!("name exactly one of --key-escrow and --key-escrow-declared"),
        };
        // SDS-AREQ15 before the key is loaded, where that is possible: a
        // refused key file loads, provisions and changes nothing. A declared
        // escrow names the key by its fingerprint, so it is checked with the
        // loaded key (by `convert_database`), which its export loaded first.
        if let KeyEscrow::File(file) = escrow {
            read_key_escrow(&database, file)?;
        }
        let key = load_daemon_key(&database).await?;
        let progress = |line: &ConversionProgress| eprintln!("encrypt-database: {line}");
        let request = ConversionRequest {
            database: &database,
            backup: &self.backup,
            key_escrow: escrow,
            key: &key,
            progress: &progress,
            progress_interval: PROGRESS_INTERVAL,
        };
        let report = convert_database(&request)
            .await
            .with_context(|| format!("converting {}", database.display()))?;
        println!(
            "encrypted {} under the daemon key: {} tables, {} rows; verified backup {} ({} bytes)",
            database.display(),
            report.tables,
            report.rows,
            self.backup.display(),
            report.backup_bytes
        );
        Ok(())
    }
}

/// The daemon key for `database`, from the host's key storage as the daemon
/// loads it; a keystore dialog may appear, since a person runs this command.
pub(crate) async fn load_daemon_key(
    database: &std::path::Path,
) -> Result<ah_vault_crypto::SymmetricKey> {
    let loader = crate::chat_history_cmd::daemon_database_key_loader_for_opener(database);
    tokio::task::spawn_blocking(move || loader.load_or_provision())
        .await
        .context("the daemon key loader stopped unexpectedly")?
        .with_context(|| format!("loading the daemon key for {}", database.display()))
}
