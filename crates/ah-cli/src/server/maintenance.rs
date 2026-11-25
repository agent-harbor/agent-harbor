// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server maintenance`: offline maintenance of `daemon.sqlite`, the steps
//! the server never does while it runs.
//!
//! The SDS3 migration copies the legacy chat history into `history.sqlite`
//! and leaves the legacy tables in `daemon.sqlite` (`specs/Encrypted-Chat-History-Database.md`
//! § "Page-level encryption of the history database (SDS2, SDS3)", "The
//! cutover"). Reclaiming their space is an operator's decision, taken while
//! the server is stopped:
//!
//! 1. `ah server maintenance drop-legacy-history --db-path <daemon.sqlite>`
//!    drops the legacy history tables, one statement each. It does not
//!    `VACUUM`: the file keeps its size, and SQLite reuses the freed pages.
//! 2. `ah server maintenance vacuum --db-path <daemon.sqlite>` rewrites the
//!    file without the free pages, with SQLite's temporary storage in a file
//!    (`PRAGMA temp_store = FILE`) because the bundled SQLCipher keeps it in
//!    memory otherwise, and a `VACUUM` of a 44 GB database would need 44 GB of
//!    memory. Set `SQLITE_TMPDIR` (or `TMPDIR`) to a directory on a disk with
//!    room for the database, and keep as much free space again beside it.
//!
//! Both need `--server-is-stopped`, and also probe for an exclusive lock
//! (which only catches a server that is writing at that moment), because a
//! `DROP` or `VACUUM` under a running server fails every write. The drop
//! also refuses until the migration has recorded a completed copy. They open
//! the file without a key, so a `daemon.sqlite` that is encrypted at rest is
//! refused with SQLite's "file is not a database".

use std::path::{Path, PathBuf};

use ah_local_db::history::migration::{drop_legacy_history_tables_only, vacuum_database};
use ah_local_db::history::migration_recorded_beside;
use ah_local_db::{Database, PoolConfig};
use anyhow::{Context as _, Result, bail};
use clap::{Args, Subcommand};
use sqlx::Executor as _;

/// Arguments of `ah server maintenance`.
#[derive(Args, Debug, Clone)]
pub struct MaintenanceArgs {
    #[command(subcommand)]
    pub command: MaintenanceCommands,
}

/// The maintenance steps.
#[derive(Subcommand, Debug, Clone)]
pub enum MaintenanceCommands {
    /// Drop the legacy chat-history tables of `daemon.sqlite` that the SDS3
    /// migration already copied into `history.sqlite`. Does not shrink the
    /// file. The server must be stopped.
    #[command(name = "drop-legacy-history")]
    DropLegacyHistory(MaintenanceTarget),
    /// `VACUUM` `daemon.sqlite` with its temporary storage in a file, to
    /// return the free pages to the file system. Needs free disk space of
    /// about the database's size (set `SQLITE_TMPDIR` to the disk that has
    /// it). The server must be stopped.
    Vacuum(MaintenanceTarget),
}

/// The database a maintenance step works on.
#[derive(Args, Debug, Clone)]
pub struct MaintenanceTarget {
    /// The `daemon.sqlite` to work on. Required: a maintenance step never
    /// guesses which database it rewrites.
    #[arg(long, value_name = "PATH")]
    pub db_path: PathBuf,
    /// Confirm that no server has this database open. A running server is
    /// not reliably detected (SQLite's own lock does not show an idle one
    /// in WAL mode), and a `DROP` or `VACUUM` under it fails every write
    /// for as long as it runs.
    #[arg(long)]
    pub server_is_stopped: bool,
}

impl MaintenanceArgs {
    /// Run the step.
    #[allow(clippy::disallowed_methods)] // user-facing results (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        match self.command {
            MaintenanceCommands::DropLegacyHistory(target) => {
                require_stopped(&target)?;
                // The legacy rows are the only copy of the history until the
                // migration has copied them: refuse before it has (the
                // `*.pre-sds3.bak` backup is the only other copy).
                if !migration_recorded_beside(&target.db_path) {
                    bail!(
                        "the SDS3 migration has not recorded a completed copy of {} (no \
                         history.sqlite.sds3-migrated beside a history.sqlite): start the server \
                         and let the migration finish before dropping the legacy tables",
                        target.db_path.display()
                    );
                }
                let db = open_unused(&target.db_path).await?;
                drop_legacy_history_tables_only(db.pool())
                    .await
                    .context("dropping the legacy history tables")?;
                println!(
                    "dropped the legacy history tables of {}; the file keeps its size until \
                     `ah server maintenance vacuum`",
                    target.db_path.display()
                );
            }
            MaintenanceCommands::Vacuum(target) => {
                require_stopped(&target)?;
                let before = file_size(&target.db_path);
                let db = open_unused(&target.db_path).await?;
                eprintln!(
                    "vacuuming {} ({before} bytes) with temp_store=FILE; SQLITE_TMPDIR={}",
                    target.db_path.display(),
                    std::env::var("SQLITE_TMPDIR")
                        .or_else(|_| std::env::var("TMPDIR"))
                        .unwrap_or_else(|_| "(unset: the system temporary directory)".to_string())
                );
                vacuum_database(db.pool()).await.context("vacuuming the database")?;
                println!(
                    "vacuumed {}: {before} -> {} bytes",
                    target.db_path.display(),
                    file_size(&target.db_path)
                );
            }
        }
        Ok(())
    }
}

fn require_stopped(target: &MaintenanceTarget) -> Result<()> {
    if !target.server_is_stopped {
        bail!(
            "stop the server that uses {} first, then pass --server-is-stopped",
            target.db_path.display()
        );
    }
    Ok(())
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |meta| meta.len())
}

/// Open `path` after checking that no other process has it: a stopped server
/// is a precondition of both steps, and a running one would fail every write
/// for as long as the step runs.
async fn open_unused(path: &Path) -> Result<Database> {
    if !path.is_file() {
        bail!("{} is not a file", path.display());
    }
    let db = Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .with_context(|| format!("opening {}", path.display()))?;
    let mut connection = db.pool().acquire().await?;
    connection.execute("PRAGMA busy_timeout = 2000").await?;
    if let Err(error) = connection.execute("BEGIN EXCLUSIVE").await {
        bail!(
            "{} is in use ({error}); stop the server that has it open, then run this again",
            path.display()
        );
    }
    connection.execute("ROLLBACK").await?;
    // The pool keeps this connection: restore the runtime busy timeout.
    connection.execute("PRAGMA busy_timeout = 60000").await?;
    drop(connection);
    Ok(db)
}
