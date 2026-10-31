// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The page-encrypted screen-activity index (SDS16, Layer 3; SAA-AREQ7).
//!
//! After unlock the daemon ingests sealed chunks into this index, which reuses
//! the **page-level SQLCipher encryption** of the SDS3 history store
//! (`ah_local_db::sqlcipher`): every page — the entries, the FTS5 shadow
//! tables and the WAL — is encrypted under the archive's page-encryption key
//! (recovered by [`crate::Archive::unlock`]). It is a **separate database per
//! archive**; it is not the SDS3 live-daemon store and is not wired into that
//! deferred seam.
//!
//! Search is full-text (FTS5) over the application name, window title, URL and
//! text. Masking and budgets are the daemon's job on the way out (SDS17); the
//! index itself returns whole entries.

use ah_vault_crypto::SymmetricKey;
use chrono::{DateTime, Utc};
use sqlx::any::{AnyConnectOptions, AnyPoolOptions};
use sqlx::{AnyPool, Executor as _, Row as _};
use std::path::Path;
use std::str::FromStr as _;
use std::sync::Arc;

use crate::entry::ScreenEntry;
use crate::error::{ArchiveError, Result};

/// The zstd level for stored entry payloads.
const ZSTD_LEVEL: i32 = 3;
/// Decompression-bomb guard for a stored payload.
const MAX_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// The schema, created on open. Every statement is idempotent.
const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS archive_meta (
        key   TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS entries (
        seq          INTEGER PRIMARY KEY,
        entry_id     TEXT NOT NULL UNIQUE,
        chunk_seq    INTEGER NOT NULL,
        captured_at  TEXT NOT NULL,
        app_id       TEXT,
        app_name     TEXT NOT NULL,
        window_title TEXT,
        url          TEXT,
        text         TEXT NOT NULL,
        text_source  TEXT NOT NULL,
        session      TEXT,
        byte_size    INTEGER NOT NULL,
        payload      BLOB NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_entries_chunk ON entries (chunk_seq)",
    "CREATE INDEX IF NOT EXISTS idx_entries_captured ON entries (captured_at)",
    // A standalone FTS5 table (not external-content): deletes are a plain
    // `DELETE ... WHERE rowid = ?`, which retention needs, and the duplicated
    // content lives inside the page encryption.
    "CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
        app_name, window_title, url, text,
        tokenize = 'unicode61 remove_diacritics 2'
    )",
];

/// A retention limit: keep at most `max_age` old and `max_total_bytes` large
/// (either, both or neither). `None` means that dimension is unbounded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Delete chunks whose latest entry is older than this.
    pub max_age: Option<chrono::Duration>,
    /// Delete the oldest chunks until the total on-disk chunk size is within
    /// this budget.
    pub max_total_bytes: Option<u64>,
}

/// A screen-activity search over the index (SDS17): an optional FTS5 text
/// match narrowed by application, window, URL, session and time.
///
/// Every filter is independent and `None` means "do not narrow on this
/// dimension". The application, window and URL filters are case-insensitive
/// substring matches; the session is an exact match; the time range is
/// half-open inclusive on both ends.
#[derive(Debug, Clone, Default)]
pub struct ScreenActivityQuery {
    /// The FTS5 match expression (words, `"phrases"`, `prefix*`); `None` lists
    /// recent entries without a text match.
    pub text: Option<String>,
    /// Only entries whose application name or id contains this text.
    pub app: Option<String>,
    /// Only entries whose window title contains this text.
    pub window: Option<String>,
    /// Only entries whose URL contains this text.
    pub url: Option<String>,
    /// Only entries of this agent session (exact match).
    pub session: Option<String>,
    /// Only entries captured at or after this instant.
    pub after: Option<DateTime<Utc>>,
    /// Only entries captured at or before this instant.
    pub before: Option<DateTime<Utc>>,
    /// At most this many entries (clamped to at least one).
    pub limit: usize,
}

/// The page-encrypted index of one archive.
#[derive(Clone)]
pub struct ScreenActivityIndex {
    pool: AnyPool,
}

impl std::fmt::Debug for ScreenActivityIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenActivityIndex").finish_non_exhaustive()
    }
}

impl ScreenActivityIndex {
    /// Open (creating if absent) the index at `path`, keyed with `key` (the
    /// archive's page-encryption key, recovered on unlock). Mirrors the SDS3
    /// history store's keyed `AnyPool`: the key is applied in `after_connect`
    /// and the open fails closed if the engine is not SQLCipher or the key is
    /// wrong.
    pub async fn open(path: &Path, key: SymmetricKey) -> Result<Self> {
        sqlx::any::install_default_drivers();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let url = ah_local_db::connection::sqlite_url_from_path(path)
            .map_err(|e| ArchiveError::Index(e.to_string()))?;
        let options = AnyConnectOptions::from_str(&url)
            .map_err(|e| ArchiveError::Index(format!("invalid index URL: {e}")))?;
        let options = ah_local_db::sqlcipher::keyed_any_connect_options(options);
        let hook_key = Arc::new(key);
        let pool = AnyPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .after_connect(move |conn, _meta| {
                let hook_key = hook_key.clone();
                Box::pin(async move {
                    ah_local_db::sqlcipher::key_connection(conn, &hook_key).await?;
                    for (name, statement) in
                        ah_local_db::connection::SQLITE_RUNTIME_CONNECTION_PRAGMAS
                    {
                        conn.execute(statement).await.map_err(|e| {
                            sqlx::Error::Protocol(format!("configure index runtime {name}: {e}"))
                        })?;
                    }
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .map_err(|e| ArchiveError::Index(format!("open index.sqlite: {e}")))?;
        let store = Self { pool };
        store.ensure_schema().await?;
        Ok(store)
    }

    async fn ensure_schema(&self) -> Result<()> {
        for statement in SCHEMA {
            self.pool.execute(*statement).await?;
        }
        Ok(())
    }

    /// Insert one entry that came from chunk `chunk_seq`. Idempotent on
    /// `entry_id`: a re-ingest of the same entry is a no-op.
    pub async fn insert_entry(&self, entry: &ScreenEntry, chunk_seq: u64) -> Result<bool> {
        let payload = zstd_pack(&serde_json::to_vec(entry)?)?;
        let byte_size = payload.len() as i64;
        let text_source =
            serde_json::to_value(entry.text_source)?.as_str().unwrap_or("none").to_string();

        let mut tx = self.pool.begin().await?;
        // A row already present (by entry_id) is left untouched.
        if sqlx::query("SELECT 1 FROM entries WHERE entry_id = ?")
            .bind(&entry.entry_id)
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
        {
            tx.commit().await?;
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO entries (entry_id, chunk_seq, captured_at, app_id, app_name, \
             window_title, url, text, text_source, session, byte_size, payload) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&entry.entry_id)
        .bind(chunk_seq as i64)
        .bind(entry.captured_at.to_rfc3339())
        .bind(&entry.app_id)
        .bind(&entry.app_name)
        .bind(&entry.window_title)
        .bind(&entry.url)
        .bind(&entry.text)
        .bind(&text_source)
        .bind(&entry.session)
        .bind(byte_size)
        .bind(&payload)
        .execute(&mut *tx)
        .await?;
        let seq: i64 = sqlx::query("SELECT seq FROM entries WHERE entry_id = ?")
            .bind(&entry.entry_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get("seq")?;
        sqlx::query(
            "INSERT INTO entries_fts (rowid, app_name, window_title, url, text) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(seq)
        .bind(&entry.app_name)
        .bind(entry.window_title.clone().unwrap_or_default())
        .bind(entry.url.clone().unwrap_or_default())
        .bind(&entry.text)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// How many entries are indexed.
    pub async fn entry_count(&self) -> Result<u64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM entries").fetch_one(&self.pool).await?;
        Ok(u64::try_from(row.try_get::<i64, _>("n")?).unwrap_or_default())
    }

    /// The entries whose indexed text matches the FTS5 `query`, newest first.
    pub async fn search(&self, query: &str) -> Result<Vec<ScreenEntry>> {
        let rows = sqlx::query(
            "SELECT e.payload AS payload FROM entries_fts f \
             JOIN entries e ON e.seq = f.rowid \
             WHERE entries_fts MATCH ? \
             ORDER BY e.captured_at DESC, e.seq DESC",
        )
        .bind(query)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ArchiveError::Index(format!("index refused the query: {e}")))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(decode_payload(&row.try_get::<Vec<u8>, _>("payload")?)?);
        }
        Ok(out)
    }

    /// Search the index with `query`, the way the SDS17 delivery surfaces do:
    /// an optional FTS5 text match, narrowed by application, window title, URL,
    /// session and capture-time range, newest first and capped by the query's
    /// limit.
    ///
    /// The text match is the same FTS5 grammar as [`Self::search`]; the other
    /// filters are applied in SQL (a substring match on the stored columns, an
    /// exact match on the session, a half-open range on the capture time) so
    /// the daemon never materialises entries it then discards. Masking and
    /// image gating are the daemon's job on the way out (SDS17); this returns
    /// whole entries.
    pub async fn query(&self, query: &ScreenActivityQuery) -> Result<Vec<ScreenEntry>> {
        // The entry rows, joined to the FTS shadow table only when there is a
        // text match, so an empty query lists recent entries without one.
        let mut sql = String::from("SELECT e.payload AS payload FROM entries e");
        if query.text.is_some() {
            sql.push_str(" JOIN entries_fts f ON e.seq = f.rowid");
        }
        sql.push_str(" WHERE 1 = 1");
        if query.text.is_some() {
            sql.push_str(" AND entries_fts MATCH ?");
        }
        // A case-insensitive substring match, with LIKE wildcards escaped so a
        // caller's `%` or `_` is a literal character.
        if query.app.is_some() {
            sql.push_str(
                " AND (LOWER(COALESCE(e.app_name, '')) LIKE ? ESCAPE '\\' \
                 OR LOWER(COALESCE(e.app_id, '')) LIKE ? ESCAPE '\\')",
            );
        }
        if query.window.is_some() {
            sql.push_str(" AND LOWER(COALESCE(e.window_title, '')) LIKE ? ESCAPE '\\'");
        }
        if query.url.is_some() {
            sql.push_str(" AND LOWER(COALESCE(e.url, '')) LIKE ? ESCAPE '\\'");
        }
        if query.session.is_some() {
            sql.push_str(" AND e.session = ?");
        }
        if query.after.is_some() {
            sql.push_str(" AND e.captured_at >= ?");
        }
        if query.before.is_some() {
            sql.push_str(" AND e.captured_at <= ?");
        }
        sql.push_str(" ORDER BY e.captured_at DESC, e.seq DESC LIMIT ?");

        let mut statement = sqlx::query(&sql);
        if let Some(text) = &query.text {
            statement = statement.bind(text.clone());
        }
        if let Some(app) = &query.app {
            let like = like_contains(app);
            statement = statement.bind(like.clone()).bind(like);
        }
        if let Some(window) = &query.window {
            statement = statement.bind(like_contains(window));
        }
        if let Some(url) = &query.url {
            statement = statement.bind(like_contains(url));
        }
        if let Some(session) = &query.session {
            statement = statement.bind(session.clone());
        }
        if let Some(after) = query.after {
            statement = statement.bind(after.to_rfc3339());
        }
        if let Some(before) = query.before {
            statement = statement.bind(before.to_rfc3339());
        }
        statement = statement.bind(query.limit.max(1) as i64);

        let rows = statement
            .fetch_all(&self.pool)
            .await
            .map_err(|e| ArchiveError::Index(format!("index refused the query: {e}")))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(decode_payload(&row.try_get::<Vec<u8>, _>("payload")?)?);
        }
        Ok(out)
    }

    /// Delete every indexed entry that came from one of `chunk_seqs`, and its
    /// FTS rows. Returns the number of entries removed.
    pub async fn delete_by_chunk_seqs(&self, chunk_seqs: &[u64]) -> Result<usize> {
        if chunk_seqs.is_empty() {
            return Ok(0);
        }
        let mut removed = 0usize;
        let mut tx = self.pool.begin().await?;
        for &chunk_seq in chunk_seqs {
            let seqs: Vec<i64> = sqlx::query("SELECT seq FROM entries WHERE chunk_seq = ?")
                .bind(chunk_seq as i64)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|row| row.try_get::<i64, _>("seq"))
                .collect::<std::result::Result<_, _>>()?;
            for seq in seqs {
                sqlx::query("DELETE FROM entries_fts WHERE rowid = ?")
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM entries WHERE seq = ?")
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;
                removed += 1;
            }
        }
        tx.commit().await?;
        Ok(removed)
    }

    /// Read a cursor value from the meta table.
    pub async fn meta_get(&self, key: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM archive_meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(match row {
            Some(row) => Some(row.try_get("value")?),
            None => None,
        })
    }

    /// Write a cursor value to the meta table.
    pub async fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO archive_meta (key, value) VALUES (?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The capture times of the indexed entries of `chunk_seq`, for tests.
    pub async fn captured_times(&self, chunk_seq: u64) -> Result<Vec<DateTime<Utc>>> {
        let rows = sqlx::query("SELECT captured_at FROM entries WHERE chunk_seq = ?")
            .bind(chunk_seq as i64)
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: String = row.try_get("captured_at")?;
            out.push(
                DateTime::parse_from_rfc3339(&raw)
                    .map_err(|e| ArchiveError::Index(e.to_string()))?
                    .with_timezone(&Utc),
            );
        }
        Ok(out)
    }
}

/// A LIKE pattern matching any row whose column contains `needle`, lower-cased
/// and with the LIKE metacharacters (`%`, `_`, `\`) escaped so they match
/// literally under `ESCAPE '\'`.
fn like_contains(needle: &str) -> String {
    let mut escaped = String::with_capacity(needle.len() + 2);
    escaped.push('%');
    for ch in needle.to_lowercase().chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

/// `AHZ1`-framed zstd, matching the history store's payload framing.
fn zstd_pack(bytes: &[u8]) -> Result<Vec<u8>> {
    let frame = zstd::bulk::compress(bytes, ZSTD_LEVEL)
        .map_err(|e| ArchiveError::Index(format!("zstd compress: {e}")))?;
    let mut out = Vec::with_capacity(frame.len() + 4);
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&frame);
    Ok(out)
}

fn decode_payload(packed: &[u8]) -> Result<ScreenEntry> {
    if packed.len() < 4 {
        return Err(ArchiveError::Index("payload missing length prefix".into()));
    }
    let declared = u32::from_le_bytes([packed[0], packed[1], packed[2], packed[3]]) as usize;
    if declared > MAX_UNCOMPRESSED_BYTES {
        return Err(ArchiveError::Index(format!(
            "payload declares {declared} bytes, over the guard"
        )));
    }
    let json = zstd::bulk::decompress(&packed[4..], declared)
        .map_err(|e| ArchiveError::Index(format!("zstd decompress: {e}")))?;
    Ok(serde_json::from_slice(&json)?)
}
