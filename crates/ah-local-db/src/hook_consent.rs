// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persisted per-command consent records for untrusted `[branch]` lifecycle
//! hooks (Task-Resource-Management M17; Configuration.md §"[branch] Section").
//!
//! A `branch.pre-create` / `branch.post-create` hook introduced by **repo** or
//! **repo-user** scope is untrusted arbitrary-code-execution. Before AH runs it,
//! the running user must consent. That consent is durably recorded here so the
//! **same** command text (from the **same** introducing scope and, for a branch
//! hook, the **same** repository) is not
//! re-prompted, while a **changed** command text (a different hash) no longer
//! matches any record and is therefore re-prompted — fail-closed until
//! re-consented.
//!
//! Records are keyed by `(hook_key, command_hash, introducing_scope)`, where
//! `command_hash` is the SHA-256 of the hook command text. Storing the hash
//! (not the plaintext) keeps a potentially sensitive command out of the local
//! state DB while still detecting any change.

use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now;
use crate::dialect::portable;

/// A persisted consent record for one untrusted branch hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookConsentRecord {
    /// The lifecycle hook this consent covers (`branch.pre-create` /
    /// `branch.post-create`).
    pub hook_key: String,
    /// SHA-256 (hex) of the consented command text.
    pub command_hash: String,
    /// The config scope that introduced the hook, and the real path of the
    /// repository that gives it (`repo:<path>` / `repo-user:<path>`).
    pub introducing_scope: String,
    /// RFC-3339 UTC timestamp the consent was granted.
    pub consented_at: String,
}

/// Store for per-command branch-hook consent records over a borrowed pool.
#[derive(Clone)]
pub struct HookConsentStore<'a> {
    pool: &'a AnyPool,
}

/// Hash the hook command text into the stable hex digest used as the consent
/// key. Public so the `ah config --explain-security` surface can compute the
/// same key to report whether a hook's current command text was consented.
pub fn hash_command_text(command_text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(command_text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

impl<'a> HookConsentStore<'a> {
    /// Create a new store over the given pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Whether the running user has already consented to run this exact hook
    /// command text (from this introducing scope). A changed command text
    /// hashes differently and returns `false`, forcing a re-prompt.
    pub async fn is_consented(
        &self,
        hook_key: &str,
        command_text: &str,
        introducing_scope: &str,
    ) -> Result<bool> {
        let command_hash = hash_command_text(command_text);
        let sql = portable(
            self.pool,
            "SELECT 1 FROM hook_consents \
             WHERE hook_key = ? AND command_hash = ? AND introducing_scope = ? LIMIT 1",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(hook_key)
            .bind(&command_hash)
            .bind(introducing_scope)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// Record consent for this exact hook command text + introducing scope.
    /// Idempotent: re-consenting the same command refreshes nothing beyond the
    /// existing row (the `ON CONFLICT` no-ops).
    pub async fn record_consent(
        &self,
        hook_key: &str,
        command_text: &str,
        introducing_scope: &str,
    ) -> Result<()> {
        let command_hash = hash_command_text(command_text);
        let now = db_now(self.pool).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let sql = portable(
            self.pool,
            "INSERT INTO hook_consents \
                (id, hook_key, command_hash, introducing_scope, consented_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (hook_key, command_hash, introducing_scope) DO NOTHING",
        )
        .await?;
        sqlx::query(&sql)
            .bind(&id)
            .bind(hook_key)
            .bind(&command_hash)
            .bind(introducing_scope)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Fetch the consent record for this exact hook command text + scope, if any
    /// (used by `ah config --explain-security` to report consent state).
    pub async fn get_consent(
        &self,
        hook_key: &str,
        command_text: &str,
        introducing_scope: &str,
    ) -> Result<Option<HookConsentRecord>> {
        let command_hash = hash_command_text(command_text);
        let sql = portable(
            self.pool,
            "SELECT hook_key, command_hash, introducing_scope, consented_at \
             FROM hook_consents \
             WHERE hook_key = ? AND command_hash = ? AND introducing_scope = ? LIMIT 1",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(hook_key)
            .bind(&command_hash)
            .bind(introducing_scope)
            .fetch_optional(self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(HookConsentRecord {
                hook_key: row.try_get("hook_key")?,
                command_hash: row.try_get("command_hash")?,
                introducing_scope: row.try_get("introducing_scope")?,
                consented_at: row.try_get("consented_at")?,
            })),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn consent_is_persisted_and_matched_by_exact_command() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = HookConsentStore::new(db.pool());

        // Nothing consented initially.
        assert!(!store.is_consented("branch.post-create", "touch marker", "repo").await.unwrap());

        // Record consent, then the same command is consented.
        store
            .record_consent("branch.post-create", "touch marker", "repo")
            .await
            .unwrap();
        assert!(store.is_consented("branch.post-create", "touch marker", "repo").await.unwrap());

        // A CHANGED command text (different hash) is NOT consented → re-prompt.
        assert!(!store.is_consented("branch.post-create", "touch OTHER", "repo").await.unwrap());

        // A different introducing scope is a distinct key.
        assert!(
            !store
                .is_consented("branch.post-create", "touch marker", "repo-user")
                .await
                .unwrap()
        );

        // A different hook key is a distinct key.
        assert!(!store.is_consented("branch.pre-create", "touch marker", "repo").await.unwrap());
    }

    #[tokio::test]
    async fn record_consent_is_idempotent() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let store = HookConsentStore::new(db.pool());
        store
            .record_consent("branch.post-create", "make bootstrap", "repo")
            .await
            .unwrap();
        // Re-recording the same consent must not error (ON CONFLICT DO NOTHING).
        store
            .record_consent("branch.post-create", "make bootstrap", "repo")
            .await
            .unwrap();
        let rec = store.get_consent("branch.post-create", "make bootstrap", "repo").await.unwrap();
        assert!(rec.is_some());
        assert_eq!(rec.unwrap().introducing_scope, "repo");
    }
}
