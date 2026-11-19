// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The throttle state one browser profile shares between `ah chat-history
//! backfill` and the account limits browser collector
//! (`specs/Account-Limits-Dashboard.md` § Collectors, "Rank 4: browser
//! pages", "One throttle state per profile, shared with the chat-history
//! backfill"; milestone AL13 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Both jobs drive the same Agent Harbor browser profiles against the same
//! sites. The backfill records each throttle stop in
//! `chat_backfill_cursors.throttled_until` for `(provider, profile_name)`
//! ([`super::BackfillSweepState`]); the browser collector reads that window
//! before it loads a page and, when the provider throttles it, extends the
//! window so the next sweep waits too. [`BrowserProfileThrottle`] is the
//! collector's accessor: it touches `throttled_until` only, never the cursor
//! columns, `last_outcome` or `deferred_count` (writing through
//! `record_backfill_sweep_outcome` would replace the last two), and it needs
//! no chat-history key, because these columns are not encrypted.
//!
//! Migration `20261117000100_chat_history_sync_state_tenancy` (FSA12)
//! creates `chat_backfill_cursors` on every daemon database. Before it, the
//! chat-history store created the table with idempotent statements when it
//! first opened, so the table was absent on a daemon that never ran chat
//! history; a store opened over an unmigrated pool still does. Both the
//! store ([`super::EncryptedChatHistoryStore::ensure_schema`]) and this
//! accessor create it through one function, [`ensure_backfill_cursor_schema`],
//! so the table has the same columns whichever creates it. A read of a
//! database without the table creates nothing and finds no throttle.
//!
//! The store is SQLite (the daemon database), like the rest of the
//! chat-history tables. Each row is tenant zero's one member's (FSA12,
//! [`super::HistoryScope`]): every statement here names that tenant and
//! member, the only ones a SQLite database holds.

use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::{AnyPool, Row as _};

use super::{BindHistoryScope as _, HistoryScope};

/// The key-free schema of `chat_backfill_cursors`: the table, then the
/// columns later milestones added (HBR3's sweep outcome, HBR7's status
/// columns). Idempotent: an `ALTER TABLE` that finds its column already
/// present fails and is ignored, as the store has always done.
pub async fn ensure_backfill_cursor_schema(pool: &AnyPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS chat_backfill_cursors (
            provider                      TEXT NOT NULL,
            profile_name                  TEXT NOT NULL,
            high_watermark_conv_id        TEXT,
            oldest_backfilled_conv_id     TEXT,
            backfill_complete             INTEGER NOT NULL DEFAULT 0,
            total_synced_conversations    INTEGER NOT NULL DEFAULT 0,
            consecutive_failures          INTEGER NOT NULL DEFAULT 0,
            last_error                    TEXT,
            last_sync_started_at          TEXT,
            last_sync_completed_at        TEXT,
            next_eligible_sync_at         TEXT,
            PRIMARY KEY (provider, profile_name)
        )
        "#,
    )
    .execute(pool)
    .await?;
    for alter in BACKFILL_CURSOR_ALTERS.iter().chain(super::status::STATUS_COLUMN_ALTERS.iter()) {
        let _ = sqlx::query(alter).execute(pool).await;
    }
    // FSA12: the tenant and the owner, after every earlier column, as
    // migration `20261117000100_chat_history_sync_state_tenancy` adds them.
    for alter in super::scope::owner_column_alters("chat_backfill_cursors") {
        let _ = sqlx::query(&alter).execute(pool).await;
    }
    Ok(())
}

/// The last sweep's outcome (`BackfillSweepState`, HBR3), added to
/// `chat_backfill_cursors` after the table first shipped.
const BACKFILL_CURSOR_ALTERS: [&str; 3] = [
    "ALTER TABLE chat_backfill_cursors ADD COLUMN throttled_until TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN last_outcome TEXT",
    "ALTER TABLE chat_backfill_cursors ADD COLUMN deferred_count INTEGER NOT NULL DEFAULT 0",
];

/// The shared throttle window of `(provider, profile_name)` pairs (module
/// docs). The provider names are the backfill's (`claude`, `chatgpt`,
/// `grok`); `cursor`, which has no backfill, uses its own.
#[derive(Debug, Clone)]
pub struct BrowserProfileThrottle<'a> {
    pool: &'a AnyPool,
    /// Tenant zero's one member: the only scope of a SQLite daemon database.
    scope: HistoryScope,
}

impl<'a> BrowserProfileThrottle<'a> {
    /// The accessor over the daemon database `pool`, for the daemon's one
    /// user (tenant zero's one member).
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            scope: HistoryScope::single_user(),
        }
    }

    /// The throttle window of `(provider, profile_name)` as stored, whether
    /// or not it is still open; `None` when no row, no window or no table
    /// exists. A stored value that is not an RFC 3339 time is no window, as
    /// the backfill reads it (`open_throttle_window` in `ah-cli`).
    pub async fn throttled_until(
        &self,
        provider: &str,
        profile_name: &str,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
        if !self.table_exists().await? {
            return Ok(None);
        }
        Ok(self.stored(provider, profile_name).await?.and_then(|raw| parse_time(&raw)))
    }

    /// Extend the window of `(provider, profile_name)` to `until`, unless the
    /// stored window already ends later, creating the table and the row as
    /// needed. Only `throttled_until` is written. Returns the window now
    /// stored.
    ///
    /// The comparison and the write are one compare-and-set on the value
    /// read, retried when a backfill sweep wrote the row in between, so a
    /// later window written concurrently is never shortened.
    pub async fn extend(
        &self,
        provider: &str,
        profile_name: &str,
        until: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, sqlx::Error> {
        ensure_backfill_cursor_schema(self.pool).await?;
        let wanted = until.to_rfc3339_opts(SecondsFormat::Secs, true);
        for _ in 0..8 {
            let stored = self.stored_row(provider, profile_name).await?;
            match stored {
                None => {
                    // No row yet: insert one holding only the window. A
                    // concurrent insert makes this a no-op, and the loop
                    // reads the row it made.
                    let inserted = sqlx::query(
                        "INSERT INTO chat_backfill_cursors (provider, profile_name, \
                         throttled_until, org_id, owner_user_id) VALUES (?, ?, ?, ?, ?) \
                         ON CONFLICT(provider, profile_name) DO NOTHING",
                    )
                    .bind(provider)
                    .bind(profile_name)
                    .bind(&wanted)
                    .bind_scope(&self.scope)
                    .execute(self.pool)
                    .await?;
                    if inserted.rows_affected() == 1 {
                        return Ok(parse_time(&wanted).unwrap_or(until));
                    }
                }
                Some(current) => {
                    if let Some(later) =
                        current.as_deref().and_then(parse_time).filter(|at| *at >= until)
                    {
                        return Ok(later);
                    }
                    // Compare-and-set on the value read (`IS` matches NULL).
                    let updated = sqlx::query(
                        "UPDATE chat_backfill_cursors SET throttled_until = ? \
                         WHERE provider = ? AND profile_name = ? AND throttled_until IS ? \
                         AND org_id = ? AND owner_user_id = ?",
                    )
                    .bind(&wanted)
                    .bind(provider)
                    .bind(profile_name)
                    .bind(current.as_deref())
                    .bind_scope(&self.scope)
                    .execute(self.pool)
                    .await?;
                    if updated.rows_affected() == 1 {
                        return Ok(parse_time(&wanted).unwrap_or(until));
                    }
                }
            }
        }
        Err(sqlx::Error::Protocol(
            "the profile throttle row kept changing; the window was not extended".to_string(),
        ))
    }

    async fn table_exists(&self) -> Result<bool, sqlx::Error> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS n FROM sqlite_master \
             WHERE type = 'table' AND name = 'chat_backfill_cursors'",
        )
        .fetch_one(self.pool)
        .await?;
        Ok(row.try_get::<i64, _>("n")? > 0)
    }

    /// The stored `throttled_until` of the pair: `None` when there is no row
    /// or no value.
    async fn stored(
        &self,
        provider: &str,
        profile_name: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        Ok(self.stored_row(provider, profile_name).await?.flatten())
    }

    /// `None` when there is no row; `Some(None)` for a row without a window.
    async fn stored_row(
        &self,
        provider: &str,
        profile_name: &str,
    ) -> Result<Option<Option<String>>, sqlx::Error> {
        let row = sqlx::query(
            "SELECT throttled_until FROM chat_backfill_cursors \
             WHERE provider = ? AND profile_name = ? AND org_id = ? AND owner_user_id = ?",
        )
        .bind(provider)
        .bind(profile_name)
        .bind_scope(&self.scope)
        .fetch_optional(self.pool)
        .await?;
        row.map(|row| row.try_get::<Option<String>, _>("throttled_until")).transpose()
    }
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw).ok().map(|at| at.with_timezone(&Utc))
}
