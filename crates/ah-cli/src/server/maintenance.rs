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
//!    drops the legacy history tables only when `history.sqlite` holds every
//!    legacy row as it is now (FHA-M2: no legacy session, conversation or
//!    nameable sync cursor missing, none newer than its copy), all in one
//!    transaction; otherwise it refuses and prints what is missing. It opens
//!    both stores with the chat history master key (`--key-file`, or the
//!    configured key storage). It does not `VACUUM`: the file keeps its size,
//!    and SQLite reuses the freed pages.
//! 2. `ah server maintenance vacuum --db-path <daemon.sqlite>` rewrites the
//!    file without the free pages, with SQLite's temporary storage in a file
//!    (`PRAGMA temp_store = FILE`) because the bundled SQLCipher keeps it in
//!    memory otherwise, and a `VACUUM` of a 44 GB database would need 44 GB of
//!    memory. Set `SQLITE_TMPDIR` (or `TMPDIR`) to a directory on a disk with
//!    room for the database, and keep as much free space again beside it.
//!
//! Both need `--server-is-stopped`, and also probe for an exclusive lock
//! (which only catches a server that is writing at that moment), because a
//! `DROP` or `VACUUM` under a running server fails every write. They open
//! `daemon.sqlite` without its at-rest key, so a `daemon.sqlite` that is
//! encrypted at rest is refused with SQLite's "file is not a database".

use std::path::{Path, PathBuf};

use ah_local_db::chat_history::EncryptedChatHistoryStore;
use ah_local_db::history::migration::{
    LegacyHistoryDrop, drop_legacy_history_tables_after_parity, vacuum_database,
};
use ah_local_db::history::{
    EncryptedHistoryStore, Fts5HistoryStore, history_database_key, history_database_path_beside,
};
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
    /// migration copied into `history.sqlite`, only if `history.sqlite`
    /// holds every legacy row. Does not shrink the file. The server must be
    /// stopped.
    #[command(name = "drop-legacy-history")]
    DropLegacyHistory(DropLegacyHistoryArgs),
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

/// Arguments of `drop-legacy-history`.
#[derive(Args, Debug, Clone)]
pub struct DropLegacyHistoryArgs {
    #[command(flatten)]
    pub target: MaintenanceTarget,
    /// The chat history master key file of the installation that owns the
    /// database (`chat-history.master.key`: 32 raw bytes or 64 hex
    /// characters), read only. Without it the key comes from the configured
    /// `[history] key-storage`. The parity check needs it to open
    /// `history.sqlite` and to name the legacy sync cursors.
    #[arg(long, value_name = "PATH")]
    pub key_file: Option<PathBuf>,
}

impl MaintenanceArgs {
    /// Run the step.
    #[allow(clippy::disallowed_methods)] // user-facing results (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        match self.command {
            MaintenanceCommands::DropLegacyHistory(args) => drop_legacy_history(args).await?,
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

/// `drop-legacy-history`: open `daemon.sqlite`'s legacy store and the
/// `history.sqlite` beside it, and drop the legacy tables only if the latter
/// holds every legacy row ([`drop_legacy_history_tables_after_parity`]).
#[allow(clippy::disallowed_methods)] // user-facing results (specs/Logging-Guidelines.md)
async fn drop_legacy_history(args: DropLegacyHistoryArgs) -> Result<()> {
    let target = &args.target;
    require_stopped(target)?;
    // The legacy rows are the only copy of the history that has not reached
    // history.sqlite; without that file there is nothing to compare with,
    // and opening it would create an empty one.
    let history_path = history_database_path_beside(&target.db_path);
    if !history_path.is_file() {
        bail!(
            "{} has no history.sqlite beside it ({}): start the server and let the SDS3 \
             migration copy the history before dropping the legacy tables",
            target.db_path.display(),
            history_path.display()
        );
    }
    let master_key = match &args.key_file {
        Some(path) => ah_local_db::read_master_key_file(path)
            .context("loading the chat history master key")?,
        None => {
            let keys = crate::chat_history_cmd::history_key_source();
            tokio::task::spawn_blocking(move || keys.load_master_key())
                .await
                .context("loading the chat history master key")?
                .context("loading the chat history master key")?
        }
    };
    let db = open_unused(&target.db_path).await?;
    let legacy = EncryptedHistoryStore::new(
        EncryptedChatHistoryStore::open_with_master_key(db.pool().clone(), master_key.clone())
            .await
            .context("opening the legacy chat history of daemon.sqlite")?,
    );
    let history = Fts5HistoryStore::open(&history_path, history_database_key(&master_key))
        .await
        .with_context(|| format!("opening {}", history_path.display()))?;
    drop(master_key);
    match drop_legacy_history_tables_after_parity(&legacy, &history)
        .await
        .context("dropping the legacy history tables")?
    {
        LegacyHistoryDrop::Dropped(report) => println!(
            "dropped the legacy history tables of {} ({report}); the file keeps its size \
             until `ah server maintenance vacuum`",
            target.db_path.display()
        ),
        LegacyHistoryDrop::Refused(report) => bail!(
            "refusing to drop the legacy history tables of {}: {} does not hold every legacy \
             row ({report}). A missing row is copied when the SDS3 migration runs again \
             (remove {}.sds3-migrated and start the server); a stale one (updated in \
             daemon.sqlite after it was copied) is not",
            target.db_path.display(),
            history_path.display(),
            history_path.display()
        ),
    }
    Ok(())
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
