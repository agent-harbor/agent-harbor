// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM enrollment REST endpoints (Milestone M13).
//!
//! See `specs/Public/Executor-Enrollment.md §3.7` and
//! `specs/Public/Cloud-VM-Bootstrap-Wire.md §§2,5` for the wire
//! contracts; see [`crate::enrollment`] for the in-process signing
//! identity (token issuer + SVID CA) the handlers reach into.
//!
//! # Endpoints
//!
//! ```text
//! POST /api/v1/executors/enroll
//!   Body: { method, proof, ... }
//!   200 OK: { cert_pem, key_pem, ca_cert_pem, spiffe_id, ... }
//!   401 token_expired | invalid_token
//!   409 token_already_used
//!   501 method_not_supported   (for stubbed IID methods)
//!
//! POST /api/v1/executors/bootstrap-pickup/{vm_id}
//!   Header: Authorization: Bearer <pickup_token>
//!   200 OK: <full BootstrapPayload JSON>
//!   401 token_expired
//!   404 vm_unknown
//!   409 token_already_used
//! ```

use std::sync::Arc;

use ah_local_db::{
    BootstrapPickupStore, ConsumeJtiOutcome, EnrollmentJtiStore, IssuedSvidRow, IssuedSvidStore,
    PickupRedeemOutcome, TenantContext,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::IntoResponse,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use rand::Rng;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::enrollment::EnrollmentService;
use crate::enrollment::iid::{
    AwsIidError, AwsIidProof, AzureIidDocument, AzureIidProof, FreshnessError, GcpIidDocument,
    GcpIidProof, GenericIidVerifier, JwtFreshnessClaims, WorkloadIdentityDocument,
    WorkloadIdentityProof, aws_iid_uniqueness_key, check_aws_iid_fresh,
};
use crate::enrollment::tokens::{BootstrapTokenError, BootstrapTokenScope};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

// =============================================================================
// /enroll: request + response wire shapes
// =============================================================================

/// Request body for `POST /api/v1/executors/enroll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollRequest {
    /// One of: `jwt_token` | `iid_aws` | `iid_gcp` | `iid_azure` |
    /// `iid_oci` | `k8s_projected_token` | `nomad_workload_identity`.
    pub method: String,
    /// Method-specific proof body. For `jwt_token`, a JSON string with
    /// the token; for `iid_aws`, an [`AwsIidProof`] JSON object; for
    /// the stubbed methods, accepted but ignored.
    #[serde(default)]
    pub proof: serde_json::Value,
    /// Optional VM identifier carried by the daemon for telemetry.
    /// For `jwt_token`, the claim's `vm_id` is authoritative; for
    /// `iid_aws`, the document's `instanceId` is authoritative; this
    /// field is informational only.
    #[serde(default, rename = "vm_id")]
    pub vm_id_hint: Option<String>,
}

/// Successful response for `POST /api/v1/executors/enroll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollResponse {
    pub spiffe_id: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub ca_cert_pem: String,
    pub serial_hex: String,
    pub not_after_unix: i64,
    pub org_id: String,
    pub project_id: Option<String>,
    pub vm_id: String,
}

/// Common error body. All `4xx` and `5xx` responses share this shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollErrorBody {
    pub error: String,
    pub detail: String,
}

fn err(status: StatusCode, code: &str, detail: impl Into<String>) -> axum::response::Response {
    (
        status,
        Json(EnrollErrorBody {
            error: code.to_string(),
            detail: detail.into(),
        }),
    )
        .into_response()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintBootstrapTokenRequest {
    pub executor_id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub expires_in_seconds: Option<u64>,
    /// Org/Team separation OT5: the team this executor is enrolled for. `None` ⇒
    /// ORG-ENROLLED (available to every team in the org). A non-NULL team is
    /// honored only after the authenticated user's live membership in that team
    /// (within this org) is verified; otherwise the request is rejected.
    #[serde(default)]
    pub team_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintBootstrapTokenResponse {
    pub executor_id: String,
    pub bootstrap_token: String,
    pub expires_at_unix: i64,
    pub fleet_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeExecutorResponse {
    pub executor_id: String,
    pub revoked_svids: u64,
}

fn principal_can_manage_executors(principal: &AuthenticatedTenantPrincipal) -> bool {
    principal.role.as_deref().is_some_and(|role| {
        ah_platform_api::middleware::role_grants(
            role,
            ah_platform_api::middleware::Permission::ManageExecutors,
        ) || matches!(role, "admin" | "platform_admin")
    })
}

fn tenant_scoped_executor_id(org_id: &str, display_id: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"agent-harbor/byo-executor-tenant-namespace/v1\0");
    hasher.update(org_id.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("byo-{}-{display_id}", &digest[..16])
}

/// Mint a short-lived, single-use enrollment capability for a BYO executor.
/// Tenant scope always comes from authenticated middleware, never the request.
pub async fn mint_bootstrap_token(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<MintBootstrapTokenRequest>,
) -> axum::response::Response {
    if !state.config.platform.byo_executor_enabled {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "byo_executor_disabled",
            "BYO executor enrollment is not enabled on this server",
        );
    }
    if !principal_can_manage_executors(&principal) {
        return err(
            StatusCode::FORBIDDEN,
            "executor_permission_required",
            "organization owner or operator permission is required to connect an executor",
        );
    }
    let Some(service) = state.enrollment_service.clone() else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "enrollment service is not configured on this server",
        );
    };
    let Some(fleet_url) = state.config.platform.executor_gateway_url.clone() else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unconfigured",
            "BYO executor gateway URL is not configured",
        );
    };
    let executor_id = req.executor_id.trim();
    if executor_id.is_empty()
        || executor_id.len() > 96
        || !executor_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_executor_id",
            "executor_id must be 1-96 ASCII letters, digits, '.', '_' or '-'",
        );
    }
    let executor_id = tenant_scoped_executor_id(tenant_ctx.org_id().as_ref(), executor_id);
    let ttl = req.expires_in_seconds.unwrap_or(600);
    if !(60..=900).contains(&ttl) {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_expiry",
            "expires_in_seconds must be between 60 and 900",
        );
    }
    // Org/Team separation OT5: a team scope is honored only after the
    // authenticated user's live membership in that team (within this org) is
    // verified. A NULL team stays org-enrolled (available to every team). A
    // forged/stale/cross-org team is rejected — enrollment gates on membership.
    let team_scope = match req.team_id.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        None => None,
        Some(team_id) => {
            let org_id = tenant_ctx.org_id().as_ref();
            let Some(user_id) = principal.user_id.as_deref() else {
                return err(
                    StatusCode::FORBIDDEN,
                    "team_membership_required",
                    "a team-scoped executor enrollment requires an authenticated user",
                );
            };
            match ah_local_db::active_team::verify_team_membership(
                state.db.pool(),
                org_id,
                team_id,
                user_id,
            )
            .await
            {
                Ok(true) => Some(team_id.to_string()),
                Ok(false) => {
                    return err(
                        StatusCode::FORBIDDEN,
                        "team_membership_required",
                        "the authenticated user is not a member of the requested team",
                    );
                }
                Err(error) => {
                    warn!(error = %error, "failed to verify team membership for executor enrollment");
                    return err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "team_verification_failed",
                        "failed to verify team membership",
                    );
                }
            }
        }
    };
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(ttl as i64);
    let minted = match service.token_issuer.mint(BootstrapTokenScope {
        vm_id: executor_id.clone(),
        org_id: tenant_ctx.org_id().as_ref().to_string(),
        team_id: team_scope,
        project_id: req.project_id,
        feature_set_hint: Vec::new(),
        expires_at: Some(expires_at),
    }) {
        Ok(minted) => minted,
        Err(error) => {
            warn!(error = %error, "failed to mint BYO executor bootstrap token");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mint_failed",
                "failed to mint executor bootstrap token",
            );
        }
    };
    // The dedicated gateway hostname is intentionally separate from the HTTP
    // origin. It is DNS-only and carries QUIC on UDP/443.
    (
        StatusCode::CREATED,
        Json(MintBootstrapTokenResponse {
            executor_id,
            bootstrap_token: minted.token,
            expires_at_unix: minted.exp_unix,
            fleet_url,
        }),
    )
        .into_response()
}

/// Revoke every active SVID for one tenant-scoped BYO executor.
///
/// The authenticated tenant and membership role come from middleware. The
/// update itself includes both tenant and executor id in one database
/// predicate, avoiding a cross-tenant time-of-check/time-of-use gap. Existing
/// gateway placement immediately excludes the revoked identity, and future
/// QUIC reconnects fail the authoritative SVID lookup.
pub async fn revoke_executor(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
) -> axum::response::Response {
    if !state.config.platform.byo_executor_enabled {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "byo_executor_disabled",
            "BYO executor enrollment is not enabled on this server",
        );
    }
    if !principal_can_manage_executors(&principal) {
        return err(
            StatusCode::FORBIDDEN,
            "executor_permission_required",
            "organization owner or operator permission is required to revoke an executor",
        );
    }
    let Some(service) = state.enrollment_service.clone() else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "enrollment service is not configured on this server",
        );
    };
    let org_id = tenant_ctx.org_id().as_ref();
    let revoked_at = chrono::Utc::now().timestamp();
    let revoked = match IssuedSvidStore::new(service.db.pool())
        .revoke_by_tenant_and_vm(org_id, &executor_id, revoked_at)
        .await
    {
        Ok(revoked) => revoked,
        Err(error) => {
            warn!(error = %error, "failed to revoke BYO executor SVIDs");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "revoke_failed",
                "failed to revoke executor identity",
            );
        }
    };
    if revoked == 0 {
        return err(
            StatusCode::NOT_FOUND,
            "active_executor_not_found",
            "no active executor identity exists in this organization",
        );
    }
    info!(
        target: "ah_audit",
        event = "byo_executor_revoked",
        org_id,
        executor_id,
        revoked_svids = revoked,
        user_id = principal.user_id.as_deref().unwrap_or("unknown"),
        "revoked BYO executor identity"
    );
    (
        StatusCode::OK,
        Json(RevokeExecutorResponse {
            executor_id,
            revoked_svids: revoked,
        }),
    )
        .into_response()
}

// =============================================================================
// /enroll: handler
// =============================================================================

/// `POST /api/v1/executors/enroll`
///
/// Dispatcher for the M13-supported proof methods. `jwt_token` and
/// `iid_aws` are implemented end-to-end; the other IID variants
/// return `501 method_not_supported` with a clear message so
/// callers can fall back to `jwt_token`.
#[utoipa::path(
    post,
    path = "/api/v1/executors/enroll",
    request_body = EnrollRequestSchema,
    responses(
        (status = 200, description = "SVID issued", body = EnrollResponseSchema),
        (status = 401, description = "Token expired or invalid"),
        (status = 409, description = "Token already used"),
        (status = 501, description = "Method not yet supported"),
    )
)]
pub async fn enroll(
    State(state): State<AppState>,
    Json(req): Json<EnrollRequest>,
) -> axum::response::Response {
    let Some(service) = state.enrollment_service.clone() else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "enrollment service is not configured on this server",
        );
    };

    match req.method.as_str() {
        "jwt_token" => handle_jwt(service, req).await,
        "iid_aws" => handle_aws_iid(service, req).await,
        // SC13: GCP + Azure IID handlers (structural verification, see
        // the iid.rs module-level docs on the simplified wire shape).
        "iid_gcp" => handle_gcp_iid(service, req).await,
        "iid_azure" => handle_azure_iid(service, req).await,
        // SC29 (AF 4.1): workload-identity proof types. Each verifies a
        // detached-signature document against its own trusted-signer
        // table (the structural-conformance shape shared with GCP/Azure)
        // and issues an SVID for the asserted workload.
        "iid_oci" => {
            let v = service.oci_iid_verifier.clone();
            handle_workload_identity(service, &v, "iid_oci", req).await
        }
        "k8s_projected_token" => {
            let v = service.k8s_token_verifier.clone();
            handle_workload_identity(service, &v, "k8s_projected_token", req).await
        }
        "nomad_workload_identity" => {
            let v = service.nomad_workload_verifier.clone();
            handle_workload_identity(service, &v, "nomad_workload_identity", req).await
        }
        other => err(
            StatusCode::BAD_REQUEST,
            "invalid_method",
            format!("unknown enrollment method `{}`", other),
        ),
    }
}

async fn handle_jwt(service: EnrollmentService, req: EnrollRequest) -> axum::response::Response {
    // `proof` is { "token": "<jwt>" } per Cloud-VM-Bootstrap-Wire.md §2;
    // we also accept a bare string for robustness.
    let token: String = match &req.proof {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(map) => match map.get("token") {
            Some(serde_json::Value::String(s)) => s.clone(),
            _ => {
                return err(
                    StatusCode::BAD_REQUEST,
                    "invalid_proof",
                    "missing `token` field in proof object",
                );
            }
        },
        _ => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                "proof must be a string or { \"token\": \"…\" } object",
            );
        }
    };

    let claims = match service.token_issuer.validate(&token) {
        Ok(c) => c,
        Err(BootstrapTokenError::Expired) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "token_expired",
                "the bootstrap token's expiry is in the past",
            );
        }
        Err(BootstrapTokenError::InvalidToken(detail)) => {
            warn!(
                error = %detail,
                "bootstrap enrollment token rejected"
            );
            return err(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "bootstrap token is invalid",
            );
        }
    };

    // Consume jti — single-use replay prevention.
    let jti_store = EnrollmentJtiStore::new(service.db.pool());
    let now = chrono::Utc::now().timestamp();
    let outcome = match jti_store.consume(&claims.jti, claims.exp, now, &claims.vm_id).await {
        Ok(o) => o,
        Err(e) => {
            warn!(error = %e, "enrollment_jtis store error");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                e.to_string(),
            );
        }
    };
    if matches!(outcome, ConsumeJtiOutcome::AlreadyConsumed) {
        return err(
            StatusCode::CONFLICT,
            "token_already_used",
            "this jti has already been redeemed",
        );
    }

    // Best-effort prune: ~1% of consumes drop rows older than 24h.
    maybe_prune_jtis(&service, now).await;

    // OT5: the bootstrap token carries the team scope (NULL ⇒ org-enrolled). The
    // token was minted only after membership verification, so the claim is trusted.
    issue_svid_for(
        service,
        &claims.vm_id,
        &claims.org_id,
        claims.team_id.as_deref(),
        claims.project_id.as_deref(),
    )
    .await
}

async fn handle_gcp_iid(
    service: EnrollmentService,
    req: EnrollRequest,
) -> axum::response::Response {
    let proof: GcpIidProof = match serde_json::from_value(req.proof.clone()) {
        Ok(p) => p,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not parse iid_gcp proof: {e}"),
            );
        }
    };
    let bytes =
        match service
            .gcp_iid_verifier
            .verify_raw(&proof.document, &proof.signature, &proof.key_id)
        {
            Ok(b) => b,
            Err(AwsIidError::UntrustedSigner(k)) => {
                return err(
                    StatusCode::UNAUTHORIZED,
                    "untrusted_signer",
                    format!("key_id `{k}` not trusted"),
                );
            }
            Err(AwsIidError::BadSignature) => {
                return err(
                    StatusCode::UNAUTHORIZED,
                    "invalid_token",
                    "iid signature did not verify",
                );
            }
            Err(AwsIidError::Malformed(d)) => {
                return err(StatusCode::BAD_REQUEST, "invalid_proof", d);
            }
        };
    let doc: GcpIidDocument = match serde_json::from_slice(&bytes) {
        Ok(d) => d,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not decode gcp document: {e}"),
            );
        }
    };
    if let Err(resp) = bind_jwt_proof(&service, &doc.freshness, &bytes, &doc.instance_id).await {
        return resp;
    }
    issue_svid_for(
        service,
        &doc.instance_id,
        &doc.org_id,
        None,
        doc.project_id.as_deref(),
    )
    .await
}

async fn handle_azure_iid(
    service: EnrollmentService,
    req: EnrollRequest,
) -> axum::response::Response {
    let proof: AzureIidProof = match serde_json::from_value(req.proof.clone()) {
        Ok(p) => p,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not parse iid_azure proof: {e}"),
            );
        }
    };
    let bytes = match service.azure_iid_verifier.verify_raw(
        &proof.document,
        &proof.signature,
        &proof.key_id,
    ) {
        Ok(b) => b,
        Err(AwsIidError::UntrustedSigner(k)) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "untrusted_signer",
                format!("key_id `{k}` not trusted"),
            );
        }
        Err(AwsIidError::BadSignature) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "iid signature did not verify",
            );
        }
        Err(AwsIidError::Malformed(d)) => {
            return err(StatusCode::BAD_REQUEST, "invalid_proof", d);
        }
    };
    let doc: AzureIidDocument = match serde_json::from_slice(&bytes) {
        Ok(d) => d,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not decode azure document: {e}"),
            );
        }
    };
    if let Err(resp) = bind_jwt_proof(&service, &doc.freshness, &bytes, &doc.vm_id).await {
        return resp;
    }
    issue_svid_for(
        service,
        &doc.vm_id,
        &doc.org_id,
        None,
        doc.project_id.as_deref(),
    )
    .await
}

/// SC29 (AF 4.1): shared handler for the workload-identity enrollment
/// methods (`iid_oci`, `k8s_projected_token`, `nomad_workload_identity`).
/// Mirrors [`handle_gcp_iid`] / [`handle_azure_iid`]: parse the proof,
/// verify the detached signature against `verifier`'s trusted-signer
/// table, decode the [`WorkloadIdentityDocument`], and issue an SVID for
/// the asserted workload.
async fn handle_workload_identity(
    service: EnrollmentService,
    verifier: &GenericIidVerifier,
    method: &str,
    req: EnrollRequest,
) -> axum::response::Response {
    let proof: WorkloadIdentityProof = match serde_json::from_value(req.proof.clone()) {
        Ok(p) => p,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not parse {method} proof: {e}"),
            );
        }
    };
    let bytes = match verifier.verify_raw(&proof.document, &proof.signature, &proof.key_id) {
        Ok(b) => b,
        Err(AwsIidError::UntrustedSigner(k)) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "untrusted_signer",
                format!("key_id `{k}` not trusted"),
            );
        }
        Err(AwsIidError::BadSignature) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "iid signature did not verify",
            );
        }
        Err(AwsIidError::Malformed(d)) => {
            return err(StatusCode::BAD_REQUEST, "invalid_proof", d);
        }
    };
    let doc: WorkloadIdentityDocument = match serde_json::from_slice(&bytes) {
        Ok(d) => d,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not decode {method} document: {e}"),
            );
        }
    };
    if let Err(resp) = bind_jwt_proof(&service, &doc.freshness, &bytes, &doc.instance_id).await {
        return resp;
    }
    // Cloud instance-identity enrollment is org-scoped (no team): team NULL ⇒
    // org-enrolled.
    issue_svid_for(
        service,
        &doc.instance_id,
        &doc.org_id,
        None,
        doc.project_id.as_deref(),
    )
    .await
}

async fn handle_aws_iid(
    service: EnrollmentService,
    req: EnrollRequest,
) -> axum::response::Response {
    let proof: AwsIidProof = match serde_json::from_value(req.proof.clone()) {
        Ok(p) => p,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("could not parse iid_aws proof: {e}"),
            );
        }
    };

    let doc = match service.aws_iid_verifier.verify(&proof) {
        Ok(d) => d,
        Err(AwsIidError::UntrustedSigner(key_id)) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "untrusted_signer",
                format!("key_id `{key_id}` is not in the trusted-signer list"),
            );
        }
        Err(AwsIidError::BadSignature) => {
            return err(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "iid signature did not verify against the trusted key",
            );
        }
        Err(AwsIidError::Malformed(detail)) => {
            return err(StatusCode::BAD_REQUEST, "invalid_proof", detail);
        }
    };

    // Replay/freshness binding: the raw (verified) document bytes anchor
    // both the freshness window (`pendingTime`) and the single-use key.
    let document_bytes = match B64.decode(proof.document.as_bytes()) {
        Ok(b) => b,
        Err(e) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("document b64: {e}"),
            );
        }
    };
    if let Err(resp) = bind_aws_proof(
        &service,
        doc.pending_time,
        &document_bytes,
        &doc.instance_id,
    )
    .await
    {
        return resp;
    }

    issue_svid_for(
        service,
        &doc.instance_id,
        &doc.org_id,
        None,
        doc.project_id.as_deref(),
    )
    .await
}

/// Map a [`FreshnessError`] to the spec's wire error. Stale/expired
/// proofs surface as `401 token_expired`; a missing freshness anchor or
/// audience mismatch is a client-side proof defect.
fn freshness_err_response(e: FreshnessError) -> axum::response::Response {
    match e {
        FreshnessError::Stale => err(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "the attestation proof is stale or expired (outside the freshness window)",
        ),
        FreshnessError::MissingFreshness(field) => err(
            StatusCode::BAD_REQUEST,
            "invalid_proof",
            format!("attestation proof is missing the `{field}` freshness field"),
        ),
        FreshnessError::AudienceMismatch => err(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "attestation proof audience does not match the enrollment audience",
        ),
    }
}

/// Atomically record a single-use key in the shared `enrollment_jtis`
/// store, returning the `409 token_already_used` response on replay. On
/// a store error returns `500`. Reuses the exact replay-prevention store
/// the `jwt_token` path uses — no parallel store is introduced.
///
/// `key` is the deterministic single-use identifier for the proof
/// (`jti`, derived JWT key, or AWS document-hash key); `exp_unix` is
/// stored for pruning; `vm_id` is recorded for audit.
async fn consume_single_use(
    service: &EnrollmentService,
    key: &str,
    exp_unix: i64,
    vm_id: &str,
) -> Result<(), axum::response::Response> {
    let jti_store = EnrollmentJtiStore::new(service.db.pool());
    let now = chrono::Utc::now().timestamp();
    match jti_store.consume(key, exp_unix, now, vm_id).await {
        Ok(ConsumeJtiOutcome::Consumed) => {
            maybe_prune_jtis(service, now).await;
            Ok(())
        }
        Ok(ConsumeJtiOutcome::AlreadyConsumed) => Err(err(
            StatusCode::CONFLICT,
            "token_already_used",
            "this attestation proof has already been redeemed",
        )),
        Err(e) => {
            warn!(error = %e, "enrollment_jtis store error");
            Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                e.to_string(),
            ))
        }
    }
}

/// DRY freshness + single-use binding for the JWT-style attestation
/// proofs (GCP/Azure metadata tokens, OCI/K8s/Nomad workload-identity
/// tokens). Enforces `exp`/`iat` freshness + `aud`, then consumes the
/// proof's single-use key. `Ok(())` ⇒ proceed to issue an SVID.
async fn bind_jwt_proof(
    service: &EnrollmentService,
    freshness: &JwtFreshnessClaims,
    document_bytes: &[u8],
    vm_id: &str,
) -> Result<(), axum::response::Response> {
    let now = chrono::Utc::now().timestamp();
    freshness.check_fresh(now).map_err(freshness_err_response)?;
    let key = freshness.single_use_key(document_bytes);
    consume_single_use(service, &key, freshness.store_exp(now), vm_id).await
}

/// DRY freshness + single-use binding for the AWS instance-identity
/// document, which carries `pendingTime` (freshness) but no `jti`:
/// single-use is bound to the document hash + instance id.
async fn bind_aws_proof(
    service: &EnrollmentService,
    pending_time: Option<i64>,
    document_bytes: &[u8],
    instance_id: &str,
) -> Result<(), axum::response::Response> {
    let now = chrono::Utc::now().timestamp();
    check_aws_iid_fresh(pending_time, now).map_err(freshness_err_response)?;
    let key = aws_iid_uniqueness_key(document_bytes, instance_id);
    // Store-exp: the document is single-use forever within practical
    // pruning bounds; anchor pruning at pendingTime + window.
    let store_exp = pending_time
        .map(|p| p + crate::enrollment::iid::IID_FRESHNESS_WINDOW_SECS)
        .unwrap_or(now);
    consume_single_use(service, &key, store_exp, instance_id).await
}

async fn issue_svid_for(
    service: EnrollmentService,
    vm_id: &str,
    org_id: &str,
    team_id: Option<&str>,
    project_id: Option<&str>,
) -> axum::response::Response {
    let spiffe_id = service.spiffe_id_for_vm(vm_id);
    let issued = match service.svid_issuer.issue_leaf(&spiffe_id, &[], service.svid_ttl_secs) {
        Ok(s) => s,
        Err(e) => {
            warn!(error = %e, "svid_issuer.issue_leaf failed");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "svid_issuance_failed",
                e.to_string(),
            );
        }
    };

    let now_unix = chrono::Utc::now().timestamp();
    let svid_store = IssuedSvidStore::new(service.db.pool());
    let row = IssuedSvidRow {
        serial_hex: issued.serial_hex.clone(),
        tenant: org_id.to_string(),
        team_id: team_id.map(str::to_string),
        project: project_id.map(str::to_string),
        vm_id: vm_id.to_string(),
        spiffe_id: spiffe_id.clone(),
        issued_at: now_unix,
        expires_at: issued.not_after_unix,
        revoked_at: None,
    };
    if let Err(e) = svid_store.record_issued(&row).await {
        warn!(error = %e, "failed to persist issued SVID row");
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store_error",
            e.to_string(),
        );
    }

    debug!(
        vm_id = %vm_id,
        org_id = %org_id,
        spiffe_id = %spiffe_id,
        serial = %issued.serial_hex,
        "issued SVID for cloud-VM enrollment"
    );

    let body = EnrollResponse {
        spiffe_id,
        cert_pem: issued.cert_pem,
        key_pem: issued.key_pem,
        ca_cert_pem: issued.ca_cert_pem,
        serial_hex: issued.serial_hex,
        not_after_unix: issued.not_after_unix,
        org_id: org_id.to_string(),
        project_id: project_id.map(str::to_string),
        vm_id: vm_id.to_string(),
    };
    (StatusCode::OK, Json(body)).into_response()
}

/// Best-effort cleanup of expired jti rows. Per M13 spec, ~1% of
/// successful inserts trigger a prune of rows whose exp is more
/// than 24h in the past, keeping the table bounded without a
/// dedicated background task.
async fn maybe_prune_jtis(service: &EnrollmentService, now_unix: i64) {
    let roll: f64 = rand::thread_rng().r#gen();
    if roll >= 0.01 {
        return;
    }
    let cutoff = now_unix - 24 * 60 * 60;
    let store = EnrollmentJtiStore::new(service.db.pool());
    if let Err(e) = store.prune_expired(cutoff).await {
        warn!(error = %e, "opportunistic enrollment_jtis prune failed");
    }
}

// =============================================================================
// /bootstrap-pickup/{vm_id}: handler
// =============================================================================

/// Successful response shape — returns the staged payload bytes
/// verbatim. The body content-type is always `application/json` since
/// the staged payload is a JSON document per `Cloud-VM-Bootstrap-Wire.md
/// §2`.
#[utoipa::path(
    post,
    path = "/api/v1/executors/bootstrap-pickup/{vm_id}",
    params(
        ("vm_id" = String, Path, description = "Cloud-VM identifier"),
    ),
    responses(
        (status = 200, description = "Full bootstrap payload"),
        (status = 401, description = "Pickup token expired or invalid"),
        (status = 404, description = "vm_unknown"),
        (status = 409, description = "Pickup token already used"),
    )
)]
pub async fn bootstrap_pickup(
    State(state): State<AppState>,
    Path(vm_id): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    let Some(service) = state.enrollment_service.clone() else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "enrollment service is not configured on this server",
        );
    };

    let presented_token = match extract_bearer(&headers) {
        Some(t) => t,
        None => {
            return err(
                StatusCode::UNAUTHORIZED,
                "missing_token",
                "Authorization: Bearer <pickup_token> required",
            );
        }
    };

    let store = BootstrapPickupStore::new(service.db.pool());
    let now = chrono::Utc::now().timestamp();
    let outcome = match store.redeem(&vm_id, &presented_token, now).await {
        Ok(o) => o,
        Err(e) => {
            warn!(error = %e, "bootstrap_pickups redeem error");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                e.to_string(),
            );
        }
    };

    match outcome {
        PickupRedeemOutcome::Delivered(payload) => {
            // The payload is opaque JSON bytes the adapter staged;
            // return verbatim with application/json.
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                payload,
            )
                .into_response()
        }
        PickupRedeemOutcome::AlreadyConsumed => err(
            StatusCode::CONFLICT,
            "token_already_used",
            "this pickup token has already been redeemed",
        ),
        PickupRedeemOutcome::Expired => err(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "the pickup token's expiry is in the past",
        ),
        PickupRedeemOutcome::TokenMismatch => err(
            StatusCode::UNAUTHORIZED,
            "token_expired",
            "the pickup token does not match the staged row",
        ),
        PickupRedeemOutcome::VmUnknown => err(
            StatusCode::NOT_FOUND,
            "vm_unknown",
            format!("no staged pickup for vm_id `{}`", vm_id),
        ),
    }
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let stripped = raw.strip_prefix("Bearer ").or_else(|| raw.strip_prefix("bearer "))?;
    Some(stripped.trim().to_string())
}

// =============================================================================
// OpenAPI schema stand-ins
// =============================================================================

/// Schema-only twin of [`EnrollRequest`] for the utoipa macro
/// (the real type uses `serde_json::Value` which isn't directly
/// derivable as a ToSchema; we expose a simplified shape in the spec).
#[derive(utoipa::ToSchema)]
#[allow(dead_code)]
pub struct EnrollRequestSchema {
    /// jwt_token | iid_aws | iid_gcp | iid_azure | iid_oci |
    /// k8s_projected_token | nomad_workload_identity
    pub method: String,
    /// Method-specific proof object. Shape varies per method.
    pub proof: serde_json::Value,
}

/// Schema-only twin of [`EnrollResponse`].
#[derive(utoipa::ToSchema)]
#[allow(dead_code)]
pub struct EnrollResponseSchema {
    pub spiffe_id: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub ca_cert_pem: String,
    pub serial_hex: String,
    pub not_after_unix: i64,
    pub org_id: String,
    pub project_id: Option<String>,
    pub vm_id: String,
}

// =============================================================================
// mTLS-with-existing-SVID rotation entry point
// =============================================================================

/// Examine a presented client certificate and, if it matches a
/// previously-issued SVID serial that is not revoked, issue a fresh
/// SVID under the same SPIFFE-ID / scope.
///
/// Exposed as a public function so the QUIC/mTLS handshake layer can
/// reuse it once it is wired up; for M13 it is also used directly by
/// the access-point integration test that exercises the
/// rotation path end-to-end. The rotation request is encoded as a
/// regular `POST /api/v1/executors/enroll` with `method=mtls_rotate`
/// — handled below.
///
/// NOTE: full TLS-bound rotation (where the server reads the peer cert
/// from the TLS session) requires wiring into the QUIC connection; for
/// M13 we accept a serial in the request body so the bootstrap-token
/// path's tests can exercise the same code path. A follow-up
/// milestone will switch to TLS-binding.
pub async fn rotate_svid_by_serial(
    service: &EnrollmentService,
    serial_hex: &str,
) -> Result<Arc<crate::enrollment::svid::IssuedSvid>, RotationError> {
    let svid_store = IssuedSvidStore::new(service.db.pool());
    let record = svid_store
        .get_by_serial(serial_hex)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?
        .ok_or(RotationError::UnknownSerial)?;

    if record.revoked_at.is_some() {
        return Err(RotationError::Revoked);
    }

    let svid = service
        .svid_issuer
        .issue_leaf(&record.spiffe_id, &[], service.svid_ttl_secs)
        .map_err(|e| RotationError::Internal(e.to_string()))?;

    let svid = Arc::new(svid);
    let now_unix = chrono::Utc::now().timestamp();
    let row = IssuedSvidRow {
        serial_hex: svid.serial_hex.clone(),
        tenant: record.tenant,
        // OT5: rotation preserves the executor's team scope.
        team_id: record.team_id,
        project: record.project,
        vm_id: record.vm_id,
        spiffe_id: record.spiffe_id,
        issued_at: now_unix,
        expires_at: svid.not_after_unix,
        revoked_at: None,
    };
    svid_store
        .record_issued(&row)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?;
    Ok(svid)
}

#[derive(Debug, thiserror::Error)]
pub enum RotationError {
    #[error("serial not in issued-svid table")]
    UnknownSerial,
    #[error("svid has been revoked")]
    Revoked,
    #[error("internal: {0}")]
    Internal(String),
}

// =============================================================================
// M15: heartbeat ingest endpoint
// =============================================================================

/// Request body for `POST /api/v1/executors/{id}/heartbeat`.
///
/// In M15 the heartbeat path is also exposed as a server-side trigger
/// (the executor can call this REST endpoint, OR fire the
/// `PullRpcRequest::Heartbeat` RPC over the QUIC enrollment channel —
/// whichever is more convenient for the executor's lifecycle layer).
/// Both paths land at [`record_executor_heartbeat`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HeartbeatRequest {
    /// Optional VM id; informational. Required only when the executor
    /// row has not yet been registered (the registry needs the VM id to
    /// build a fresh row).
    #[serde(default)]
    pub vm_id: Option<String>,
}

/// Response for `POST /api/v1/executors/{id}/heartbeat`. Echoes the
/// current presence state so the caller can confirm the heartbeat
/// reached the registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatResponse {
    pub executor_id: String,
    pub presence: String,
}

/// `POST /api/v1/executors/{id}/heartbeat`
///
/// Drives the presence FSM by recording a heartbeat for `executor_id`.
/// If the executor row does not exist yet, it is registered on the fly
/// (using the optional `vm_id` from the body, or `executor_id` as a
/// fallback so the row has a label). The response carries the
/// post-heartbeat presence state.
pub async fn heartbeat(
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
    Json(body): Json<HeartbeatRequest>,
) -> impl IntoResponse {
    let now = std::time::Instant::now();
    let registry = state.executor_presence.clone();
    if registry.snapshot(&executor_id).await.is_none() {
        let vm_id = body.vm_id.unwrap_or_else(|| executor_id.clone());
        registry.register(&executor_id, &vm_id, now).await;
    }
    let _ = registry.record_heartbeat(&executor_id, now).await;
    let presence = registry
        .snapshot(&executor_id)
        .await
        .map(|r| r.state.presence)
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    (
        StatusCode::OK,
        Json(HeartbeatResponse {
            executor_id,
            presence,
        }),
    )
}

#[cfg(test)]
mod byo_tests {
    use ah_local_db::{IssuedSvidRow, IssuedSvidStore, TenantContext};
    use axum::{
        Extension, Json,
        extract::{Path, State},
        http::StatusCode,
    };

    use super::{
        MintBootstrapTokenRequest, MintBootstrapTokenResponse, RevokeExecutorResponse,
        mint_bootstrap_token, revoke_executor, tenant_scoped_executor_id,
    };
    use crate::middleware::tenant::AuthenticatedTenantPrincipal;
    use crate::{config::ServerConfig, mock_dependencies::MockServerDependencies};

    #[test]
    fn byo_executor_ids_are_stable_and_tenant_namespaced() {
        let a = tenant_scoped_executor_id("tenant-a", "workstation");
        let a_again = tenant_scoped_executor_id("tenant-a", "workstation");
        let b = tenant_scoped_executor_id("tenant-b", "workstation");

        assert_eq!(a, a_again);
        assert_ne!(a, b);
        assert!(a.ends_with("-workstation"));
        assert!(a.len() <= 128);
    }

    #[tokio::test]
    async fn mint_uses_authenticated_tenant_and_returns_gateway_contract() {
        let mut config = ServerConfig::default();
        config.platform.byo_executor_enabled = true;
        config.platform.executor_gateway_url =
            Some("https://exec.agent-harbor.com:443".to_string());
        let deps = MockServerDependencies::new(config).await.expect("mock deps");
        let state = deps.into_state();
        let issuer = state
            .enrollment_service
            .as_ref()
            .expect("test enrollment service")
            .token_issuer
            .clone();
        let tenant = TenantContext::default();
        let expected_tenant = tenant.org_id().as_ref().to_string();
        let request = MintBootstrapTokenRequest {
            executor_id: "operator-workstation".to_string(),
            project_id: Some("project-a".to_string()),
            expires_in_seconds: Some(600),
            team_id: None,
        };

        let denied = mint_bootstrap_token(
            Extension(tenant.clone()),
            Extension(AuthenticatedTenantPrincipal {
                user_id: Some("viewer-user".to_string()),
                role: Some("viewer".to_string()),
            }),
            State(state.clone()),
            Json(request.clone()),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let response = mint_bootstrap_token(
            Extension(tenant),
            Extension(AuthenticatedTenantPrincipal {
                user_id: Some("operator-user".to_string()),
                role: Some("operator".to_string()),
            }),
            State(state),
            Json(request),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let minted: MintBootstrapTokenResponse =
            serde_json::from_slice(&bytes).expect("mint response");
        assert_eq!(minted.fleet_url, "https://exec.agent-harbor.com:443");
        assert!(minted.executor_id.ends_with("-operator-workstation"));

        let claims = issuer.validate(&minted.bootstrap_token).expect("valid token");
        assert_eq!(claims.org_id, expected_tenant);
        assert_eq!(claims.vm_id, minted.executor_id);
        assert_eq!(claims.project_id.as_deref(), Some("project-a"));
    }

    #[tokio::test]
    async fn revoke_is_role_and_tenant_scoped_and_persists() {
        let mut config = ServerConfig::default();
        config.platform.byo_executor_enabled = true;
        let deps = MockServerDependencies::new(config).await.expect("mock deps");
        let state = deps.into_state();
        let tenant = TenantContext::default();
        let org_id = tenant.org_id().as_ref().to_string();
        let executor_id = tenant_scoped_executor_id(&org_id, "operator-workstation");
        let other_executor_id = tenant_scoped_executor_id("other-tenant", "operator-workstation");
        let store = IssuedSvidStore::new(state.db.pool());
        for (serial, row_tenant, vm_id) in [
            ("01", org_id.as_str(), executor_id.as_str()),
            ("02", "other-tenant", other_executor_id.as_str()),
        ] {
            store
                .record_issued(&IssuedSvidRow {
                    serial_hex: serial.to_string(),
                    tenant: row_tenant.to_string(),
                    team_id: None,
                    project: None,
                    vm_id: vm_id.to_string(),
                    spiffe_id: format!("spiffe://agent-harbor.test/ah/executor/{vm_id}"),
                    issued_at: 1,
                    expires_at: i64::MAX,
                    revoked_at: None,
                })
                .await
                .expect("seed SVID");
        }

        let denied = revoke_executor(
            Extension(tenant.clone()),
            Extension(AuthenticatedTenantPrincipal {
                user_id: Some("viewer-user".to_string()),
                role: Some("viewer".to_string()),
            }),
            State(state.clone()),
            Path(executor_id.clone()),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let operator = AuthenticatedTenantPrincipal {
            user_id: Some("operator-user".to_string()),
            role: Some("operator".to_string()),
        };
        let cross_tenant = revoke_executor(
            Extension(tenant.clone()),
            Extension(operator.clone()),
            State(state.clone()),
            Path(other_executor_id),
        )
        .await;
        assert_eq!(cross_tenant.status(), StatusCode::NOT_FOUND);
        assert!(
            store
                .get_by_serial("02")
                .await
                .expect("read cross-tenant SVID")
                .unwrap()
                .revoked_at
                .is_none()
        );

        let response = revoke_executor(
            Extension(tenant),
            Extension(operator),
            State(state.clone()),
            Path(executor_id.clone()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let revoked: RevokeExecutorResponse =
            serde_json::from_slice(&bytes).expect("revoke response");
        assert_eq!(revoked.executor_id, executor_id);
        assert_eq!(revoked.revoked_svids, 1);
        assert!(
            store
                .get_by_serial("01")
                .await
                .expect("read own SVID")
                .unwrap()
                .revoked_at
                .is_some()
        );
        assert!(
            store
                .get_by_serial("02")
                .await
                .expect("read other SVID")
                .unwrap()
                .revoked_at
                .is_none()
        );
    }
}
