// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The blind-index tables SDS30 retired, and how they leave `daemon.sqlite`
//! (`specs/Encrypted-Chat-History-Database.md` § "Converting an existing
//! database is a gated step", "Dropping the blind-index tables follows the
//! same rule"; SDS-AREQ13, SDS-AREQ14).
//!
//! No code creates, writes or reads [`RETIRED_BLIND_INDEX_TABLES`] any more:
//! search is served by FTS5 inside the encrypted databases. An older build
//! left them in `daemon.sqlite`, where a large one costs time to drop: SQLite
//! walks every page of a table it drops, to put the pages on the free list.
//! So opening the store drops them only while their pages total under
//! [`RETIRED_TABLES_DROP_LIMIT_BYTES`] ([`drop_at_open`]); a larger set is
//! left for `ah server maintenance drop-legacy-history`, which an operator
//! runs in a planned window with the server stopped and a backup taken, and
//! the start says so once.
//!
//! The size is measured with SQLite's `dbstat` virtual table
//! (<https://www.sqlite.org/dbstat.html>), one row per page, read under a
//! `LIMIT` of the pages still within the threshold, so measuring a large
//! table reads no more than the threshold's worth of pages.

use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::AnyPool;

use super::ChatHistoryResult;

/// The tables the blind index kept in `daemon.sqlite`: the session index's
/// and the chat history's keyed tokens, the encrypted BM25 snapshots, and the
/// adapter conversations' keyed tokens. Their indexes go with them.
pub const RETIRED_BLIND_INDEX_TABLES: &[&str] = &[
    "chat_blind_index",
    "chat_fts_snapshots",
    "history_blind_index",
];

/// The most the retired tables' pages may total for an open to drop them:
/// 64 MiB (operator decision, 2026-12-01).
pub const RETIRED_TABLES_DROP_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

/// The command that drops larger retired tables, offline.
pub const RETIRED_TABLES_DROP_COMMAND: &str =
    "ah server maintenance drop-legacy-history --db-path <daemon.sqlite>";

/// What [`drop_retired_blind_index_tables`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetiredBlindIndexTables {
    /// None of the retired tables is there.
    None,
    /// These tables were there, small, and are dropped.
    Dropped(Vec<String>),
    /// These tables are there and were left in place: their pages total at
    /// least `at_least_bytes`, which is at least the threshold (the measure
    /// stops there), or 0 when they could not be measured.
    Kept {
        /// The retired tables present.
        tables: Vec<String>,
        /// A lower bound of their pages' total size.
        at_least_bytes: u64,
    },
}

/// The retired tables present in `pool`'s main database.
async fn present(pool: &AnyPool) -> ChatHistoryResult<Vec<String>> {
    let mut found = Vec::new();
    for table in RETIRED_BLIND_INDEX_TABLES {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(*table)
        .fetch_one(pool)
        .await?;
        if count > 0 {
            found.push((*table).to_string());
        }
    }
    Ok(found)
}

/// The bytes of the pages of `tables` and their indexes, counted until they
/// reach `limit` (the result is then at least `limit`, not the full size).
async fn pages_up_to(pool: &AnyPool, tables: &[String], limit: u64) -> sqlx::Result<u64> {
    let page_size: i64 = sqlx::query_scalar("PRAGMA page_size").fetch_one(pool).await?;
    let page_size = u64::try_from(page_size).unwrap_or(4096).max(512);
    let mut total = 0u64;
    for table in tables {
        // The table and every index on it (its own b-trees, which a drop
        // frees too).
        let objects: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE tbl_name = ? AND rootpage > 0",
        )
        .bind(table)
        .fetch_all(pool)
        .await?;
        for object in objects {
            if total >= limit {
                return Ok(total);
            }
            // One page more than the remaining budget, so reaching the
            // threshold is observed.
            let budget = (limit - total).div_ceil(page_size) + 1;
            let bytes: i64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(pgsize), 0) FROM \
                 (SELECT pgsize FROM dbstat WHERE name = ? LIMIT ?)",
            )
            .bind(&object)
            .bind(i64::try_from(budget).unwrap_or(i64::MAX))
            .fetch_one(pool)
            .await?;
            total = total.saturating_add(u64::try_from(bytes).unwrap_or(0));
        }
    }
    Ok(total)
}

/// Drop the retired blind-index tables of `pool`'s SQLite database when their
/// pages total under `limit_bytes`, and report them otherwise (SDS-AREQ14:
/// no long implicit step at open). The drop is one transaction.
///
/// # Errors
///
/// The database error of the schema read or the drop. A table `dbstat`
/// cannot measure is reported as [`RetiredBlindIndexTables::Kept`] with a
/// size of 0, never dropped blind.
pub async fn drop_retired_blind_index_tables(
    pool: &AnyPool,
    limit_bytes: u64,
) -> ChatHistoryResult<RetiredBlindIndexTables> {
    let tables = present(pool).await?;
    if tables.is_empty() {
        return Ok(RetiredBlindIndexTables::None);
    }
    let size = match pages_up_to(pool, &tables, limit_bytes).await {
        Ok(size) => size,
        Err(error) => {
            tracing::warn!(%error, "could not measure the retired blind-index tables");
            return Ok(RetiredBlindIndexTables::Kept {
                tables,
                at_least_bytes: 0,
            });
        }
    };
    if size >= limit_bytes {
        return Ok(RetiredBlindIndexTables::Kept {
            tables,
            at_least_bytes: size,
        });
    }
    let mut transaction = pool.begin().await?;
    for table in &tables {
        // The name is one of the constant table names, never input.
        sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(RetiredBlindIndexTables::Dropped(tables))
}

/// Whether this process already said that the retired tables were left.
static REPORTED: AtomicBool = AtomicBool::new(false);

/// [`drop_retired_blind_index_tables`] at [`RETIRED_TABLES_DROP_LIMIT_BYTES`],
/// as an open of the chat-history store runs it. A set left in place is
/// logged once per process at INFO (not an error), naming
/// [`RETIRED_TABLES_DROP_COMMAND`] and their size; a failure is logged and
/// never fails the open.
pub(crate) async fn drop_at_open(pool: &AnyPool) -> ChatHistoryResult<()> {
    match drop_retired_blind_index_tables(pool, RETIRED_TABLES_DROP_LIMIT_BYTES).await {
        Ok(RetiredBlindIndexTables::None) => {}
        Ok(RetiredBlindIndexTables::Dropped(tables)) => {
            tracing::info!(tables = %tables.join(", "), "dropped the retired blind-index tables (SDS30)");
        }
        Ok(RetiredBlindIndexTables::Kept {
            tables,
            at_least_bytes,
        }) => {
            if !REPORTED.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    tables = %tables.join(", "),
                    at_least_mib = at_least_bytes / (1024 * 1024),
                    "the retired blind-index tables are left in daemon.sqlite: dropping them at \
                     start would walk all their pages (SDS-AREQ14); drop them offline in a \
                     planned window, with the server stopped and a backup taken: {RETIRED_TABLES_DROP_COMMAND}"
                );
            }
        }
        Err(error) => {
            tracing::warn!(%error, "could not drop the retired blind-index tables; they stay unused");
        }
    }
    Ok(())
}
