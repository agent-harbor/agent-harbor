// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Learned prompt-cache lifetime samples (`specs/Inbox-Prioritization.md`
//! § "Sources, in order of precedence", item 4 "Learned").
//!
//! Each row is one observed pair: the idle gap before a session-tied request
//! on a `learned` surface of the surface catalog, and whether that request
//! read the cache. The REST server's cache-warmth tracker records them as
//! captured requests arrive and fits a surface's lifetime from all of them
//! (`ah_llm_cost::fit_learned_lifetime`). Rows are keyed by the request that
//! produced them, so replaying a session's history twice records each pair
//! once. Migration `20261024000600_cache_gap_samples`.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::portable;

/// One stored sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheGapSampleRow {
    /// The session whose request produced the sample.
    pub session_id: String,
    /// When that request started, Unix milliseconds.
    pub request_at_ms: i64,
    /// The surface catalog row id (`ah_llm_cost::SurfaceId`).
    pub surface: String,
    /// The request's model, as the request named it.
    pub model: String,
    /// Seconds since the session's previous session-tied request started.
    pub gap_secs: u64,
    /// Whether the request read the cached prefix.
    pub hit: bool,
}

/// The samples of the installation's organizations.
#[derive(Debug, Clone, Copy)]
pub struct CacheGapSampleStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CacheGapSampleStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record `sample` for `org_id`. Returns whether a row was written: a
    /// sample of the same request already stored is left as it is.
    pub async fn record(&self, org_id: &str, sample: &CacheGapSampleRow) -> Result<bool> {
        let gap_secs = i64::try_from(sample.gap_secs).map_err(|_| {
            crate::Error::Generic(format!(
                "cache gap sample gap {} s does not fit the column",
                sample.gap_secs
            ))
        })?;
        let sql = portable(
            self.pool,
            "INSERT INTO cache_gap_samples \
             (org_id, session_id, request_at_ms, surface, model, gap_secs, hit) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, request_at_ms) DO NOTHING",
        )
        .await?;
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(sample.session_id.as_str())
            .bind(sample.request_at_ms)
            .bind(sample.surface.as_str())
            .bind(sample.model.as_str())
            .bind(gap_secs)
            .bind(i64::from(sample.hit))
            .execute(self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// The `limit` most recent samples of `org_id`, newest first.
    pub async fn recent(&self, org_id: &str, limit: i64) -> Result<Vec<CacheGapSampleRow>> {
        let sql = portable(
            self.pool,
            "SELECT session_id, request_at_ms, surface, model, gap_secs, hit \
             FROM cache_gap_samples WHERE org_id = ? \
             ORDER BY request_at_ms DESC, session_id DESC LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(limit.max(0)).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                let gap_secs: i64 = row.try_get("gap_secs")?;
                let hit: i64 = row.try_get("hit")?;
                Ok(CacheGapSampleRow {
                    session_id: row.try_get("session_id")?,
                    request_at_ms: row.try_get("request_at_ms")?,
                    surface: row.try_get("surface")?,
                    model: row.try_get("model")?,
                    // The column's CHECK keeps it non-negative.
                    gap_secs: u64::try_from(gap_secs).unwrap_or_default(),
                    hit: hit != 0,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    fn sample(session: &str, at: i64, gap: u64, hit: bool) -> CacheGapSampleRow {
        CacheGapSampleRow {
            session_id: session.to_string(),
            request_at_ms: at,
            surface: "deepseek".to_string(),
            model: "deepseek-chat".to_string(),
            gap_secs: gap,
            hit,
        }
    }

    /// A sample is stored once per request, read back newest first, and kept
    /// apart per organization.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
    #[tokio::test]
    async fn test_cache_gap_samples_round_trip_once_per_request() {
        let db = Database::open_in_memory().await.expect("open the database");
        let store = CacheGapSampleStore::new(db.pool());
        assert!(store.record("org-a", &sample("s1", 1_000, 30, true)).await.unwrap());
        assert!(store.record("org-a", &sample("s1", 2_000, 400, false)).await.unwrap());
        // The same request again (a replayed history) writes nothing.
        assert!(!store.record("org-a", &sample("s1", 2_000, 400, false)).await.unwrap());
        assert!(store.record("org-b", &sample("s1", 3_000, 5, true)).await.unwrap());

        let read = store.recent("org-a", 10).await.unwrap();
        assert_eq!(
            read,
            vec![
                sample("s1", 2_000, 400, false),
                sample("s1", 1_000, 30, true)
            ]
        );
        assert_eq!(store.recent("org-a", 1).await.unwrap().len(), 1);
        assert_eq!(
            store.recent("org-b", 10).await.unwrap(),
            vec![sample("s1", 3_000, 5, true)]
        );
    }
}
