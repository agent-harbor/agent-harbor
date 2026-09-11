// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! API key management handlers.
//!
//! This module provides endpoints for generating, listing, and revoking
//! tenant API keys. Keys are generated with 256-bit entropy and hashed
//! using Argon2 before storage for security.
//!
//! # Storage
//!
//! Keys live in the `api_keys` table (migration
//! `20260728000001_add_admin_api_keys`). Only the Argon2id hash and a
//! display-only prefix are persisted — the plaintext key exists solely in the
//! `POST` response body and is never written to the database or the audit log.
//! Revocation is a soft delete (`revoked_at`), so a revoked key stays listed
//! with `is_active: false` for audit purposes.

use crate::tenants::{AdminApiError, AdminApiState, org_exists_on};
use crate::{
    audit::record_admin_audit_event_on,
    auth::AdminActor,
    models::{ApiKeyListResponse, ApiKeyResponse, CreateApiKeyRequest, CreateApiKeyResponse},
};
use ah_local_db::TenantId;
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use sqlx::Row;
use std::sync::Arc;
use tracing::info;
use validator::Validate;

/// Generate a secure random API key with 256-bit entropy.
///
/// The key is generated using a cryptographically secure random number
/// generator (OsRng) and encoded as a hexadecimal string prefixed with "ah_".
/// This provides 256 bits of entropy for the key material.
///
/// # Format
/// The returned key has the format: `ah_<64 hex chars>`
/// Example: `ah_a1b2c3d4e5f6...` (64 hex characters after the prefix)
///
/// # Security
/// - Uses OsRng for cryptographically secure randomness (not thread_rng which may
///   use a PRNG seeded from system entropy but not continuously refreshed)
/// - 256 bits of entropy (32 bytes = 64 hex chars)
/// - Prefix "ah_" makes the key type easily identifiable
///
/// # References
/// - https://docs.rs/rand/latest/rand/rngs/struct.OsRng.html
/// - https://rust-random.github.io/book/guide-rngs.html#cryptographically-secure-pseudo-random-number-generators-csprngs
pub(crate) fn generate_api_key() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32]; // 32 bytes = 256 bits
    OsRng.fill_bytes(&mut bytes);
    format!("ah_{}", hex::encode(bytes))
}

/// Hash an API key using Argon2.
///
/// This function takes a plaintext API key and returns an Argon2 hash suitable
/// for storage. The hash includes the salt and parameters, so it can be
/// verified later using argon2::PasswordHash::verify_password.
///
/// # Security
/// - Uses Argon2id variant (resistant to both side-channel and GPU attacks)
/// - Generates a random salt for each key
/// - Uses default Argon2 parameters (m=19456, t=2, p=1)
///
/// # Errors
/// Returns an error if hashing fails (e.g., out of memory).
pub(crate) fn hash_api_key(key: &str) -> Result<String, AdminApiError> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();

    let hash = argon2
        .hash_password(key.as_bytes(), &salt)
        .map_err(|e| AdminApiError::BadRequest(format!("Failed to hash API key: {}", e)))?;

    Ok(hash.to_string())
}

/// Extract the key prefix (first 8 characters after "ah_") for display.
///
/// This allows users to identify keys without exposing the full secret.
/// Example: "ah_a1b2c3d4..." becomes "ah_a1b2c"
pub(crate) fn extract_key_prefix(key: &str) -> String {
    // `key` is normally generated ASCII, but authentication invokes this
    // helper on an untrusted HTTP header. `str::get` keeps a malformed Unicode
    // value from turning byte offset 11 into a process panic.
    key.get(..11).map_or_else(|| key.to_string(), |prefix| format!("{prefix}..."))
}

/// List API keys for a tenant.
///
/// # Security
/// Requires admin role authentication.
///
/// # Response
/// Returns a list of API key metadata without the plaintext keys.
/// Only key prefixes are shown for identification.
#[utoipa::path(
    get,
    path = "/admin/tenants/{id}/api-keys",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    responses(
        (status = 200, description = "List of API keys", body = ApiKeyListResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn list_api_keys(
    State(state): State<Arc<AdminApiState>>,
    Path(id): Path<String>,
) -> Result<Json<ApiKeyListResponse>, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Listing API keys for tenant: {}", id);

    let mut tx = state.begin_tenant_operation(&id).await?;
    if !org_exists_on(&state, tx.as_mut(), &id).await? {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    let keys = load_api_keys_for_org_on(&state, tx.as_mut(), &id).await?;
    tx.commit().await?;
    let total = keys.len() as u64;

    Ok(Json(ApiKeyListResponse { keys, total }))
}

/// Load every API key belonging to `org_id`, newest first.
///
/// This is the single org-scoped read used by both the admin dashboard and the
/// tenant portal. The `org_id = ?` predicate is not optional: it *is* the
/// isolation boundary, which is why the query lives here rather than being
/// rebuilt per caller.
///
/// Revoked keys are intentionally included: the dashboard keeps rendering them
/// with a "Revoked" badge (and no revoke action) so operators can see the full
/// key history. `key_hash` is deliberately never selected, so it cannot leak
/// into a response even by accident.
pub(crate) async fn load_api_keys_for_org(
    state: &Arc<AdminApiState>,
    org_id: &str,
) -> Result<Vec<ApiKeyResponse>, AdminApiError> {
    let mut tx = state.begin_tenant_operation(org_id).await?;
    let keys = load_api_keys_for_org_on(state, tx.as_mut(), org_id).await?;
    tx.commit().await?;
    Ok(keys)
}

pub(crate) async fn load_api_keys_for_org_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<Vec<ApiKeyResponse>, AdminApiError> {
    let sql = state.portable_sql_conn(
        conn,
        "SELECT id, CAST(org_id AS TEXT) AS org_id, description,
                key_prefix, expires_at, last_used_at,
                revoked_at, created_at
         FROM api_keys
         WHERE CAST(org_id AS TEXT) = ?
         ORDER BY created_at DESC, id DESC",
    );
    let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;

    let keys = rows.iter().map(api_key_response_from_row).collect();
    Ok(keys)
}

/// Map an `api_keys` row onto the public response shape.
///
/// `is_active` reflects revocation only. Expiry is reported through
/// `expires_at` and rendered separately by the dashboard, so an expired but
/// un-revoked key stays `is_active: true` (shown as "Expired", not "Revoked").
pub(crate) fn api_key_response_from_row(row: &sqlx::any::AnyRow) -> ApiKeyResponse {
    let revoked_at: Option<String> = row.try_get("revoked_at").ok().flatten();

    ApiKeyResponse {
        id: row.get("id"),
        org_id: row.get("org_id"),
        description: row.try_get("description").ok().flatten(),
        key_prefix: row.get("key_prefix"),
        is_active: revoked_at.is_none(),
        expires_at: row.try_get("expires_at").ok().flatten(),
        last_used_at: row.try_get("last_used_at").ok().flatten(),
        created_at: row.get("created_at"),
    }
}

/// Generate a new API key for a tenant.
///
/// # Security
/// Requires admin role authentication.
///
/// # Response
/// Returns the plaintext API key in the response. This is the ONLY time
/// the plaintext key is shown. It cannot be retrieved later.
/// Store the key securely - it will be needed for API authentication.
///
/// # Key Security
/// - Generated with 256-bit entropy using cryptographically secure RNG
/// - Hashed with Argon2id before storage
/// - Only the hash is stored in the database
#[utoipa::path(
    post,
    path = "/admin/tenants/{id}/api-keys",
    params(
        ("id" = String, Path, description = "Tenant UUID")
    ),
    request_body = CreateApiKeyRequest,
    responses(
        (status = 201, description = "API key created", body = CreateApiKeyResponse),
        (status = 400, description = "Invalid request", body = ErrorResponse),
        (status = 404, description = "Tenant not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn create_api_key(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<String>,
    Json(request): Json<CreateApiKeyRequest>,
) -> Result<impl IntoResponse, AdminApiError> {
    // Validate request
    request.validate()?;

    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Creating API key for tenant: {}", id);

    let mut tx = state.begin_tenant_operation(&id).await?;
    if !org_exists_on(&state, tx.as_mut(), &id).await? {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    let response = insert_api_key_on(&state, tx.as_mut(), &id, request).await?;
    let key_id = response.id.clone();

    info!("Created API key {} for tenant {}", key_id, id);

    record_admin_audit_event_on(
        &state,
        tx.as_mut(),
        &id,
        &actor,
        "create_api_key",
        format!("admin:tenant:{}:api_key:{}", id, key_id),
        serde_json::json!({ "api_key_id": key_id }),
    )
    .await?;
    tx.commit().await?;

    Ok((StatusCode::CREATED, Json(response)))
}

/// Mint and persist a new API key on the caller-owned signed transaction.
///
/// Shared by the admin dashboard and tenant portal so the key row and its
/// mandatory audit event commit atomically under one organization context.
pub(crate) async fn insert_api_key_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    request: CreateApiKeyRequest,
) -> Result<CreateApiKeyResponse, AdminApiError> {
    let key = generate_api_key();
    let key_prefix = extract_key_prefix(&key);
    let key_hash = hash_api_key(&key)?;

    let key_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let sql = state.portable_sql_conn(
        conn,
        "INSERT INTO api_keys
             (id, org_id, description, key_prefix, key_hash, created_at,
              expires_at, last_used_at, revoked_at)
         VALUES (?, @UUID@, ?, ?, ?, ?, ?, NULL, NULL)",
    );
    sqlx::query(&sql)
        .bind(&key_id)
        .bind(org_id)
        .bind(&request.description)
        .bind(&key_prefix)
        .bind(&key_hash)
        .bind(&now)
        .bind(&request.expires_at)
        .execute(&mut *conn)
        .await?;

    // Return the plaintext key (ONLY time it's shown!)
    Ok(CreateApiKeyResponse {
        id: key_id,
        key,
        description: request.description,
        expires_at: request.expires_at,
        created_at: now,
    })
}

/// Revoke an API key.
///
/// # Security
/// Requires admin role authentication.
///
/// # Behavior
/// Stamps the key's `revoked_at` column. The key can no longer be used for
/// authentication, but the record is preserved for audit purposes and keeps
/// appearing in the list response with `is_active: false`.
///
/// Revocation is idempotent: re-revoking an already-revoked key returns 204
/// and preserves the original revocation timestamp.
#[utoipa::path(
    delete,
    path = "/admin/tenants/{id}/api-keys/{key_id}",
    params(
        ("id" = String, Path, description = "Tenant UUID"),
        ("key_id" = String, Path, description = "API key UUID")
    ),
    responses(
        (status = 204, description = "API key revoked"),
        (status = 404, description = "Tenant or API key not found", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "admin"
)]
pub async fn revoke_api_key(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<AdminActor>,
    Path((id, key_id)): Path<(String, String)>,
) -> Result<StatusCode, AdminApiError> {
    // Validate UUID format
    let _tenant_id = TenantId::new(&id)?;

    info!("Revoking API key {} for tenant {}", key_id, id);

    let mut tx = state.begin_tenant_operation(&id).await?;
    revoke_api_key_scoped_on(&state, tx.as_mut(), &id, &key_id)
        .await?
        .then_some(())
        .ok_or_else(|| {
            AdminApiError::NotFound(format!("API key {} not found for tenant {}", key_id, id))
        })?;

    info!("Revoked API key {} for tenant {}", key_id, id);

    record_admin_audit_event_on(
        &state,
        tx.as_mut(),
        &id,
        &actor,
        "revoke_api_key",
        format!("admin:tenant:{}:api_key:{}", id, key_id),
        serde_json::json!({ "api_key_id": key_id }),
    )
    .await?;
    tx.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}

/// Soft-delete an API key on the caller-owned signed organization transaction.
///
/// Returns `Ok(false)` when no key with that id belongs to `org_id` — the
/// caller turns that into a 404. Scoping the lookup by org is what makes a
/// valid key id from *another* org a 404 rather than a successful revocation,
/// so both the admin and the portal revoke paths go through here.
///
/// Revocation is idempotent: re-revoking an already-revoked key succeeds and
/// preserves the original `revoked_at` timestamp.
pub(crate) async fn revoke_api_key_scoped_on(
    state: &AdminApiState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    key_id: &str,
) -> Result<bool, AdminApiError> {
    let sql = state.portable_sql_conn(
        conn,
        "SELECT revoked_at FROM api_keys \
             WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    );
    let row = sqlx::query(&sql).bind(key_id).bind(org_id).fetch_optional(&mut *conn).await?;

    let Some(row) = row else {
        return Ok(false);
    };

    // Idempotent: keep the first revocation timestamp if already revoked.
    let already_revoked: Option<String> = row.try_get("revoked_at").ok().flatten();
    if already_revoked.is_none() {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let sql = state.portable_sql_conn(
            conn,
            "UPDATE api_keys SET revoked_at = ?
             WHERE id = ? AND CAST(org_id AS TEXT) = ? AND revoked_at IS NULL",
        );
        sqlx::query(&sql)
            .bind(&now)
            .bind(key_id)
            .bind(org_id)
            .execute(&mut *conn)
            .await?;
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_api_key_format() {
        let key = generate_api_key();
        assert!(key.starts_with("ah_"));
        assert_eq!(key.len(), 3 + 64); // "ah_" + 64 hex chars
        // Verify all characters after prefix are valid hex
        let hex_part = &key[3..];
        assert!(hex_part.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn test_generate_api_key_uniqueness() {
        // Generate multiple keys and verify they're different
        let key1 = generate_api_key();
        let key2 = generate_api_key();
        let key3 = generate_api_key();

        assert_ne!(key1, key2);
        assert_ne!(key2, key3);
        assert_ne!(key1, key3);
    }

    #[test]
    fn test_hash_api_key() {
        let key = "ah_test_key_12345678901234567890123456789012345678901234567890";
        let hash = hash_api_key(key).unwrap();

        // Argon2 hash should start with $argon2id$
        assert!(hash.starts_with("$argon2id$"));

        // Hash should be different each time due to random salt
        let hash2 = hash_api_key(key).unwrap();
        assert_ne!(hash, hash2);
    }

    #[test]
    fn test_hash_api_key_verifies_the_original_key() {
        use argon2::password_hash::{PasswordHash, PasswordVerifier};

        let key = generate_api_key();
        let stored = hash_api_key(&key).unwrap();

        // The stored PHC string is what `api_keys.key_hash` holds, and it must
        // still authenticate the one-time plaintext we handed to the caller.
        let parsed = PasswordHash::new(&stored).unwrap();
        assert!(Argon2::default().verify_password(key.as_bytes(), &parsed).is_ok());

        // A different key must not verify against it.
        let other = generate_api_key();
        assert!(Argon2::default().verify_password(other.as_bytes(), &parsed).is_err());

        // The hash never embeds the plaintext.
        assert!(!stored.contains(&key));
    }

    #[test]
    fn test_extract_key_prefix() {
        let key = "ah_a1b2c3d4e5f678901234567890123456789012345678901234567890";
        let prefix = extract_key_prefix(key);
        assert_eq!(prefix, "ah_a1b2c3d4...");

        // Short key
        let short = "ah_abc";
        let prefix = extract_key_prefix(short);
        assert_eq!(prefix, "ah_abc");
    }

    #[test]
    fn extract_key_prefix_never_slices_an_untrusted_unicode_boundary() {
        // Byte offset 11 bisects the fourth `é` in this string.
        let malformed = "ah_aééééé";
        assert_eq!(extract_key_prefix(malformed), malformed);
    }

    #[test]
    fn test_key_entropy() {
        // Generate many keys and verify they have good distribution
        let mut keys = std::collections::HashSet::new();
        for _ in 0..100 {
            let key = generate_api_key();
            assert!(!keys.contains(&key), "Generated duplicate key!");
            keys.insert(key);
        }
        assert_eq!(keys.len(), 100);
    }
}
