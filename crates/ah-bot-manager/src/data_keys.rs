// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-tenant DEK manager — envelope encryption over the AES-256-GCM
//! master KEK.
//!
//! Each tenant gets a fresh 32-byte **D**ata **E**ncryption **K**ey (DEK)
//! generated on demand the first time a bot is registered for that
//! tenant.  The DEK is encrypted under the server's master KEK (the
//! [`TokenCipher`] instance) and stored in `tenant_data_keys`.  Per-bot
//! secrets (Telegram tokens, Slack webhook URLs, …) are then encrypted
//! under the tenant DEK and stored in `channel_secrets`.
//!
//! This two-level scheme keeps the radius of a compromised master KEK
//! bounded: rotating the master KEK requires re-wrapping the DEKs only
//! (one row per tenant); rotating one tenant's DEK requires re-wrapping
//! that tenant's `channel_secrets` rows only, leaving other tenants
//! untouched.

use ah_local_db::dialect::portable_conn;
use ah_local_db::{Database, TenantContext};
use chrono::Utc;
use sqlx::{Any, AnyConnection, Row};

use crate::cipher::{KEY_LEN, TokenCipher, WrappedSecret};
use crate::error::{BotManagerError, BotManagerResult};

use aes_gcm::aead::{OsRng, rand_core::RngCore};

/// A write that changes nothing: on SQLite, the statement that takes the
/// database's writer for a transaction that reads the DEK before it may
/// insert one ([`TenantDataKeyManager::get_or_create_dek_in_tx`]).
const SQLITE_DEK_WRITER_LOCK: &str = "UPDATE tenant_data_keys SET org_id = org_id WHERE 1 = 0";

/// Manager for per-tenant Data Encryption Keys (DEKs).
///
/// Holds an `Arc<Database>` and an `Arc<TokenCipher>` (the master KEK).
/// Methods are tenant-scoped — every operation takes a [`TenantContext`].
pub struct TenantDataKeyManager {
    db: std::sync::Arc<Database>,
    cipher: std::sync::Arc<TokenCipher>,
    request_scoped: bool,
}

impl TenantDataKeyManager {
    /// Create a new manager wired against a database and master KEK.
    pub fn new(db: std::sync::Arc<Database>, cipher: std::sync::Arc<TokenCipher>) -> Self {
        Self {
            db,
            cipher,
            request_scoped: false,
        }
    }

    /// Create a request-side manager that establishes authenticated org
    /// context on every tenant transaction.
    pub fn for_database(db: std::sync::Arc<Database>, cipher: std::sync::Arc<TokenCipher>) -> Self {
        Self {
            db,
            cipher,
            request_scoped: true,
        }
    }

    /// Create an explicitly background-scoped manager. Background workers
    /// discover tenants from durable routing state and therefore use the
    /// separately restricted worker database role rather than request RLS.
    pub fn for_background_database(
        db: std::sync::Arc<Database>,
        cipher: std::sync::Arc<TokenCipher>,
    ) -> Self {
        Self::new(db, cipher)
    }

    async fn begin_operation(&self, org_id: &str) -> BotManagerResult<sqlx::Transaction<'_, Any>> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(org_id).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    /// Look up the DEK for `tenant`, lazily creating a fresh one if none
    /// exists yet.  The returned `Vec<u8>` is the raw 32-byte DEK.
    pub async fn get_or_create_dek(&self, tenant: &TenantContext) -> BotManagerResult<Vec<u8>> {
        let org_id = tenant.org_id().as_str();
        let mut tx = self.begin_operation(org_id).await?;
        let dek = self.get_or_create_dek_in_tx(tx.as_mut(), org_id).await?;
        tx.commit().await?;
        Ok(dek)
    }

    pub(crate) async fn get_or_create_dek_in_tx(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
    ) -> BotManagerResult<Vec<u8>> {
        // Write first: this transaction reads the DEK and may then insert
        // one, and a deferred SQLite transaction that read first fails at
        // once with SQLITE_BUSY when it must become a writer while another
        // connection holds the write lock (`crate::sqlite_writer`). Observed
        // as a 500 from `POST /api/v1/chat/matrix/install` while the
        // server's start-up tasks were writing.
        crate::sqlite_writer::take_writer(conn, SQLITE_DEK_WRITER_LOCK).await?;
        if let Some(dek) = self.fetch_dek_in_tx(conn, org_id).await? {
            return Ok(dek);
        }

        // No DEK yet — generate one and persist it wrapped under the
        // master KEK.  Use INSERT-or-IGNORE so a concurrent caller racing
        // to insert the same tenant row loses gracefully and we re-read
        // the winner's DEK.
        let mut dek = vec![0u8; KEY_LEN];
        OsRng.fill_bytes(&mut dek);
        let wrapped = self.cipher.wrap(&dek)?;
        let now = Utc::now().to_rfc3339();

        let sql = portable_conn(
            conn,
            r#"
            INSERT INTO tenant_data_keys
                (org_id, wrapped_dek_nonce, wrapped_dek_ciphertext, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(org_id) DO NOTHING
            "#,
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(&wrapped.nonce)
            .bind(&wrapped.ciphertext)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await?;

        // Re-fetch.  If a concurrent insert won the race we now read its
        // wrapper (and discard the one we generated, which never reached
        // any persistent storage).
        self.fetch_dek_in_tx(conn, org_id).await?.ok_or_else(|| {
            BotManagerError::TenantDataKey(format!(
                "DEK insert succeeded but readback returned NULL for tenant {org_id}"
            ))
        })
    }

    /// Encrypt `plaintext` under tenant's DEK.  Lazily creates the DEK if
    /// missing.
    pub async fn encrypt_for_tenant(
        &self,
        tenant: &TenantContext,
        plaintext: &[u8],
    ) -> BotManagerResult<WrappedSecret> {
        let org_id = tenant.org_id().as_str();
        let mut tx = self.begin_operation(org_id).await?;
        let wrapped = self.encrypt_for_tenant_in_tx(tx.as_mut(), org_id, plaintext).await?;
        tx.commit().await?;
        Ok(wrapped)
    }

    pub(crate) async fn encrypt_for_tenant_in_tx(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        plaintext: &[u8],
    ) -> BotManagerResult<WrappedSecret> {
        let dek = self.get_or_create_dek_in_tx(conn, org_id).await?;
        let dek_cipher = TokenCipher::from_key_bytes(&dek)?;
        dek_cipher.wrap(plaintext)
    }

    /// Decrypt `wrapped` under tenant's DEK.  Returns
    /// [`BotManagerError::AuthFailure`] if the wrapper was produced under
    /// a different DEK (which is exactly the cross-tenant isolation
    /// invariant tested in [`tenant_data_key_isolation`]).
    pub async fn decrypt_for_tenant(
        &self,
        tenant: &TenantContext,
        wrapped: &WrappedSecret,
    ) -> BotManagerResult<Vec<u8>> {
        let org_id = tenant.org_id().as_str();
        let mut tx = self.begin_operation(org_id).await?;
        let plaintext = self.decrypt_for_tenant_in_tx(tx.as_mut(), org_id, wrapped).await?;
        tx.commit().await?;
        Ok(plaintext)
    }

    pub(crate) async fn decrypt_for_tenant_in_tx(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        wrapped: &WrappedSecret,
    ) -> BotManagerResult<Vec<u8>> {
        let dek = self.fetch_dek_in_tx(conn, org_id).await?.ok_or_else(|| {
            BotManagerError::TenantDataKey(format!(
                "no DEK exists for tenant {} — cannot decrypt",
                org_id
            ))
        })?;
        let dek_cipher = TokenCipher::from_key_bytes(&dek)?;
        dek_cipher.unwrap(wrapped)
    }

    /// Rotate the DEK for `tenant`: mint a new random DEK, re-wrap every
    /// `channel_secrets` row for the tenant under the new DEK, and then
    /// persist the new wrapped DEK on `tenant_data_keys`.
    ///
    /// The whole rotation runs inside a database transaction so the
    /// `tenant_data_keys` update and the per-row `channel_secrets` updates
    /// commit atomically.  If the transaction is aborted (e.g. by a
    /// power failure mid-update), the next call re-reads the unchanged
    /// previous DEK and the secrets remain decryptable.
    pub async fn rotate_tenant_key(&self, tenant: &TenantContext) -> BotManagerResult<()> {
        let org_id = tenant.org_id().as_str().to_string();
        let mut tx = self.begin_operation(&org_id).await?;
        let old_dek = self.get_or_create_dek_in_tx(tx.as_mut(), &org_id).await?;
        let old_cipher = TokenCipher::from_key_bytes(&old_dek)?;

        let mut new_dek = vec![0u8; KEY_LEN];
        OsRng.fill_bytes(&mut new_dek);
        let new_cipher = TokenCipher::from_key_bytes(&new_dek)?;

        let now = Utc::now().to_rfc3339();
        // Read every channel_secrets row for this tenant.  We hold the
        // transaction open across the re-wrap loop to prevent concurrent
        // mutations.  `channel_secrets` is the only table whose rows are
        // ciphertext-under-DEK; rotating any other table is M-future
        // scope.
        let select_sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT channel_id, nonce, ciphertext
            FROM channel_secrets
            WHERE org_id = ?
            "#,
        );
        let rows = sqlx::query(&select_sql).bind(&org_id).fetch_all(tx.as_mut()).await?;

        let update_secret_sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE channel_secrets
            SET nonce = ?, ciphertext = ?, updated_at = ?
            WHERE channel_id = ? AND org_id = ?
            "#,
        );
        for row in rows.iter() {
            let channel_id: String = row.try_get("channel_id")?;
            let nonce: Vec<u8> = row.try_get("nonce")?;
            let ciphertext: Vec<u8> = row.try_get("ciphertext")?;

            let plaintext =
                old_cipher.unwrap(&WrappedSecret { nonce, ciphertext }).map_err(|e| {
                    BotManagerError::TenantDataKey(format!(
                        "channel {channel_id} re-wrap failed during rotation: {e}"
                    ))
                })?;
            let rewrapped = new_cipher.wrap(&plaintext)?;

            sqlx::query(&update_secret_sql)
                .bind(&rewrapped.nonce)
                .bind(&rewrapped.ciphertext)
                .bind(&now)
                .bind(&channel_id)
                .bind(&org_id)
                .execute(tx.as_mut())
                .await?;
        }

        // Persist the new DEK wrapper.  If the tenant row vanished
        // mid-rotation (it shouldn't — we created it at the top of the
        // function) this UPDATE is a no-op; treat that as success since
        // `channel_secrets` was empty in that case too.
        let new_wrapped_dek = self.cipher.wrap(&new_dek)?;
        let update_dek_sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE tenant_data_keys
            SET wrapped_dek_nonce = ?, wrapped_dek_ciphertext = ?, updated_at = ?
            WHERE org_id = ?
            "#,
        );
        sqlx::query(&update_dek_sql)
            .bind(&new_wrapped_dek.nonce)
            .bind(&new_wrapped_dek.ciphertext)
            .bind(&now)
            .bind(&org_id)
            .execute(tx.as_mut())
            .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Internal: read the wrapped DEK row, decrypt it under the master KEK,
    /// and return the raw DEK bytes.  Returns `None` when the row is missing.
    async fn fetch_dek_in_tx(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
    ) -> BotManagerResult<Option<Vec<u8>>> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT wrapped_dek_nonce, wrapped_dek_ciphertext
            FROM tenant_data_keys
            WHERE org_id = ?
            "#,
        );
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(&mut *conn).await?;
        let Some(row) = row else { return Ok(None) };
        let nonce: Vec<u8> = row.try_get("wrapped_dek_nonce")?;
        let ciphertext: Vec<u8> = row.try_get("wrapped_dek_ciphertext")?;
        let dek = self.cipher.unwrap(&WrappedSecret { nonce, ciphertext })?;
        Ok(Some(dek))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::TenantId;

    async fn fresh_manager() -> TenantDataKeyManager {
        let db = std::sync::Arc::new(Database::open_in_memory().await.expect("open db"));
        let cipher = std::sync::Arc::new(TokenCipher::generate());
        TenantDataKeyManager::new(db, cipher)
    }

    fn tenant(uuid: &str) -> TenantContext {
        TenantContext::new(TenantId::new(uuid).expect("valid uuid"))
    }

    /// `tenant_data_key_isolation` — a wrapper made under tenant A's DEK
    /// cannot be decrypted under tenant B's DEK.
    #[tokio::test]
    async fn tenant_data_key_isolation() {
        let manager = fresh_manager().await;
        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let tenant_b = tenant("22222222-2222-2222-2222-222222222222");

        // Encrypt under tenant A.
        let plaintext = b"super-secret-bot-token-A".to_vec();
        let wrapped_a = manager
            .encrypt_for_tenant(&tenant_a, &plaintext)
            .await
            .expect("encrypt under A");

        // Decrypt under tenant A — works.
        let recovered_a = manager
            .decrypt_for_tenant(&tenant_a, &wrapped_a)
            .await
            .expect("decrypt under A");
        assert_eq!(recovered_a, plaintext);

        // Force creation of tenant B's DEK by encrypting something there.
        let _ = manager.encrypt_for_tenant(&tenant_b, b"unrelated").await.unwrap();

        // Decrypt tenant A's wrapper under tenant B's DEK — must fail.
        let cross = manager.decrypt_for_tenant(&tenant_b, &wrapped_a).await;
        assert!(
            matches!(cross, Err(BotManagerError::AuthFailure)),
            "cross-tenant decrypt must fail with AuthFailure, got {cross:?}"
        );
    }
    /// specs/State-Persistence.md, "A transaction that will write must write
    /// first": creating a tenant's DEK takes the SQLite writer with its first statement, so a
    /// concurrent writer that commits while it waits delays it instead of
    /// failing it with SQLITE_BUSY (a deferred transaction that read first
    /// could not be promoted once that commit landed).
    #[tokio::test(flavor = "multi_thread")]
    async fn dek_creation_waits_for_a_concurrent_sqlite_writer() {
        use crate::sqlite_writer::test_support::{file_db, hold_writer, release_later};
        let dir = tempfile::tempdir().expect("temp dir");
        let db = file_db(&dir).await;
        let manager = TenantDataKeyManager::new(
            std::sync::Arc::clone(&db),
            std::sync::Arc::new(TokenCipher::generate()),
        );
        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let blocker = hold_writer(&db, "CREATE TABLE writer_first_probe (x INTEGER)").await;
        let (wrapped, ()) = tokio::join!(
            manager.encrypt_for_tenant(&tenant_a, b"token"),
            release_later(blocker)
        );
        let wrapped = wrapped.unwrap_or_else(|error| {
            panic!("a write-first DEK creation must wait for the active writer: {error}")
        });
        assert_eq!(
            manager.decrypt_for_tenant(&tenant_a, &wrapped).await.expect("decrypt"),
            b"token"
        );
    }
}
