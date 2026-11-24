// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's stored **remote-proxy usage bindings**
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "A binding outlasts a hub
//! restart"; `specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`).
//! Migration `20261118000100_llm_proxy_usage_bindings`.
//!
//! A remote proxy's first usage item for a session binds the session to the
//! item's owner, which decides who may read the session's usage stream. The
//! hub serves bindings from memory (`ah_rest_server::proxy_usage`) and writes
//! each one here, so a restarted hub reloads them
//! ([`ProxyUsageBindingStore::load_since`]) instead of refusing every idle
//! session until its agent's next request: the proxy announces a capture
//! session only once.
//!
//! One row per `(org_id, ah_session_id)`. The hub has one writer of these
//! rows, which writes each binding as the hub holds it when it writes and
//! deletes the row of a session that is no longer bound, so a write simply
//! replaces the row ([`ProxyUsageBindingStore::upsert`]); no time stored here
//! decides between two writes. No usage record is stored, and no column
//! holds secret material.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::portable;

/// One stored binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyUsageBinding {
    /// The organization of the proxy's service token.
    pub org_id: String,
    /// The Agent Harbor session the binding is for.
    pub ah_session_id: String,
    /// The user who issued the device proxy token the capture session runs
    /// on; `None` for a token issued without a user.
    pub user_id: Option<String>,
    /// That token's device.
    pub device_id: String,
    /// The capture session of the proxy that posted the session's latest item.
    pub capture_session_id: String,
    /// Unix milliseconds of the owner's last item (as last written).
    pub last_item_at_ms: i64,
}

const COLUMNS: &str =
    "org_id, ah_session_id, user_id, device_id, capture_session_id, last_item_at_ms";

/// The stored bindings.
pub struct ProxyUsageBindingStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ProxyUsageBindingStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Store `binding`, replacing the session's row.
    pub async fn upsert(&self, binding: &ProxyUsageBinding) -> Result<()> {
        let sql = portable(
            self.pool,
            &format!(
                "INSERT INTO llm_proxy_usage_bindings ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, ah_session_id) DO UPDATE SET \
                   user_id = excluded.user_id, \
                   device_id = excluded.device_id, \
                   capture_session_id = excluded.capture_session_id, \
                   last_item_at_ms = excluded.last_item_at_ms"
            ),
        )
        .await?;
        sqlx::query(&sql)
            .bind(binding.org_id.as_str())
            .bind(binding.ah_session_id.as_str())
            .bind(binding.user_id.as_deref())
            .bind(binding.device_id.as_str())
            .bind(binding.capture_session_id.as_str())
            .bind(binding.last_item_at_ms)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Delete the row of `ah_session_id` in `org_id`, if there is one.
    pub async fn delete(&self, org_id: &str, ah_session_id: &str) -> Result<()> {
        let sql = portable(
            self.pool,
            "DELETE FROM llm_proxy_usage_bindings WHERE org_id = ? AND ah_session_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(org_id).bind(ah_session_id).execute(self.pool).await?;
        Ok(())
    }

    /// Every binding whose owner's last item is at or after `since_ms`,
    /// oldest first (the order a reload replays them in, so an owner's quota
    /// keeps its newest).
    pub async fn load_since(&self, since_ms: i64) -> Result<Vec<ProxyUsageBinding>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM llm_proxy_usage_bindings WHERE last_item_at_ms >= ? \
                 ORDER BY last_item_at_ms, org_id, ah_session_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(since_ms).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(ProxyUsageBinding {
                    org_id: row.try_get("org_id")?,
                    ah_session_id: row.try_get("ah_session_id")?,
                    user_id: row.try_get("user_id")?,
                    device_id: row.try_get("device_id")?,
                    capture_session_id: row.try_get("capture_session_id")?,
                    last_item_at_ms: row.try_get("last_item_at_ms")?,
                })
            })
            .collect()
    }

    /// Delete every binding whose owner's last item is before `before_ms`
    /// (past its day); the number deleted.
    pub async fn delete_before(&self, before_ms: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            "DELETE FROM llm_proxy_usage_bindings WHERE last_item_at_ms < ?",
        )
        .await?;
        let done = sqlx::query(&sql).bind(before_ms).execute(self.pool).await?;
        Ok(done.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(session: &str, user: Option<&str>, at: i64) -> ProxyUsageBinding {
        ProxyUsageBinding {
            org_id: crate::DEFAULT_TENANT_ID.to_string(),
            ah_session_id: session.to_string(),
            user_id: user.map(str::to_string),
            device_id: "d1".to_string(),
            capture_session_id: format!("cs-{at}"),
            last_item_at_ms: at,
        }
    }

    fn ids(rows: Vec<ProxyUsageBinding>) -> Vec<String> {
        rows.into_iter().map(|row| row.ah_session_id).collect()
    }

    #[tokio::test]
    async fn a_write_replaces_the_row_and_a_delete_removes_it() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let store = ProxyUsageBindingStore::new(db.pool());
        store.upsert(&binding("s1", Some("alice"), 200)).await.unwrap();
        // The hub's one writer decides; the row's time does not.
        store.upsert(&binding("s1", Some("bob"), 100)).await.unwrap();
        assert_eq!(
            store.load_since(0).await.unwrap(),
            vec![binding("s1", Some("bob"), 100)]
        );
        store.delete(crate::DEFAULT_TENANT_ID, "s1").await.unwrap();
        store.delete(crate::DEFAULT_TENANT_ID, "absent").await.unwrap();
        assert!(store.load_since(0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn load_since_skips_and_delete_before_drops_the_expired_rows() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let store = ProxyUsageBindingStore::new(db.pool());
        store.upsert(&binding("new", None, 300)).await.unwrap();
        store.upsert(&binding("old", Some("alice"), 100)).await.unwrap();
        store.upsert(&binding("mid", Some("alice"), 200)).await.unwrap();
        assert_eq!(ids(store.load_since(200).await.unwrap()), ["mid", "new"]);
        assert_eq!(store.delete_before(200).await.unwrap(), 1);
        assert_eq!(ids(store.load_since(0).await.unwrap()), ["mid", "new"]);
        assert_eq!(
            store.load_since(0).await.unwrap()[1].user_id,
            None,
            "a binding without a user round-trips"
        );
    }
}
