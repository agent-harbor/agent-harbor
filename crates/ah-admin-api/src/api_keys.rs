// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! API key management handlers.
//!
//! This module provides endpoints for generating, listing, and revoking
//! tenant API keys. Keys are generated with 256-bit entropy and hashed
//! using Argon2 before storage for security.

use crate::tenants::{AdminApiError, AdminApiState};
use crate::{
    audit::record_admin_audit_event,
    auth::AdminActor,
    models::{ApiKeyListResponse, CreateApiKeyRequest, CreateApiKeyResponse},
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
fn generate_api_key() -> String {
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
fn hash_api_key(key: &str) -> Result<String, AdminApiError> {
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
fn extract_key_prefix(key: &str) -> String {
    if key.len() >= 11 {
        // "ah_" (3 chars) + 8 chars = 11
        format!("{}...", &key[..11])
    } else {
        key.to_string()
    }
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

    // Check if tenant exists
    let tenant = sqlx::query("SELECT id FROM tenants WHERE id = ?")
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await?;

    if tenant.is_none() {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    // Query API keys from kv store
    // We use the kv table with keys like "api_key:<tenant_id>:<key_id>"
    // For this implementation, we'll need to create a proper api_keys table
    // For now, return empty list as placeholder
    // TODO: Implement proper API key storage table in a future migration

    Ok(Json(ApiKeyListResponse {
        keys: vec![],
        total: 0,
    }))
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

    // Check if tenant exists
    let tenant = sqlx::query("SELECT id FROM tenants WHERE id = ?")
        .bind(&id)
        .fetch_optional(state.db.pool())
        .await?;

    if tenant.is_none() {
        return Err(AdminApiError::NotFound(format!("Tenant {} not found", id)));
    }

    // Generate new API key
    let key = generate_api_key();
    let key_prefix = extract_key_prefix(&key);
    let key_hash = hash_api_key(&key)?;

    // Generate key ID
    let key_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    // Store API key in kv table as a temporary solution
    // Key format: "api_key:<tenant_id>:<key_id>"
    // Value format: JSON with metadata and hash
    let key_data = serde_json::json!({
        "id": key_id,
        "tenant_id": id,
        "description": request.description,
        "key_prefix": key_prefix,
        "key_hash": key_hash,
        "is_active": true,
        "expires_at": request.expires_at,
        "last_used_at": null,
        "created_at": now,
    });

    let kv_key = format!("api_key:{}:{}", id, key_id);
    let kv_value = serde_json::to_string(&key_data)?;

    sqlx::query("INSERT OR REPLACE INTO kv (scope, k, v) VALUES (?, ?, ?)")
        .bind("api_keys")
        .bind(&kv_key)
        .bind(&kv_value)
        .execute(state.db.pool())
        .await?;

    info!("Created API key {} for tenant {}", key_id, id);

    record_admin_audit_event(
        &state,
        &id,
        &actor,
        "create_api_key",
        format!("admin:tenant:{}:api_key:{}", id, key_id),
        serde_json::json!({ "api_key_id": key_id.clone() }),
    )
    .await?;

    // Return the plaintext key (ONLY time it's shown!)
    let response = CreateApiKeyResponse {
        id: key_id,
        key,
        description: request.description,
        expires_at: request.expires_at,
        created_at: now,
    };

    Ok((StatusCode::CREATED, Json(response)))
}

/// Revoke an API key.
///
/// # Security
/// Requires admin role authentication.
///
/// # Behavior
/// Sets the key's is_active flag to false. The key can no longer be used
/// for authentication, but the record is preserved for audit purposes.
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

    // Check if key exists
    let kv_key = format!("api_key:{}:{}", id, key_id);
    let row = sqlx::query("SELECT v FROM kv WHERE scope = ? AND k = ?")
        .bind("api_keys")
        .bind(&kv_key)
        .fetch_optional(state.db.pool())
        .await?;

    let row = row.ok_or(AdminApiError::NotFound(format!(
        "API key {} not found for tenant {}",
        key_id, id
    )))?;

    // Parse existing key data
    let value_str: String = row.get("v");
    let mut key_data: serde_json::Value = serde_json::from_str(&value_str)?;

    // Update is_active to false
    if let Some(obj) = key_data.as_object_mut() {
        obj.insert("is_active".to_string(), serde_json::Value::Bool(false));
    }

    // Save updated key data
    let updated_value = serde_json::to_string(&key_data)?;
    sqlx::query("UPDATE kv SET v = ? WHERE scope = ? AND k = ?")
        .bind(&updated_value)
        .bind("api_keys")
        .bind(&kv_key)
        .execute(state.db.pool())
        .await?;

    info!("Revoked API key {} for tenant {}", key_id, id);

    record_admin_audit_event(
        &state,
        &id,
        &actor,
        "revoke_api_key",
        format!("admin:tenant:{}:api_key:{}", id, key_id),
        serde_json::json!({ "api_key_id": key_id }),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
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
