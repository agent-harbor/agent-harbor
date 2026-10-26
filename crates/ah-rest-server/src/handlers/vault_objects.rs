// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blind vault-object relay (Credential-Automation M21).
//!
//! Lets a self-hosted Agent Harbor server be the target of `ah credentials sync`:
//! the open `ah-vault-sync-client` pushes/pulls **opaque ciphertext** objects, and
//! the server stores and returns them verbatim — it never decrypts (zero-knowledge
//! blind relay). Mirrors the wire protocol in `ah-vault-sync-client::wire` and the
//! optimistic-concurrency rules of the platform object store.
//!
//! Endpoints (mounted under `/api/v1`):
//! - `PUT  /vault/objects/{id}` — store/replace, enforcing monotonic `version` +
//!   optional `baseVersion` compare-and-set.
//! - `GET  /vault/objects/{id}` — fetch the object's ciphertext + version.
//! - `GET  /vault/objects`      — list the caller's object ids + versions.
//!
//! Objects are scoped to the caller's authenticated tenant (`org_id`) and stored
//! on the local filesystem (`$AH_HOME/vault-objects/{owner}/{id}.json`); no DB
//! migration, no `AppState` change. Only ciphertext ever touches disk.

use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_local_db::TenantContext;

/// `PUT /vault/objects/{id}` request body (camelCase, mirrors the client).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutObjectRequest {
    /// Opaque ciphertext (hex), stored verbatim — never decrypted.
    pub ciphertext: String,
    /// The version this write establishes (monotonic; starts at 1).
    pub version: i64,
    /// The version the client believes is stored (compare-and-set); absent = 0.
    #[serde(default)]
    pub base_version: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PutObjectResponse {
    pub object_id: String,
    pub version: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GetObjectResponse {
    pub object_id: String,
    pub version: i64,
    pub ciphertext: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSummary {
    pub object_id: String,
    pub version: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListObjectsResponse {
    pub objects: Vec<ObjectSummary>,
}

/// On-disk object: just the version + opaque ciphertext.
#[derive(Debug, Serialize, Deserialize)]
struct StoredObject {
    version: i64,
    ciphertext: String,
}

/// Base directory for the relay's objects. `AH_VAULT_OBJECTS_DIR` overrides (tests),
/// else `$AH_HOME/vault-objects`, else a temp dir.
fn vault_objects_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AH_VAULT_OBJECTS_DIR") {
        return PathBuf::from(d);
    }
    std::env::var_os("AH_HOME")
        .map(|h| PathBuf::from(h).join("vault-objects"))
        .unwrap_or_else(|| std::env::temp_dir().join("ah-vault-objects"))
}

/// A single path segment that cannot escape its directory.
pub(crate) fn safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s
            .chars()
            .any(|c| c == '/' || c == '\\' || c == std::path::MAIN_SEPARATOR || c == '\0')
}

/// On-disk path for `(owner, object_id)`, or `None` if either would escape.
fn object_path(owner: &str, id: &str) -> Option<PathBuf> {
    if !safe_segment(owner) || !safe_segment(id) {
        return None;
    }
    Some(vault_objects_dir().join(owner).join(format!("{id}.json")))
}

fn read_stored(owner: &str, id: &str) -> Option<StoredObject> {
    let path = object_path(owner, id)?;
    let data = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&data).ok()
}

/// Optimistic-concurrency check (pure, unit-tested). The write must advance the
/// version by exactly one (1 for a fresh object), and — when `base_version` is
/// given — it must equal the currently stored version.
fn check_version(
    stored: Option<i64>,
    version: i64,
    base_version: Option<i64>,
) -> Result<(), String> {
    let current = stored.unwrap_or(0);
    let expected = current + 1;
    if version != expected {
        return Err(format!("version must advance to {expected}; got {version}"));
    }
    if let Some(base) = base_version {
        if base != current {
            return Err(format!("base version mismatch: have {current}, got {base}"));
        }
    }
    Ok(())
}

/// PUT /api/v1/vault/objects/{id}
pub async fn put_object(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(_state): State<AppState>,
    Path(object_id): Path<String>,
    Json(req): Json<PutObjectRequest>,
) -> ServerResult<Json<PutObjectResponse>> {
    let owner = tenant_ctx.org_id().as_str().to_string();
    if req.ciphertext.is_empty() {
        return Err(ServerError::BadRequest(
            "ciphertext cannot be empty".to_string(),
        ));
    }
    if req.version < 1 {
        return Err(ServerError::BadRequest("version must be >= 1".to_string()));
    }
    let path = object_path(&owner, &object_id)
        .ok_or_else(|| ServerError::BadRequest("invalid object id".to_string()))?;

    let stored = read_stored(&owner, &object_id).map(|s| s.version);
    check_version(stored, req.version, req.base_version).map_err(ServerError::Conflict)?;

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let obj = StoredObject {
        version: req.version,
        ciphertext: req.ciphertext.clone(),
    };
    let json = serde_json::to_string(&obj)
        .map_err(|e| ServerError::Internal(format!("serialize vault object: {e}")))?;
    // Atomic write so a crash mid-write cannot corrupt a stored object.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;

    Ok(Json(PutObjectResponse {
        object_id,
        version: req.version,
    }))
}

/// GET /api/v1/vault/objects/{id}
pub async fn get_object(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(_state): State<AppState>,
    Path(object_id): Path<String>,
) -> ServerResult<Json<GetObjectResponse>> {
    let owner = tenant_ctx.org_id().as_str().to_string();
    match read_stored(&owner, &object_id) {
        Some(s) => Ok(Json(GetObjectResponse {
            object_id,
            version: s.version,
            ciphertext: s.ciphertext,
        })),
        None => Err(ServerError::NotFound(format!(
            "vault object '{object_id}' not found"
        ))),
    }
}

/// GET /api/v1/vault/objects
pub async fn list_objects(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(_state): State<AppState>,
) -> ServerResult<Json<ListObjectsResponse>> {
    let owner = tenant_ctx.org_id().as_str().to_string();
    let mut objects = Vec::new();
    if safe_segment(&owner) {
        let dir = vault_objects_dir().join(&owner);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let Some(id) = name.strip_suffix(".json") else {
                    continue;
                };
                if let Some(s) = read_stored(&owner, id) {
                    objects.push(ObjectSummary {
                        object_id: id.to_string(),
                        version: s.version,
                    });
                }
            }
        }
    }
    Ok(Json(ListObjectsResponse { objects }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn first_write_must_be_version_1() {
        assert!(check_version(None, 1, None).is_ok());
        assert!(check_version(None, 1, Some(0)).is_ok());
        assert!(check_version(None, 2, None).is_err()); // must start at 1
        assert!(check_version(None, 1, Some(1)).is_err()); // base mismatch
    }

    #[test]
    #[serial_test::parallel(env)]
    fn replacement_must_advance_by_one_with_matching_base() {
        assert!(check_version(Some(3), 4, Some(3)).is_ok());
        assert!(check_version(Some(3), 5, Some(3)).is_err()); // skips a version
        assert!(check_version(Some(3), 4, Some(2)).is_err()); // stale base
        assert!(check_version(Some(3), 3, None).is_err()); // not advancing
    }

    #[test]
    #[serial_test::parallel(env)]
    fn path_escape_is_rejected() {
        assert!(object_path("org", "..").is_none());
        assert!(object_path("org", "a/b").is_none());
        assert!(object_path("..", "obj").is_none());
        assert!(object_path("org", "obj").is_some());
    }
}
