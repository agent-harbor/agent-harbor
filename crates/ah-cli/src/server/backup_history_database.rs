// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server backup-history-database`: an online, transactionally consistent
//! copy of a hub's `history.sqlite`, encrypted under the same history key, as
//! `ah server backup-database` is for `daemon.sqlite` (operator decision
//! 2026-11-26: stage a hub release on a copy of production's history
//! database without stopping the hub).
//!
//! The key comes from the master key file named on the command line (the
//! file-backed `chat-history.master.key`), read as it is and never changed,
//! and the history key is derived from it as every opener derives it
//! ([`ah_local_db::history::fts_store::history_database_key`]). Neither key is
//! printed or logged. The copy itself is
//! [`ah_local_db::history::backup_history_database`]: `VACUUM INTO` on a
//! read-only keyed connection, safe while the hub writes.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Args;

/// Arguments of `ah server backup-history-database`.
#[derive(Args, Debug, Clone)]
pub struct BackupHistoryDatabaseArgs {
    /// The `history.sqlite` to copy. Required: a backup never guesses which
    /// database it copies.
    #[arg(long, value_name = "PATH")]
    pub db_path: PathBuf,
    /// The chat history master key file of the installation that owns the
    /// database (`chat-history.master.key`: 32 raw bytes or 64 hex
    /// characters). Read only; never created or changed.
    #[arg(long, value_name = "PATH")]
    pub key_file: PathBuf,
    /// Where to write the copy. Must not exist.
    #[arg(long, value_name = "PATH")]
    pub output: PathBuf,
}

impl BackupHistoryDatabaseArgs {
    /// Write the copy.
    #[allow(clippy::disallowed_methods)] // user-facing result (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        let master_key = ah_local_db::read_master_key_file(&self.key_file)
            .context("loading the chat history master key")?;
        let key = ah_local_db::history::fts_store::history_database_key(&master_key);
        drop(master_key);
        let backup =
            ah_local_db::history::backup_history_database(&self.db_path, &self.output, &key)
                .await
                .with_context(|| format!("backing up {}", self.db_path.display()))?;
        println!(
            "wrote {} ({} bytes, {} schema objects; encrypted under the history key)",
            backup.output.display(),
            backup.bytes,
            backup.schema_objects
        );
        Ok(())
    }
}
