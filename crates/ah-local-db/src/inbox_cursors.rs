// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox cursors' rows (`specs/REST-Service/API.md` § "Inbox cursors";
//! FES-AREQ11, milestone FES-M13; migration `20261127004100_inbox_cursors`).
//!
//! A cursor is one user's walk through the inbox: the item it is on, the
//! items it visited and where the walk's current lap begins. This module only
//! keeps the rows; the walk's rules live with the REST server
//! (`ah_rest_server::inbox_cursors`), which reads a row, computes the move
//! and writes it back with [`InboxCursorStore::compare_and_swap`]. Two devices
//! pressing Next at once therefore both apply, one after the other: the
//! second's swap fails on the version the first wrote, and it reads again.
//!
//! The rows are the local daemon's and a single-user server's only. On
//! hosted PostgreSQL the table is unserved (`UNSERVED_TENANT_TABLES` in
//! `crates/ah-migrate/src/lib.rs`), and the routes answer 404 there.

use sqlx::{AnyConnection, Row};

use crate::dialect::portable_conn;

/// Which cursor: its owner and its name. `owner_user_id` is the caller's
/// user id, or `""` for a single-user server's operator who names none.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InboxCursorKey {
    pub org_id: String,
    pub owner_user_id: String,
    pub name: String,
}

/// A cursor's stored state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InboxCursorRecord {
    /// The item the cursor is on, `None` when it is on none.
    pub item_id: Option<String>,
    /// The visited stack, oldest first.
    pub visited: Vec<String>,
    /// The index in `visited` where the walk's current lap begins.
    pub lap_start: usize,
    /// How many moves the cursor has made; `0` for a cursor never moved
    /// (and never stored).
    pub version: u64,
}

/// The rows of `inbox_cursors`.
pub struct InboxCursorStore;

impl InboxCursorStore {
    /// The cursor `key`, or `None` when it was never moved.
    pub async fn get(
        conn: &mut AnyConnection,
        key: &InboxCursorKey,
    ) -> crate::Result<Option<InboxCursorRecord>> {
        let sql = portable_conn(
            conn,
            "SELECT item_id, visited, lap_start, version FROM inbox_cursors \
             WHERE org_id = ? AND owner_user_id = ? AND name = ?",
        );
        let row = sqlx::query(&sql)
            .bind(&key.org_id)
            .bind(&key.owner_user_id)
            .bind(&key.name)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let visited: String = row.try_get("visited")?;
        let lap_start: i64 = row.try_get("lap_start")?;
        let version: i64 = row.try_get("version")?;
        Ok(Some(InboxCursorRecord {
            item_id: row.try_get("item_id")?,
            visited: serde_json::from_str(&visited)?,
            lap_start: usize::try_from(lap_start).map_err(|_| {
                crate::Error::generic(format!("inbox cursor {}: negative lap_start", key.name))
            })?,
            version: u64::try_from(version).map_err(|_| {
                crate::Error::generic(format!("inbox cursor {}: negative version", key.name))
            })?,
        }))
    }

    /// Write `next` as the cursor `key`'s state if its stored version is still
    /// `expected_version` (`0`: no row yet). Returns whether it was written:
    /// `false` means another move came first, and the caller reads again.
    /// `next.version` is written as given; the caller makes it larger.
    pub async fn compare_and_swap(
        conn: &mut AnyConnection,
        key: &InboxCursorKey,
        expected_version: u64,
        next: &InboxCursorRecord,
    ) -> crate::Result<bool> {
        let visited = serde_json::to_string(&next.visited)?;
        let lap_start = i64::try_from(next.lap_start)
            .map_err(|_| crate::Error::generic("inbox cursor: lap_start out of range"))?;
        let version = i64::try_from(next.version)
            .map_err(|_| crate::Error::generic("inbox cursor: version out of range"))?;
        let expected = i64::try_from(expected_version)
            .map_err(|_| crate::Error::generic("inbox cursor: version out of range"))?;
        let now_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(i64::MAX);
        let written = if expected_version == 0 {
            // The first move creates the row; a concurrent first move that
            // created it already makes this one insert nothing.
            let sql = portable_conn(
                conn,
                "INSERT INTO inbox_cursors \
                 (org_id, owner_user_id, name, item_id, visited, lap_start, version, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, owner_user_id, name) DO NOTHING",
            );
            sqlx::query(&sql)
                .bind(&key.org_id)
                .bind(&key.owner_user_id)
                .bind(&key.name)
                .bind(&next.item_id)
                .bind(visited)
                .bind(lap_start)
                .bind(version)
                .bind(now_ms)
                .execute(&mut *conn)
                .await?
                .rows_affected()
        } else {
            let sql = portable_conn(
                conn,
                "UPDATE inbox_cursors \
                 SET item_id = ?, visited = ?, lap_start = ?, version = ?, updated_at = ? \
                 WHERE org_id = ? AND owner_user_id = ? AND name = ? AND version = ?",
            );
            sqlx::query(&sql)
                .bind(&next.item_id)
                .bind(visited)
                .bind(lap_start)
                .bind(version)
                .bind(now_ms)
                .bind(&key.org_id)
                .bind(&key.owner_user_id)
                .bind(&key.name)
                .bind(expected)
                .execute(&mut *conn)
                .await?
                .rows_affected()
        };
        Ok(written == 1)
    }
}
