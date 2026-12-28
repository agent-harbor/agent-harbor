// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blind device-enrollment relay (Self-Hosted-Fleet M7, G2;
//! `specs/Self-Hosted-Fleet.md` § 3.6, `specs/Platform-Login-and-Credential-Sync.md`
//! § Device Enrollment).
//!
//! A new machine cannot be given the vault's User Master Key by a server: the
//! server never holds it. The wrap is done by an already-enrolled device, so
//! this relay only carries two **opaque JSON documents** between the two:
//!
//! - the joiner's `EnrollmentRequest` (public keys, name, fingerprint and a
//!   self-signature: no secret), and
//! - the approver's `EnrollmentGrant` (the UMK wrapped to the joiner's device
//!   key, wrapped identity keys, public keys: ciphertext only).
//!
//! The server parses neither beyond a size bound and the request's `id`; it
//! never decrypts, verifies or transforms them. A relay that tampers with
//! either is caught by the clients: the approver recomputes the fingerprint
//! the operator confirmed, and the joiner checks the inviter signature and the
//! vault fingerprint.
//!
//! Endpoints (mounted under `/api/v1`, open server only, scoped to the
//! request's owner like `/vault/objects` (`RelayOwner`; on a multi-tenant
//! server the caller's account in its organization)):
//! - `POST   /vault/enrollments`            — post a request (409 if the id exists).
//! - `GET    /vault/enrollments`            — list the pending (ungranted, unexpired) requests.
//! - `GET    /vault/enrollments/{id}`       — the request and, once approved, its grant.
//! - `PUT    /vault/enrollments/{id}/grant` — post the grant (404 without a request, 409 if granted).
//! - `DELETE /vault/enrollments/{id}`       — remove the entry (the joiner, once joined).
//!
//! Entries expire after [`ENROLLMENT_TTL`] and are capped per owner
//! ([`MAX_PENDING_PER_OWNER`]) so a stray client cannot grow the store.

use std::path::PathBuf;
use std::time::Duration;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ServerError, ServerResult};
use crate::handlers::vault_objects::{RelayOwner, safe_segment};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_local_db::TenantContext;

/// How long a request (and its grant) is kept before it is dropped.
pub const ENROLLMENT_TTL: Duration = Duration::from_secs(60 * 60);
/// The most entries one owner may hold at once.
pub const MAX_PENDING_PER_OWNER: usize = 32;
/// The largest request or grant document accepted, in bytes.
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;

/// `POST /vault/enrollments` body.
#[derive(Debug, Deserialize)]
pub struct PostRequestBody {
    /// The joiner's enrollment request, stored verbatim. Its `id` field names the entry.
    pub request: Value,
}

/// `PUT /vault/enrollments/{id}/grant` body.
#[derive(Debug, Deserialize)]
pub struct PutGrantBody {
    /// The approver's grant, stored verbatim.
    pub grant: Value,
}

/// One entry as the relay returns it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollmentEntry {
    /// The request id.
    pub request_id: String,
    /// The joiner's request, verbatim.
    pub request: Value,
    /// The approver's grant, verbatim, once approved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<Value>,
    /// When the request was posted (Unix milliseconds).
    pub created_at_ms: i64,
}

/// `GET /vault/enrollments` body.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEnrollmentsResponse {
    /// The pending requests, oldest first.
    pub requests: Vec<EnrollmentEntry>,
}

/// On-disk entry.
#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    request: Value,
    #[serde(default)]
    grant: Option<Value>,
    created_at_ms: i64,
}

fn enrollments_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AH_VAULT_ENROLLMENTS_DIR") {
        return PathBuf::from(d);
    }
    std::env::var_os("AH_HOME")
        .map(|h| PathBuf::from(h).join("vault-enrollments"))
        .unwrap_or_else(|| std::env::temp_dir().join("ah-vault-enrollments"))
}

fn entry_path(owner: &RelayOwner, id: &str) -> Option<PathBuf> {
    if !safe_segment(id) {
        return None;
    }
    Some(owner.store(&enrollments_dir()).join(format!("{id}.json")))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn expired(stored: &Stored) -> bool {
    now_ms() - stored.created_at_ms > ENROLLMENT_TTL.as_millis() as i64
}

/// Read an entry; an expired one is deleted and reported absent.
fn read_entry(owner: &RelayOwner, id: &str) -> Option<Stored> {
    let path = entry_path(owner, id)?;
    let stored: Stored = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    if expired(&stored) {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(stored)
}

/// Atomic write, so a crash mid-write cannot leave half a document.
fn write_entry(owner: &RelayOwner, id: &str, stored: &Stored) -> ServerResult<()> {
    let path = entry_path(owner, id)
        .ok_or_else(|| ServerError::BadRequest("invalid enrollment id".to_string()))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec(stored)
        .map_err(|e| ServerError::Internal(format!("serialize enrollment: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// The live entries of `owner` (expired ones are removed as they are met).
fn live_entries(owner: &RelayOwner) -> Vec<(String, Stored)> {
    let mut entries = Vec::new();
    let Ok(dir) = std::fs::read_dir(owner.store(&enrollments_dir())) else {
        return entries;
    };
    for item in dir.flatten() {
        let name = item.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        if let Some(stored) = read_entry(owner, id) {
            entries.push((id.to_string(), stored));
        }
    }
    entries.sort_by_key(|(_, stored)| stored.created_at_ms);
    entries
}

fn bounded(document: &Value, what: &str) -> ServerResult<()> {
    let size = serde_json::to_vec(document).map(|v| v.len()).unwrap_or(usize::MAX);
    if size > MAX_DOCUMENT_BYTES {
        return Err(ServerError::BadRequest(format!(
            "the {what} is larger than {MAX_DOCUMENT_BYTES} bytes"
        )));
    }
    Ok(())
}

fn entry_response(id: String, stored: Stored) -> EnrollmentEntry {
    EnrollmentEntry {
        request_id: id,
        request: stored.request,
        grant: stored.grant,
        created_at_ms: stored.created_at_ms,
    }
}

/// POST /api/v1/vault/enrollments
pub async fn post_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(body): Json<PostRequestBody>,
) -> ServerResult<(StatusCode, Json<EnrollmentEntry>)> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    bounded(&body.request, "enrollment request")?;
    let id = body
        .request
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .ok_or_else(|| {
            ServerError::BadRequest("the enrollment request needs an alphanumeric `id`".to_string())
        })?
        .to_string();
    if read_entry(&owner, &id).is_some() {
        return Err(ServerError::Conflict(format!(
            "an enrollment request '{id}' already exists"
        )));
    }
    if live_entries(&owner).len() >= MAX_PENDING_PER_OWNER {
        return Err(ServerError::Conflict(
            "too many pending device enrollments; approve or wait for them to expire".to_string(),
        ));
    }
    let stored = Stored {
        request: body.request,
        grant: None,
        created_at_ms: now_ms(),
    };
    write_entry(&owner, &id, &stored)?;
    Ok((StatusCode::CREATED, Json(entry_response(id, stored))))
}

/// GET /api/v1/vault/enrollments
pub async fn list_requests(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
) -> ServerResult<Json<ListEnrollmentsResponse>> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    let requests = live_entries(&owner)
        .into_iter()
        .filter(|(_, stored)| stored.grant.is_none())
        .map(|(id, stored)| entry_response(id, stored))
        .collect();
    Ok(Json(ListEnrollmentsResponse { requests }))
}

/// GET /api/v1/vault/enrollments/{id}
pub async fn get_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<EnrollmentEntry>> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    read_entry(&owner, &id)
        .map(|stored| Json(entry_response(id.clone(), stored)))
        .ok_or_else(|| ServerError::NotFound(format!("enrollment request '{id}' not found")))
}

/// PUT /api/v1/vault/enrollments/{id}/grant
pub async fn put_grant(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<PutGrantBody>,
) -> ServerResult<Json<EnrollmentEntry>> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    bounded(&body.grant, "enrollment grant")?;
    let mut stored = read_entry(&owner, &id)
        .ok_or_else(|| ServerError::NotFound(format!("enrollment request '{id}' not found")))?;
    if stored.grant.is_some() {
        return Err(ServerError::Conflict(format!(
            "enrollment request '{id}' is already approved"
        )));
    }
    stored.grant = Some(body.grant);
    write_entry(&owner, &id, &stored)?;
    Ok(Json(entry_response(id, stored)))
}

/// DELETE /api/v1/vault/enrollments/{id}
pub async fn delete_request(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<StatusCode> {
    let owner = RelayOwner::of_request(state.config.deployment_mode, &tenant_ctx, &principal)?;
    if let Some(path) = entry_path(&owner, &id) {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_created(ago: Duration) -> Stored {
        Stored {
            request: Value::Null,
            grant: None,
            created_at_ms: now_ms() - ago.as_millis() as i64,
        }
    }

    /// An entry older than [`ENROLLMENT_TTL`] is expired; a younger one is not.
    /// (Expiry is also what bounds how long a stray request can be approved.)
    #[test]
    #[serial_test::parallel(env)]
    fn entries_expire_after_the_ttl() {
        assert!(!expired(&entry_created(Duration::from_secs(1))));
        assert!(!expired(&entry_created(
            ENROLLMENT_TTL - Duration::from_secs(60)
        )));
        assert!(expired(&entry_created(
            ENROLLMENT_TTL + Duration::from_secs(60)
        )));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unsafe_id_has_no_path() {
        let owner = RelayOwner::of_request(
            crate::config::DeploymentMode::SingleUser,
            &TenantContext::default(),
            &AuthenticatedTenantPrincipal::default(),
        )
        .expect("the single-user owner");
        assert!(entry_path(&owner, "abc123").is_some());
        for hostile in ["", "..", "a/b", "a\\b"] {
            assert!(entry_path(&owner, hostile).is_none(), "{hostile:?}");
        }
    }
}
