// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cloud-VM enrollment REST endpoints (Milestone M13).
//!
//! See `specs/Executor-Enrollment.md §3.7` and
//! `specs/Cloud-VM-Bootstrap-Wire.md §§2,5` for the wire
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
    /// The organization policy the refusal was decided under, present on every
    /// refusal that went through [`deny`]/[`deny_as`] (§2.4.5: the daemon "fails
    /// closed with a diagnostic naming the policy").
    ///
    /// It is a field rather than a phrase inside `detail` because a daemon has
    /// to put the name in front of a human — on the enrollment row and in
    /// `ah login status` — and scraping it back out of an English sentence
    /// would make that diagnostic depend on the sentence's wording.
    /// `skip_serializing_if` keeps every body that has no policy behind it
    /// byte-identical to what this route returned before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_name: Option<String>,
}

fn err(status: StatusCode, code: &str, detail: impl Into<String>) -> axum::response::Response {
    err_under_policy(status, code, None, detail)
}

/// [`err`] for a refusal that a named organization policy decided.
fn err_under_policy(
    status: StatusCode,
    code: &str,
    policy_name: Option<String>,
    detail: impl Into<String>,
) -> axum::response::Response {
    (
        status,
        Json(EnrollErrorBody {
            error: code.to_string(),
            detail: detail.into(),
            policy_name,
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

/// Does this principal's live role grant the `executor.self_enroll` verb
/// (Executor-Enrollment.md §3.4.1)?
///
/// This asks the **same** central matrix `principal_can_manage_executors` asks,
/// rather than comparing role strings here — there must be exactly one
/// authority on "does role R grant verb V". `SelfEnrollExecutor` is granted to
/// every canonical member role, including `viewer`: per §2.4.5, adding the
/// laptop you are sitting at is not an administrative act on a shared fleet.
///
/// The role grant is necessary but not sufficient; the caller's tenant must
/// also still *offer* the verb (see `OrgExecutorPolicyStore`).
fn principal_can_self_enroll(principal: &AuthenticatedTenantPrincipal) -> bool {
    principal.role.as_deref().is_some_and(|role| {
        ah_platform_api::middleware::role_grants(
            role,
            ah_platform_api::middleware::Permission::SelfEnrollExecutor,
        ) || matches!(role, "admin" | "platform_admin")
    })
}

/// Default bootstrap-capability lifetime, shared by the operator mint and the
/// self-enroll mint so the two cannot drift.
const MINT_TTL_DEFAULT_SECS: u64 = 600;
/// Floor on an operator-requested lifetime.
const MINT_TTL_MIN_SECS: u64 = 60;
/// Ceiling on any bootstrap capability: §2.4.2's "≤ 15-minute" budget.
const MINT_TTL_MAX_SECS: u64 = 900;

/// The `policy_decision_log` verb for a self-enroll mint decision.
const VERB_SELF_ENROLL: &str = "executor.self_enroll";
/// The `policy_decision_log` verb for widening an owner-scoped enrollment.
/// §3.4.1 lets the executor plane add executor-specific verbs to the shared
/// decision-record contract; this is one.
const VERB_SHARE: &str = "executor.share";

fn tenant_scoped_executor_id(org_id: &str, display_id: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"agent-harbor/byo-executor-tenant-namespace/v1\0");
    hasher.update(org_id.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("byo-{}-{display_id}", &digest[..16])
}

/// Blind a device id for use inside a tenant-visible executor id.
///
/// The `device_id` itself is already non-identifying by construction (§2.4.3),
/// but it is also the value the daemon presents on every mint, and an executor
/// id is visible to every member of the org in the fleet view. Hashing it again
/// — domain-separated and salted with the org — keeps the two surfaces
/// independent: reading a fleet listing tells you nothing you could replay at
/// the mint endpoint, and the same laptop in two orgs produces two unlinkable
/// fingerprints.
fn device_fingerprint(org_id: &str, device_id: &ah_device_id::DeviceId) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"agent-harbor/byo-executor-device-namespace/v1\0");
    // Length-prefix the org so no pair of (org, device) inputs can be shifted
    // into the same byte string.
    hasher.update((org_id.len() as u64).to_be_bytes());
    hasher.update(org_id.as_bytes());
    hasher.update(device_id.as_str().as_bytes());
    hex::encode(hasher.finalize())[..32].to_string()
}

/// The deterministic executor id for one `(tenant, device_id)` pair.
///
/// This is the whole mechanism behind "a machine that was reaped and comes back
/// is bound to the **same** executor row rather than creating a second fleet
/// entry" (API.md §Executor Fleet). It is a pure function of the tenant and the
/// device id: the human-facing `device_name` is deliberately **not** an input,
/// because §2.4.3 says the name is never an identity — folding it in would turn
/// `ah login --device-name` into a way to fork your own fleet entry.
///
/// It routes through [`tenant_scoped_executor_id`] so the operator flow and the
/// self-enroll flow share one tenant-namespacing rule.
pub(crate) fn device_scoped_executor_id(
    org_id: &str,
    device_id: &ah_device_id::DeviceId,
) -> String {
    tenant_scoped_executor_id(org_id, &device_fingerprint(org_id, device_id))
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
    let ttl = req.expires_in_seconds.unwrap_or(MINT_TTL_DEFAULT_SECS);
    if !(MINT_TTL_MIN_SECS..=MINT_TTL_MAX_SECS).contains(&ttl) {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_expiry",
            format!(
                "expires_in_seconds must be between {MINT_TTL_MIN_SECS} and {MINT_TTL_MAX_SECS}"
            ),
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
        // The operator flow adds a machine to a SHARED fleet, so the executor
        // it produces is owned by nobody in particular and stays visible to
        // every session the org/team scope admits.
        owner_user_id: None,
        project_id: req.project_id,
        feature_set_hint: Vec::new(),
        expires_at: Some(expires_at),
        session: None,
        managed: None,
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

// =============================================================================
// /self-enroll: the caller's own machine (Fleet Connect M1)
// =============================================================================

/// Request body for `POST /api/v1/executors/self-enroll` (API.md §Executor
/// Fleet).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelfEnrollRequest {
    /// The stable §2.4.3 device id: 32 lowercase hex characters. This is the
    /// only identity input; everything else in this body is display metadata.
    pub device_id: String,
    /// Human-facing device name (defaults to the hostname client-side). Display
    /// metadata, never an identity — it deliberately does not feed the derived
    /// `executor_id`.
    #[serde(default)]
    pub device_name: Option<String>,
    /// Advertised OS/arch/version. Informational; the executor's real
    /// capabilities arrive over the enrollment channel's `Hello`.
    #[serde(default)]
    pub platform: Option<SelfEnrollPlatform>,
}

/// Advertised platform triple carried alongside a self-enroll request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelfEnrollPlatform {
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// Body of `409 enrollment_already_active`. Carries the existing `executor_id`
/// so a restarting daemon can bind to the row it already owns instead of
/// concluding it needs a new one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollmentAlreadyActiveBody {
    pub error: String,
    pub detail: String,
    pub executor_id: String,
}

/// Upper bound on the display metadata this endpoint will accept. The values
/// are echoed into logs, so they are length-capped rather than trusted.
const MAX_DEVICE_NAME_LEN: usize = 128;
const MAX_PLATFORM_FIELD_LEN: usize = 64;

/// Window the per-user mint rate limit counts over.
const SELF_ENROLL_RATE_WINDOW_SECS: i64 = 60;

/// The owner principal for a single-user deployment, where the server has
/// exactly one user and the tenant middleware therefore resolves no user id.
/// Owner scoping is uniform rather than mode-dependent: the single user owns
/// their machine in exactly the way a hosted member owns theirs.
pub(crate) const SINGLE_USER_PRINCIPAL_ID: &str = ah_local_db::SINGLE_OWNER_PRINCIPAL;

/// The principal an owner-scoped decision is made for.
///
/// This is deliberately **one** function rather than a rule restated per call
/// site, because §2.4.5's owner scoping only works if the two sides agree: the
/// id written onto `issued_svids.owner_user_id` when a machine self-enrolls, and
/// the id placement later compares it against. If the mint anchored a
/// single-user deployment's laptop to `single-user` and placement asked for
/// `None`, every self-enrolled machine would silently stop receiving its own
/// owner's work.
///
/// A blank id is treated as absent — an empty string is not a principal — and a
/// multi-tenant caller with no principal stays `None`, which is the fail-closed
/// answer on both sides.
pub(crate) fn owner_principal(
    deployment_mode: crate::DeploymentMode,
    user_id: Option<&str>,
) -> Option<String> {
    match user_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Some(id.to_string()),
        // A single-user deployment is the one case where the absence of a user
        // id is not ambiguity: there is exactly one principal and the tenant
        // names it, so the binding is anchored to a stable per-deployment id
        // rather than carving out a mode in which executors have no owner.
        None if matches!(deployment_mode, crate::DeploymentMode::SingleUser) => {
            Some(SINGLE_USER_PRINCIPAL_ID.to_string())
        }
        None => None,
    }
}

/// The decision context assembled once per self-enroll request and threaded
/// through both the allow and the deny paths, so every exit records the same
/// actor pseudonym, policy version and epoch.
struct DecisionContext {
    org_id: String,
    actor_id_hash: String,
    request_id: String,
    trace_id: String,
    /// The policy the decision is made under, carried so every refusal can name
    /// it (§2.4.5). The version below pins WHICH revision decided; this names
    /// the thing an administrator would go and look up.
    policy_name: String,
    policy_version: String,
    access_epoch: i64,
}

impl DecisionContext {
    fn decision(
        &self,
        verb: &str,
        executor_id: Option<&str>,
        outcome: ah_local_db::PolicyDecisionOutcome,
        reason_code: &str,
    ) -> ah_local_db::PolicyDecision {
        ah_local_db::PolicyDecision {
            org_id: self.org_id.clone(),
            decision_id: uuid::Uuid::new_v4().to_string(),
            request_id: self.request_id.clone(),
            actor_id_hash: self.actor_id_hash.clone(),
            executor_id: executor_id.map(str::to_string),
            verb: verb.to_string(),
            decision: outcome,
            reason_code: reason_code.to_string(),
            policy_version: self.policy_version.clone(),
            access_epoch: self.access_epoch,
            trace_id: self.trace_id.clone(),
            decided_at: chrono::Utc::now().timestamp(),
            detail: None,
        }
    }
}

/// The `request_id` the decision record pins. Prefers the `x-request-id` the
/// server's `SetRequestIdLayer` stamps so a decision can be correlated with the
/// access log; falls back to a fresh id rather than recording an empty string.
fn request_id_from(headers: &HeaderMap) -> String {
    headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.chars().take(128).collect::<String>())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

/// The W3C Trace Context `traceparent` for the decision record, or a locally
/// generated one when the caller did not propagate a trace.
fn trace_id_from(headers: &HeaderMap) -> String {
    headers
        .get("traceparent")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.chars().take(128).collect::<String>())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            format!(
                "00-{}-{}-01",
                uuid::Uuid::new_v4().simple(),
                &uuid::Uuid::new_v4().simple().to_string()[..16]
            )
        })
}

/// Append one decision to `policy_decision_log`.
///
/// A logging failure is recorded loudly but never converted into a success: the
/// caller decides what to do. Both call sites below treat a failed *allow* log
/// as fatal (a capability must not be minted without a decision record) and a
/// failed *deny* log as non-fatal (the request is already being refused, and
/// turning a 403 into a 500 would only obscure it).
async fn record_decision(
    state: &AppState,
    decision: &ah_local_db::PolicyDecision,
) -> Result<(), ah_local_db::Error> {
    let store = ah_local_db::PolicyDecisionLogStore::new(&state.db);
    store
        .append(decision)
        .await
        .map(drop)
        .map_err(|error| decision_log_failed(error, decision))
}

/// [`record_decision`] on the caller's signed org transaction: the row commits
/// or rolls back with that transaction, so a decision and the effect it
/// authorizes cannot be persisted one without the other.
async fn record_decision_on(
    conn: &mut sqlx::AnyConnection,
    decision: &ah_local_db::PolicyDecision,
) -> Result<(), ah_local_db::Error> {
    ah_local_db::PolicyDecisionLogStore::append_on(conn, decision)
        .await
        .map(drop)
        .map_err(|error| decision_log_failed(error, decision))
}

/// Log a failed `policy_decision_log` append and hand the error back.
fn decision_log_failed(
    error: ah_local_db::Error,
    decision: &ah_local_db::PolicyDecision,
) -> ah_local_db::Error {
    warn!(
        error = %error,
        verb = %decision.verb,
        decision = decision.decision.as_str(),
        reason_code = %decision.reason_code,
        "failed to append policy_decision_log row"
    );
    error
}

/// Record a denial and return the wire response for it. The decision's
/// `reason_code` is the wire error code, which is what a caller who needs to
/// explain the refusal will quote back.
async fn deny(
    state: &AppState,
    ctx: &DecisionContext,
    verb: &str,
    executor_id: Option<&str>,
    status: StatusCode,
    code: &str,
    detail: impl Into<String>,
) -> axum::response::Response {
    deny_as(state, ctx, verb, executor_id, status, code, code, detail).await
}

/// [`deny`] for the case where the recorded `reason_code` must be **more
/// specific** than the wire error code.
///
/// The wire code is a contract (API.md documents `self_enroll_forbidden`, and a
/// daemon branches on it), while the decision record is evidence and should be
/// as precise as the handler can be. Where the two disagree, neither should be
/// bent to match the other.
#[allow(clippy::too_many_arguments)] // Each argument is one column of the record.
async fn deny_as(
    state: &AppState,
    ctx: &DecisionContext,
    verb: &str,
    executor_id: Option<&str>,
    status: StatusCode,
    code: &str,
    reason_code: &str,
    detail: impl Into<String>,
) -> axum::response::Response {
    // A deny row is best-effort: the request is being refused either way, and
    // masking the refusal behind a 500 would be strictly worse for the caller.
    let _ = record_decision(
        state,
        &ctx.decision(
            verb,
            executor_id,
            ah_local_db::PolicyDecisionOutcome::Deny,
            reason_code,
        ),
    )
    .await;
    // Every refusal that reaches here was decided under exactly one policy, so
    // the body names it. §2.4.5 needs this on the `self_enroll` path in
    // particular — the daemon must fail closed "with a diagnostic naming the
    // policy" — and there is no denial on these routes for which naming it
    // would be wrong.
    err_under_policy(status, code, Some(ctx.policy_name.clone()), detail)
}

/// [`deny_as`] for a decision made inside the request's signed org transaction
/// `tx`: the deny row is appended on `tx` and committed with it, so the reads
/// the decision was based on and its record are one transaction.
///
/// Best-effort, exactly like [`deny_as`]: when the append or the commit fails,
/// `tx` is dropped (rolled back) and the refusal is still returned.
#[allow(clippy::too_many_arguments)] // Each argument is one column of the record.
async fn deny_in_tx(
    mut tx: sqlx::Transaction<'_, sqlx::Any>,
    ctx: &DecisionContext,
    verb: &str,
    executor_id: Option<&str>,
    status: StatusCode,
    code: &str,
    reason_code: &str,
    detail: impl Into<String>,
) -> axum::response::Response {
    let decision = ctx.decision(
        verb,
        executor_id,
        ah_local_db::PolicyDecisionOutcome::Deny,
        reason_code,
    );
    if record_decision_on(&mut tx, &decision).await.is_ok() {
        if let Err(error) = tx.commit().await {
            warn!(
                error = %error,
                verb = %decision.verb,
                reason_code = %decision.reason_code,
                "failed to commit a policy_decision_log deny row"
            );
        }
    }
    err_under_policy(status, code, Some(ctx.policy_name.clone()), detail)
}

/// `POST /api/v1/executors/self-enroll`
///
/// Mint a single-use, ≤15-minute bootstrap capability for **the calling user's
/// own machine** (API.md §Executor Fleet, Executor-Enrollment.md §2.4).
///
/// The four deliberate differences from the operator mint
/// ([`mint_bootstrap_token`]):
///
/// * **Permission** — `executor.self_enroll`, which every member role holds,
///   not `executor.admin`/`ManageExecutors` (§2.4.5).
/// * **Scope** — the resulting executor is owner-scoped: the owner rides on the
///   minted token and is written onto `issued_svids` at redemption, and
///   placement only considers the executor for that user's own sessions until
///   `ah login share --team <id>` widens it.
/// * **Identity** — the `executor_id` is derived from `(tenant, device_id)`, so
///   a reaped machine coming back binds to its existing row.
/// * **Idempotency** — a second mint while a valid SVID is outstanding is
///   `409 enrollment_already_active` carrying that `executor_id`, so a daemon
///   restart cannot fragment the fleet.
///
/// Every decision this handler reaches — allow and deny — appends a
/// `policy_decision_log` row with a tenant-hashed actor (§3.4.1).
pub async fn self_enroll(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SelfEnrollRequest>,
) -> axum::response::Response {
    let org_id = tenant_ctx.org_id().as_ref().to_string();

    // ---- Service availability. Nothing has been decided yet, so nothing is
    // logged: "this server does not offer enrollment" is not a statement about
    // this principal's authority.
    if !state.config.platform.byo_executor_enabled {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "executor enrollment is not enabled on this server",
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
            "enrollment_disabled",
            "executor gateway URL is not configured",
        );
    };

    // ---- Input validation, before any decision is recorded. A malformed body
    // is a client defect, not an authorization outcome.
    let device_id = match ah_device_id::DeviceId::parse(req.device_id.trim()) {
        Ok(device_id) => device_id,
        Err(_) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_device_id",
                "device_id must be 32 lowercase hexadecimal characters",
            );
        }
    };
    if req.device_name.as_deref().is_some_and(|name| name.len() > MAX_DEVICE_NAME_LEN) {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_device_name",
            format!("device_name must be at most {MAX_DEVICE_NAME_LEN} bytes"),
        );
    }
    if let Some(platform) = req.platform.as_ref() {
        let too_long = [&platform.os, &platform.arch, &platform.version]
            .into_iter()
            .flatten()
            .any(|field| field.len() > MAX_PLATFORM_FIELD_LEN);
        if too_long {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_platform",
                format!("platform fields must be at most {MAX_PLATFORM_FIELD_LEN} bytes"),
            );
        }
    }

    // ---- Assemble the decision context. The actor is pseudonymized here and
    // the raw principal id never leaves this scope.
    let policy = match ah_local_db::OrgExecutorPolicyStore::new(&state.db)
        .get_or_default(&org_id)
        .await
    {
        Ok(policy) => policy,
        Err(error) => {
            warn!(error = %error, "failed to read the org executor policy");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "policy_lookup_failed",
                "failed to read the organization's executor policy",
            );
        }
    };
    // Resolve the principal that will OWN the resulting executor. This is
    // settled before the role gate because "who are you?" precedes "what may
    // you do?", and because the decision record needs an actor to pseudonymize.
    //
    // A multi-tenant caller with no principal is refused: you cannot own
    // something without being someone, and an unowned "owner-scoped" executor
    // would be a contradiction that placement would have to guess about. A
    // single-user deployment is the one case where the absence of a user id is
    // not ambiguity — there is exactly one principal and the tenant names it —
    // so the owner binding is anchored to a stable per-deployment id rather
    // than carving out a mode in which executors have no owner at all.
    //
    // The refusal is resolved but NOT returned here, because §3.4.1 wants a row
    // for it too and the context below is what writes rows. See
    // `hash_unauthenticated_actor` for why the absent principal gets a marker of
    // its own rather than a fabricated pseudonym.
    let owner_user_id: Option<String> =
        owner_principal(state.config.deployment_mode, principal.user_id.as_deref());
    // The tenant is always resolved by the time a request reaches this handler
    // — `TenantContext` is a required extractor and every middleware path that
    // reaches here inserts one — so an anonymous denial still has exactly one
    // organization's chain to link into, which is the organization whose fleet
    // the caller tried to join.
    let ctx = DecisionContext {
        org_id: org_id.clone(),
        actor_id_hash: match owner_user_id.as_deref() {
            Some(user_id) => ah_local_db::hash_actor(&org_id, user_id),
            None => ah_local_db::hash_unauthenticated_actor(&org_id),
        },
        request_id: request_id_from(&headers),
        trace_id: trace_id_from(&headers),
        policy_name: policy.policy_name.clone(),
        policy_version: policy.policy_version.clone(),
        access_epoch: policy.access_epoch,
    };
    let executor_id = device_scoped_executor_id(&org_id, &device_id);

    // ---- Authentication. Recorded like any other decision on this verb: an
    // unauthenticated attempt on somebody's fleet is exactly the kind of event
    // the evidence trail exists for, and it is the one decision the M1 handler
    // originally reached without writing a row. The wire code stays
    // `self_enroll_forbidden` (API.md's contract, and the 403 must not
    // distinguish itself from the authorization denials below), while the
    // record says precisely what happened.
    let Some(owner_user_id) = owner_user_id else {
        return deny_as(
            &state,
            &ctx,
            VERB_SELF_ENROLL,
            Some(&executor_id),
            StatusCode::FORBIDDEN,
            "self_enroll_forbidden",
            "self_enroll_unauthenticated",
            "self-enrollment requires an authenticated user; there is no principal to own \
             the resulting executor",
        )
        .await;
    };
    let user_id = owner_user_id.as_str();

    // ---- Authorization. Two independent gates: does the role grant the verb,
    // and does the tenant still offer it?
    if !principal_can_self_enroll(&principal) {
        return deny(
            &state,
            &ctx,
            VERB_SELF_ENROLL,
            Some(&executor_id),
            StatusCode::FORBIDDEN,
            "self_enroll_forbidden",
            format!(
                "policy `{}` does not grant executor.self_enroll to this membership role",
                policy.policy_name
            ),
        )
        .await;
    }
    if !policy.self_enroll_allowed {
        // §2.4.5: the daemon must be able to say WHICH policy stopped it rather
        // than silently falling back to an unauthenticated local-only mode.
        return deny(
            &state,
            &ctx,
            VERB_SELF_ENROLL,
            Some(&executor_id),
            StatusCode::FORBIDDEN,
            "self_enroll_forbidden",
            format!(
                "organization policy `{}` (version {}) withholds executor.self_enroll for this \
                 organization",
                policy.policy_name, policy.policy_version
            ),
        )
        .await;
    }

    // ---- Per-user mint rate limit. The budget counts this actor's recent
    // ALLOW decisions rather than a process-local bucket, so it holds across
    // replicas and survives a restart. Denials do not count: a user being
    // refused must not be able to extend their own cool-off.
    let budget = state.config.platform.self_enroll_mint_budget();
    let window_start = chrono::Utc::now().timestamp() - SELF_ENROLL_RATE_WINDOW_SECS;
    let recent = match ah_local_db::PolicyDecisionLogStore::new(&state.db)
        .count_allows_since(&org_id, &ctx.actor_id_hash, VERB_SELF_ENROLL, window_start)
        .await
    {
        Ok(recent) => recent,
        Err(error) => {
            warn!(error = %error, "failed to evaluate the self-enroll mint rate limit");
            // Fail closed: an unreadable budget must not become an unlimited one.
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "rate_limit_unavailable",
                "failed to evaluate the self-enrollment mint rate limit",
            );
        }
    };
    if recent >= i64::from(budget) {
        return deny(
            &state,
            &ctx,
            VERB_SELF_ENROLL,
            Some(&executor_id),
            StatusCode::TOO_MANY_REQUESTS,
            "self_enroll_rate_limited",
            format!(
                "at most {budget} self-enrollment mints per minute are allowed per user; retry \
                 shortly"
            ),
        )
        .await;
    }

    // ---- Hub-User-Login.md HUL-AREQ4: on a single-user hub, remember which
    // device key enrolls this executor, so that revoking the executor
    // revokes the user logins granted to that device. Recorded before the
    // mint and failing closed: an executor whose revocation could not end
    // its device's logins must not be enrolled.
    if let Err(response) =
        record_enrolling_device_key(&state, &headers, &org_id, &executor_id).await
    {
        return *response;
    }

    // ---- Idempotency. A valid SVID already outstanding for this
    // `(tenant, device_id)` means the machine is already enrolled. The lookup
    // runs in the org's signed transaction: on the hosted backend
    // `issued_svids` is forced row-level security keyed on `tenant`, and an
    // unsigned read would see no outstanding identity and mint again.
    let now_unix = chrono::Utc::now().timestamp();
    let outstanding =
        match latest_valid_svid_in_org(&service, &org_id, &executor_id, now_unix).await {
            Ok(outstanding) => outstanding,
            Err(error) => {
                warn!(error = %error, "failed to look up the outstanding executor identity");
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "store_error",
                    "failed to look up the existing executor identity",
                );
            }
        };
    if let Some(existing) = outstanding {
        // The row is already owned by somebody. Two cases, and they must not be
        // conflated: the owner asking again is an idempotent no-op, while a
        // DIFFERENT principal asking is an attempted takeover of a machine that
        // is not theirs, and fails closed without confirming what it found.
        if existing.owner_user_id.as_deref() == Some(user_id) {
            let _ = record_decision(
                &state,
                &ctx.decision(
                    VERB_SELF_ENROLL,
                    Some(&executor_id),
                    ah_local_db::PolicyDecisionOutcome::Deny,
                    "enrollment_already_active",
                ),
            )
            .await;
            return (
                StatusCode::CONFLICT,
                Json(EnrollmentAlreadyActiveBody {
                    error: "enrollment_already_active".to_string(),
                    detail: "a valid enrollment identity is already outstanding for this device"
                        .to_string(),
                    executor_id,
                }),
            )
                .into_response();
        }
        return deny(
            &state,
            &ctx,
            VERB_SELF_ENROLL,
            Some(&executor_id),
            StatusCode::FORBIDDEN,
            "self_enroll_forbidden",
            "this device is already bound to a different principal's enrollment in this \
             organization",
        )
        .await;
    }

    // ---- Mint. The capability is the same shape the operator route mints;
    // only the owner binding and the derived id differ.
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(MINT_TTL_DEFAULT_SECS as i64);
    let minted = match service.token_issuer.mint(BootstrapTokenScope {
        vm_id: executor_id.clone(),
        org_id: org_id.clone(),
        // Owner scoping, not team scoping: a self-enrolled executor joins no
        // team pool until it is explicitly shared into one.
        team_id: None,
        owner_user_id: Some(user_id.to_string()),
        project_id: None,
        feature_set_hint: Vec::new(),
        expires_at: Some(expires_at),
        session: None,
        managed: None,
    }) {
        Ok(minted) => minted,
        Err(error) => {
            warn!(error = %error, "failed to mint a self-enrollment bootstrap token");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mint_failed",
                "failed to mint the executor bootstrap token",
            );
        }
    };

    // The allow record is written BEFORE the capability is handed out. A
    // capability that exists without a decision record would be exactly the
    // hole §3.4.1's "each decision — allow and deny" exists to close, so a
    // logging failure here fails the request rather than the audit trail.
    if record_decision(
        &state,
        &ctx.decision(
            VERB_SELF_ENROLL,
            Some(&executor_id),
            ah_local_db::PolicyDecisionOutcome::Allow,
            "self_enroll_granted",
        ),
    )
    .await
    .is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "decision_log_unavailable",
            "failed to record the authorization decision; no capability was issued",
        );
    }

    info!(
        target: "ah_audit",
        event = "executor_self_enrolled",
        org_id = %org_id,
        executor_id = %executor_id,
        actor_id_hash = %ctx.actor_id_hash,
        device_name = req.device_name.as_deref().unwrap_or("<unset>"),
        "minted a self-enrollment bootstrap capability"
    );

    (
        StatusCode::OK,
        Json(MintBootstrapTokenResponse {
            executor_id,
            bootstrap_token: minted.token,
            expires_at_unix: minted.exp_unix,
            fleet_url,
        }),
    )
        .into_response()
}

// =============================================================================
// /{id}/share: widen an owner-scoped enrollment (Fleet Connect M1)
// =============================================================================

/// Request body for `POST /api/v1/executors/{id}/share`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareExecutorRequest {
    /// The team to widen this enrollment to. The caller's **live** membership
    /// in it is verified server-side; a forged, stale or cross-org team is
    /// rejected.
    pub team_id: String,
}

/// Response for a successful widening.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareExecutorResponse {
    pub executor_id: String,
    pub team_id: String,
}

/// `POST /api/v1/executors/{id}/share`
///
/// Widen an owner-scoped enrollment so placement will also consider it for
/// sessions requested by live members of `team_id` (§2.4.5's
/// `ah login share --team <id>`).
///
/// Two independent checks, both against live state rather than a cached claim
/// (§3.4.1 "evaluated on the receiving server against current DB membership +
/// roles"):
///
/// 1. The caller either **owns** the executor or holds `ManageExecutors` — a
///    member cannot lend out somebody else's laptop.
/// 2. The caller is a **live member** of the target team — you cannot share
///    into a room you are not in.
pub async fn share_executor(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ShareExecutorRequest>,
) -> axum::response::Response {
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    if !state.config.platform.byo_executor_enabled {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "executor enrollment is not enabled on this server",
        );
    }
    let team_id = req.team_id.trim();
    if team_id.is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_team_id",
            "team_id must be a non-empty team identifier",
        );
    }
    // Resolved but NOT yet refused: `executor.share` is a §3.4.1 privileged
    // verb, so an anonymous refusal is a decision the log has to carry like any
    // other. Denying here — before the policy read below yields the
    // `policy_version`/`access_epoch` a row must pin — would drop it, which is
    // the same gap `self_enroll` closed above.
    let user_id = principal.user_id.as_deref().filter(|id| !id.is_empty());

    // Everything below — the policy read, the ownership and membership checks,
    // the grant and the decision record — runs in ONE transaction signed for
    // the caller's org. On hosted PostgreSQL `org_executor_policies`,
    // `executor_team_authorizations` and `policy_decision_log` are forced-RLS
    // and the serving pool is the non-owner request role, so an unsigned grant
    // fails the policy's WITH CHECK. The grant and its allow row commit or roll
    // back together: neither can exist without the other. Every early return
    // drops `tx`, which rolls it back.
    let mut tx = match state.db.begin_tenant_tx(&org_id).await {
        Ok(tx) => tx,
        Err(error) => {
            warn!(error = %error, "failed to open the org transaction for an executor share");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "policy_lookup_failed",
                "failed to read the organization's executor policy",
            );
        }
    };
    // The org's decision-chain lock is the transaction's FIRST statement. On
    // SQLite it is a write, so the transaction holds the writer lock before it
    // reads anything: a deferred transaction that read first could not be
    // promoted to a writer after a concurrent commit (`SQLITE_BUSY_SNAPSHOT`).
    // On PostgreSQL it orders this decision against the org's other appends.
    if let Err(error) = ah_local_db::PolicyDecisionLogStore::lock_chain_on(&mut tx, &org_id).await {
        warn!(error = %error, "failed to lock the org's policy decision chain");
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "decision_log_unavailable",
            "failed to record the authorization decision; the enrollment was not widened",
        );
    }

    let policy =
        match ah_local_db::OrgExecutorPolicyStore::get_or_default_on(&mut tx, &org_id).await {
            Ok(policy) => policy,
            Err(error) => {
                warn!(error = %error, "failed to read the org executor policy");
                return err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "policy_lookup_failed",
                    "failed to read the organization's executor policy",
                );
            }
        };
    let ctx = DecisionContext {
        org_id: org_id.clone(),
        actor_id_hash: match user_id {
            Some(user_id) => ah_local_db::hash_actor(&org_id, user_id),
            None => ah_local_db::hash_unauthenticated_actor(&org_id),
        },
        request_id: request_id_from(&headers),
        trace_id: trace_id_from(&headers),
        policy_name: policy.policy_name.clone(),
        policy_version: policy.policy_version,
        access_epoch: policy.access_epoch,
    };

    // Now the refusal can be recorded. The wire code stays `share_forbidden` so
    // an anonymous caller cannot distinguish itself from an unauthorized one;
    // only the log separates them, via `reason_code` and the actor marker.
    let Some(user_id) = user_id else {
        return deny_in_tx(
            tx,
            &ctx,
            VERB_SHARE,
            Some(&executor_id),
            StatusCode::FORBIDDEN,
            "share_forbidden",
            "share_unauthenticated",
            "sharing an enrollment requires an authenticated user",
        )
        .await;
    };

    // The lookup is tenant-qualified, so a guessed executor id from another
    // organization is indistinguishable from one that does not exist.
    let now_unix = chrono::Utc::now().timestamp();
    let existing = match IssuedSvidStore::latest_valid_for_tenant_and_vm_on(
        &mut tx,
        &org_id,
        &executor_id,
        now_unix,
    )
    .await
    {
        Ok(existing) => existing,
        Err(error) => {
            warn!(error = %error, "failed to look up the executor identity to share");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                "failed to look up the executor identity",
            );
        }
    };
    let Some(existing) = existing else {
        return deny_in_tx(
            tx,
            &ctx,
            VERB_SHARE,
            Some(&executor_id),
            StatusCode::NOT_FOUND,
            "active_executor_not_found",
            "active_executor_not_found",
            "no active executor identity exists in this organization",
        )
        .await;
    };

    let owns_it = existing.owner_user_id.as_deref() == Some(user_id);
    if !owns_it && !principal_can_manage_executors(&principal) {
        return deny_in_tx(
            tx,
            &ctx,
            VERB_SHARE,
            Some(&executor_id),
            StatusCode::FORBIDDEN,
            "share_forbidden",
            "share_forbidden",
            "only the enrolling user or an executor administrator may widen this enrollment",
        )
        .await;
    }

    // Live membership in an ACTIVE team of THIS org: a team of another org, or
    // a deleted one, is never a membership here.
    match ah_local_db::active_team::verify_team_membership_on(&mut tx, &org_id, team_id, user_id)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return deny_in_tx(
                tx,
                &ctx,
                VERB_SHARE,
                Some(&executor_id),
                StatusCode::FORBIDDEN,
                "team_membership_required",
                "team_membership_required",
                "the authenticated user is not a live member of the requested team",
            )
            .await;
        }
        Err(error) => {
            warn!(error = %error, "failed to verify team membership for an executor share");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "team_verification_failed",
                "failed to verify team membership",
            );
        }
    }

    // The allow row and the grant share `tx`, so they are durable together or
    // not at all: §3.4.1's "each decision — allow and deny" leaves no grant
    // without its decision record, and a grant that fails leaves no allow row
    // claiming a widening that never happened. `authorize_on` is idempotent, so
    // a repeated share is a no-op grant with a fresh allow row.
    if record_decision_on(
        &mut tx,
        &ctx.decision(
            VERB_SHARE,
            Some(&executor_id),
            ah_local_db::PolicyDecisionOutcome::Allow,
            "share_granted",
        ),
    )
    .await
    .is_err()
    {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "decision_log_unavailable",
            "failed to record the authorization decision; the enrollment was not widened",
        );
    }

    if let Err(error) =
        ah_local_db::executor_team_authorizations::ExecutorTeamAuthorizationStore::authorize_on(
            &mut tx,
            &executor_id,
            &org_id,
            team_id,
        )
        .await
    {
        warn!(error = %error, "failed to persist the executor team authorization");
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "share_failed",
            "failed to record the executor team authorization",
        );
    }
    if let Err(error) = tx.commit().await {
        warn!(error = %error, "failed to commit the executor team authorization");
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "share_failed",
            "failed to record the executor team authorization",
        );
    }

    (
        StatusCode::OK,
        Json(ShareExecutorResponse {
            executor_id,
            team_id: team_id.to_string(),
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
    let revoked = match revoke_svids_in_org(&service, org_id, &executor_id, revoked_at).await {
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
    // Hub-User-Login.md HUL-AREQ4: the user logins granted to the device
    // keys that enrolled this executor end with it.
    if let Err(error) = end_logins_of_executor(&state, org_id, &executor_id).await {
        warn!(error = %error, "failed to revoke the user logins of a revoked executor");
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "revoke_failed",
            "the executor identity was revoked, but the user logins granted to its device \
             could not be; revoke them with `ah login sessions revoke`",
        );
    }
    (
        StatusCode::OK,
        Json(RevokeExecutorResponse {
            executor_id,
            revoked_svids: revoked,
        }),
    )
        .into_response()
}

/// Whether this server is a single-user hub, the only kind that grants user
/// logins (`specs/Hub-User-Login.md`; the device-authorization routes are
/// mounted on no other).
fn grants_user_logins(state: &AppState) -> bool {
    matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::SingleUser
    )
}

/// Record the device key a self-enrollment is authenticated with
/// (`hub_executor_devices`), when the hub grants user logins and the caller
/// presents a device credential.
async fn record_enrolling_device_key(
    state: &AppState,
    headers: &HeaderMap,
    org_id: &str,
    executor_id: &str,
) -> Result<(), Box<axum::response::Response>> {
    if !grants_user_logins(state) {
        return Ok(());
    }
    let authorization = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let crate::auth::CredentialClass::Device { name } =
        crate::auth::AuthConfig::from_server_config(&state.config)
            .classify_credential(authorization)
    else {
        return Ok(());
    };
    let recorded = async {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        ah_local_db::HubExecutorDevices::record(
            tx.as_mut(),
            org_id,
            executor_id,
            &name,
            chrono::Utc::now().timestamp(),
        )
        .await?;
        tx.commit().await?;
        Ok::<(), ah_local_db::Error>(())
    }
    .await;
    recorded.map_err(|error| {
        warn!(error = %error, "failed to record the device key enrolling an executor");
        Box::new(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store_error",
            "failed to record which device enrols this executor",
        ))
    })
}

/// End the user logins granted to the device keys that enrolled
/// `executor_id` (HUL-AREQ4), on a hub that grants them.
async fn end_logins_of_executor(
    state: &AppState,
    org_id: &str,
    executor_id: &str,
) -> Result<(), String> {
    if !grants_user_logins(state) {
        return Ok(());
    }
    let key_names = {
        let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(|e| e.to_string())?;
        ah_local_db::HubExecutorDevices::key_names(tx.as_mut(), org_id, executor_id)
            .await
            .map_err(|e| e.to_string())?
    };
    let ended = crate::hub_login::end_logins_of_device_keys(
        &state.db,
        &state.login_revocations,
        &key_names,
        crate::hub_login::LoginEnd::ExecutorRevoked,
    )
    .await?;
    if !ended.is_empty() {
        info!(
            target: "ah_audit",
            event = "byo_executor_user_logins_revoked",
            org_id,
            executor_id,
            logins = ended.len(),
            "revoked the user logins granted to a revoked executor's device"
        );
    }
    Ok(())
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
        // Executor-Enrollment §3.7 "Renewal": an enrolled executor renews its
        // SVID, proving possession of the current key.
        ah_executor_control_proto::svid_renewal::SVID_RENEWAL_METHOD => {
            handle_svid_renewal(service, req).await
        }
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

    // Executor-Enrollment §3.1.1: a per-session VM's token binds its SVID to
    // the session. The scope is the server-minted token's, never the request's.
    let session = match claims.session_scope() {
        Ok(session) => session,
        Err(error) => {
            warn!(error = %error, "bootstrap enrollment token rejected");
            return err(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "bootstrap token is invalid",
            );
        }
    };

    // Executor-Enrollment §3.1.1, K2, decision D4: a managed host's class is
    // the platform-minted token's, never the request's or the host's `Hello`.
    let managed = match claims.managed_class() {
        Ok(managed) => managed,
        Err(error) => {
            warn!(error = %error, "bootstrap enrollment token rejected");
            return err(
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "bootstrap token is invalid",
            );
        }
    };

    // OT5: the bootstrap token carries the team scope (NULL ⇒ org-enrolled). The
    // token was minted only after membership verification, so the claim is trusted.
    issue_scoped_svid(
        service,
        &claims.vm_id,
        &claims.org_id,
        claims.team_id.as_deref(),
        claims.owner_user_id.as_deref(),
        claims.project_id.as_deref(),
        session,
        managed,
    )
    .await
}

/// The proof of an SVID renewal (`method = "svid_renewal"`;
/// Executor-Enrollment §3.7, "Renewal").
#[derive(Debug, Clone, Deserialize)]
struct SvidRenewalProof {
    /// The current leaf certificate (PEM).
    cert_pem: String,
    /// The organization the current SVID authorizes.
    org_id: String,
    /// When the executor signed the renewal statement (Unix seconds).
    signed_at: i64,
    /// The signature over the renewal statement with the current key
    /// (base64 of the ASN.1 DER ECDSA signature).
    signature: String,
}

/// `POST /api/v1/executors/enroll` with `method = "svid_renewal"`: renew an
/// enrolled executor's SVID (Executor-Enrollment §3.7, "Renewal", and
/// §3.1.1).
///
/// The request carries no bearer: what authorizes it is the key of the SVID
/// being renewed. The leaf must chain to this server's executor CA and still
/// be valid, the signature over the renewal statement
/// ([`ah_executor_control_proto::svid_renewal`]) must verify with the leaf's
/// own public key and be fresh, and the serial must be an active issuance of
/// the named organization for the leaf's SPIFFE id, read in that
/// organization's signed transaction. The proof is then spent (the
/// `enrollment_jtis` store), so a replay renews nothing, and a new leaf is
/// issued for the same identity with the same scope
/// ([`rotate_svid_by_serial`]). Every refusal answers the same
/// `401 renewal_refused`; the reason is audited here.
async fn handle_svid_renewal(
    service: EnrollmentService,
    req: EnrollRequest,
) -> axum::response::Response {
    use ah_executor_control_proto::svid_renewal;
    use x509_parser::prelude::FromDer as _;

    let proof: SvidRenewalProof = match serde_json::from_value(req.proof.clone()) {
        Ok(proof) => proof,
        Err(error) => {
            return err(
                StatusCode::BAD_REQUEST,
                "invalid_proof",
                format!("malformed svid_renewal proof: {error}"),
            );
        }
    };
    let refused = |reason: &str| {
        warn!(
            target: "ah_audit",
            event = "executor_svid_renewal_refused",
            org_id = %proof.org_id,
            reason = %reason,
            "refused an executor SVID renewal"
        );
        err(
            StatusCode::UNAUTHORIZED,
            svid_renewal::SVID_RENEWAL_REFUSED_CODE,
            "the SVID renewal was refused",
        )
    };
    let now = chrono::Utc::now().timestamp();
    if !svid_renewal::is_fresh(proof.signed_at, now) {
        return refused("the renewal was not signed within the freshness window");
    }
    let Some(leaf_der) = rustls_pemfile::certs(&mut proof.cert_pem.as_bytes())
        .next()
        .and_then(Result::ok)
    else {
        return refused("the renewal carries no certificate");
    };
    let Ok((_, leaf)) = x509_parser::certificate::X509Certificate::from_der(leaf_der.as_ref())
    else {
        return refused("the renewal certificate does not parse");
    };
    // The leaf must be one this server's CA signed: a self-made certificate
    // that merely repeats a known serial proves nothing.
    let ca_der = service.svid_issuer.ca_cert_der();
    let Ok((_, ca)) = x509_parser::certificate::X509Certificate::from_der(&ca_der) else {
        return refused("the executor CA certificate does not parse");
    };
    if leaf.verify_signature(Some(ca.public_key())).is_err() {
        return refused("the renewal certificate is not signed by this server's executor CA");
    }
    // Identity-Lifetimes.md §2: an expired certificate is still renewable, and
    // the issuance decides (`rotate_svid_for_identity`); one that is not valid
    // yet is not.
    if leaf.validity().not_before.timestamp() > now {
        return refused("the renewal certificate is not valid yet");
    }
    let Some(spiffe_id) = leaf.subject_alternative_name().ok().flatten().and_then(|san| {
        san.value.general_names.iter().find_map(|name| match name {
            x509_parser::extensions::GeneralName::URI(uri) if uri.starts_with("spiffe://") => {
                Some(uri.to_string())
            }
            _ => None,
        })
    }) else {
        return refused("the renewal certificate carries no SPIFFE id");
    };
    let serial_hex = leaf.raw_serial_as_string().to_ascii_lowercase().replace(':', "");
    let Ok(signature) = B64.decode(proof.signature.trim()) else {
        return refused("the renewal signature is not base64");
    };
    if !svid_renewal::verify(
        &leaf.public_key().subject_public_key.data,
        &serial_hex,
        &proof.org_id,
        proof.signed_at,
        &signature,
    ) {
        return refused("the renewal signature does not verify with the certificate's key");
    }
    // Spend the proof before anything is issued for it. What is spent is the
    // signed statement (serial, organization, signing time), not the
    // signature bytes: an ECDSA signature is malleable, since `(r, n - s)`
    // verifies wherever `(r, s)` does (SEC 1 v2 §4.1.4,
    // <https://www.secg.org/sec1-v2.pdf>), and `ring` accepts both. Keyed on
    // the signature, one observed proof would renew twice.
    let proof_key = {
        use sha2::{Digest, Sha256};
        format!(
            "svid-renewal:{}",
            hex::encode(Sha256::digest(svid_renewal::signing_input(
                &serial_hex,
                &proof.org_id,
                proof.signed_at,
            )))
        )
    };
    if let Err(response) = consume_single_use(
        &service,
        &proof_key,
        proof.signed_at + svid_renewal::SVID_RENEWAL_FRESHNESS_SECS,
        &serial_hex,
    )
    .await
    {
        if response.status() == StatusCode::CONFLICT {
            return refused("the renewal proof was already used");
        }
        return response;
    }
    match rotate_svid_for_identity(
        &service,
        &proof.org_id,
        &serial_hex,
        Some(&spiffe_id),
        "renewal",
        true,
    )
    .await
    {
        Ok((svid, row)) => {
            info!(
                target: "ah_audit",
                event = "executor_svid_renewed",
                org_id = %row.tenant,
                executor_id = %row.vm_id,
                serial = %serial_hex,
                renewed_serial = %svid.serial_hex,
                session_scoped = row.session.is_some(),
                "renewed an executor SVID"
            );
            (
                StatusCode::OK,
                Json(EnrollResponse {
                    spiffe_id: row.spiffe_id,
                    cert_pem: svid.cert_pem.clone(),
                    key_pem: svid.key_pem.clone(),
                    ca_cert_pem: svid.ca_cert_pem.clone(),
                    serial_hex: svid.serial_hex.clone(),
                    not_after_unix: svid.not_after_unix,
                    org_id: row.tenant,
                    project_id: row.project,
                    vm_id: row.vm_id,
                }),
            )
                .into_response()
        }
        Err(RotationError::Internal(error)) => {
            warn!(error = %error, "SVID renewal failed");
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                "the SVID renewal could not be completed",
            )
        }
        Err(other) => refused(&other.to_string()),
    }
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

/// [`IssuedSvidStore::latest_valid_for_tenant_and_vm_on`] in `org_id`'s signed
/// transaction.
async fn latest_valid_svid_in_org(
    service: &EnrollmentService,
    org_id: &str,
    vm_id: &str,
    now_unix: i64,
) -> ah_local_db::Result<Option<IssuedSvidRow>> {
    let mut tx = service.db.begin_tenant_tx(org_id).await?;
    let outstanding =
        IssuedSvidStore::latest_valid_for_tenant_and_vm_on(&mut tx, org_id, vm_id, now_unix)
            .await?;
    tx.commit().await?;
    Ok(outstanding)
}

/// [`IssuedSvidStore::revoke_by_tenant_and_vm_on`] in `org_id`'s signed
/// transaction: another organization's executor id matches no row.
async fn revoke_svids_in_org(
    service: &EnrollmentService,
    org_id: &str,
    vm_id: &str,
    revoked_at_unix: i64,
) -> ah_local_db::Result<u64> {
    let mut tx = service.db.begin_tenant_tx(org_id).await?;
    let revoked =
        IssuedSvidStore::revoke_by_tenant_and_vm_on(&mut tx, org_id, vm_id, revoked_at_unix)
            .await?;
    tx.commit().await?;
    Ok(revoked)
}

async fn issue_svid_for(
    service: EnrollmentService,
    vm_id: &str,
    org_id: &str,
    team_id: Option<&str>,
    owner_user_id: Option<&str>,
    project_id: Option<&str>,
) -> axum::response::Response {
    issue_scoped_svid(
        service,
        vm_id,
        org_id,
        team_id,
        owner_user_id,
        project_id,
        None,
        None,
    )
    .await
}

/// The lifetime of an SVID issued at `now_unix` for `session` (Executor-Enrollment
/// §3.1.1, K2, decision D5): the ordinary `ttl_secs`, capped at the session's
/// hard deadline. `None` when the deadline has been reached: no SVID, first or
/// renewed, is issued for a session past it.
fn svid_lifetime_secs(
    configured_secs: Option<i64>,
    session: Option<&ah_local_db::SvidSessionScope>,
    now_unix: i64,
) -> Option<i64> {
    // Identity-Lifetimes.md §2: without a configured lifetime an SVID does not
    // expire; the issuer caps `i64::MAX` at the unbounded `notAfter`.
    let lifetime = configured_secs.unwrap_or(i64::MAX);
    match session.and_then(|session| session.deadline) {
        None => Some(lifetime),
        Some(deadline) if deadline <= now_unix => None,
        Some(deadline) => Some(lifetime.min(deadline - now_unix)),
    }
}

/// Why a new issuance was not recorded.
enum IssuanceRefusal {
    /// The executor id already has a live issuance of another kind (scope or
    /// class) in its organization (Executor-Enrollment §3.1.1).
    ExecutorIdInUse,
    Store(ah_local_db::Error),
}

/// Record `row` in the signed transaction of its own organization
/// (`row.tenant`), unless its executor id holds a live issuance of the other
/// scope there: one executor id is one kind of identity, so a per-session VM
/// never takes over a pool executor's id (and its leases, presence and
/// commands), nor the other way round (Executor-Enrollment §3.1.1).
///
/// On the hosted backend `issued_svids` is forced row-level security keyed on
/// `tenant`: the request role may write a row only for the organization its
/// transaction is signed for, and the organization here is the
/// server-verified one (the bootstrap token's claim or the attested
/// document), never the redeeming request's. The check and the insert share
/// the transaction.
async fn record_issued_unless_scope_conflict(
    service: &EnrollmentService,
    row: &IssuedSvidRow,
) -> Result<(), IssuanceRefusal> {
    let mut tx = service.db.begin_tenant_tx(&row.tenant).await.map_err(IssuanceRefusal::Store)?;
    // Two redemptions of one executor id with different scopes must not both
    // pass the check below before either inserts.
    IssuedSvidStore::lock_identity_on(&mut tx, &row.tenant, &row.vm_id)
        .await
        .map_err(IssuanceRefusal::Store)?;
    let conflict = IssuedSvidStore::has_live_issuance_of_other_kind_on(
        &mut tx,
        &row.tenant,
        &row.vm_id,
        row.session.is_some(),
        row.managed.is_some(),
        row.issued_at,
    )
    .await
    .map_err(IssuanceRefusal::Store)?;
    if conflict {
        return Err(IssuanceRefusal::ExecutorIdInUse);
    }
    IssuedSvidStore::record_issued_on(&mut tx, row)
        .await
        .map_err(IssuanceRefusal::Store)?;
    tx.commit().await.map_err(|error| IssuanceRefusal::Store(error.into()))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn issue_scoped_svid(
    service: EnrollmentService,
    vm_id: &str,
    org_id: &str,
    team_id: Option<&str>,
    owner_user_id: Option<&str>,
    project_id: Option<&str>,
    session: Option<ah_local_db::SvidSessionScope>,
    managed: Option<ah_local_db::ManagedExecutorClass>,
) -> axum::response::Response {
    let spiffe_id = service.spiffe_id_for_vm(vm_id);
    // Executor-Enrollment §3.1.1, K2, decision D5: a session-scoped SVID never
    // outlives its session's deadline, and none is issued past it.
    let Some(lifetime_secs) = svid_lifetime_secs(
        service.svid_lifetime_secs,
        session.as_ref(),
        chrono::Utc::now().timestamp(),
    ) else {
        warn!(
            target: "ah_audit",
            event = "executor_enrollment_refused",
            org_id = %org_id,
            executor_id = %vm_id,
            reason = "the session's deadline has passed",
            "refused to issue a session-scoped SVID past its session's deadline"
        );
        return err(
            StatusCode::UNAUTHORIZED,
            "session_deadline_passed",
            "the session this token enrolls for has reached its deadline",
        );
    };
    let issued = match service.svid_issuer.issue_leaf(&spiffe_id, &[], lifetime_secs) {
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
    let row = IssuedSvidRow {
        serial_hex: issued.serial_hex.clone(),
        tenant: org_id.to_string(),
        team_id: team_id.map(str::to_string),
        // Fleet Connect M1 (§2.4.5): the owner comes off the server-minted
        // token, never off the request, so a redeeming daemon cannot claim an
        // owner it was not issued for — nor drop the one it was.
        owner_user_id: owner_user_id.map(str::to_string),
        project: project_id.map(str::to_string),
        vm_id: vm_id.to_string(),
        spiffe_id: spiffe_id.clone(),
        issued_at: now_unix,
        expires_at: issued.not_after_unix,
        revoked_at: None,
        session,
        // D4: the platform-minted token's class, recorded with the identity.
        managed,
    };
    match record_issued_unless_scope_conflict(&service, &row).await {
        Ok(()) => {}
        Err(IssuanceRefusal::ExecutorIdInUse) => {
            warn!(
                target: "ah_audit",
                event = "executor_enrollment_refused",
                org_id = %org_id,
                executor_id = %vm_id,
                reason = "the executor id holds a live identity of another kind",
                "refused an enrollment whose executor id is already another kind of identity"
            );
            return err(
                StatusCode::CONFLICT,
                "executor_id_in_use",
                "this executor id already belongs to another kind of executor identity in this \
                 organization",
            );
        }
        Err(IssuanceRefusal::Store(e)) => {
            warn!(error = %e, "failed to persist issued SVID row");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                e.to_string(),
            );
        }
    }

    debug!(
        vm_id = %vm_id,
        org_id = %org_id,
        spiffe_id = %spiffe_id,
        serial = %issued.serial_hex,
        "issued SVID for cloud-VM enrollment"
    );
    log_svid_issued(
        "enrollment",
        vm_id,
        org_id,
        &issued.serial_hex,
        issued.not_after_unix,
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
///
/// The lookup and the new issuance are one transaction signed for `tenant`,
/// the organization of the identity being rotated: on the hosted backend
/// `issued_svids` is forced row-level security keyed on `tenant`, so another
/// organization's serial reads as unknown and the new row can only be
/// written for `tenant`.
pub async fn rotate_svid_by_serial(
    service: &EnrollmentService,
    tenant: &str,
    serial_hex: &str,
) -> Result<Arc<crate::enrollment::svid::IssuedSvid>, RotationError> {
    rotate_svid_for_identity(service, tenant, serial_hex, None, "rotation", false)
        .await
        .map(|(svid, _)| svid)
}

/// [`rotate_svid_by_serial`], also requiring the issuance to be for
/// `expected_spiffe_id` when one is given, and returning the new issuance
/// row with the new leaf.
async fn rotate_svid_for_identity(
    service: &EnrollmentService,
    tenant: &str,
    serial_hex: &str,
    expected_spiffe_id: Option<&str>,
    // How the new SVID is logged: `rotation` or `renewal` (`log_svid_issued`).
    how: &'static str,
    // Whether an expired serial may be renewed: only for a renewal, whose
    // proof is a signature with the serial's own key.
    renew_expired: bool,
) -> Result<(Arc<crate::enrollment::svid::IssuedSvid>, IssuedSvidRow), RotationError> {
    let mut tx = service
        .db
        .begin_tenant_tx(tenant)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?;
    // On SQLite, the writer is taken before the issuance is read: a rotation
    // that read first could not take the identity lock below (a write there)
    // while another connection writes, and failed at once with "database is
    // locked" (`IssuedSvidStore::lock_writer_on`).
    IssuedSvidStore::lock_writer_on(&mut tx)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?;
    let found = IssuedSvidStore::get_by_serial_for_tenant_on(&mut tx, tenant, serial_hex)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?
        .ok_or(RotationError::UnknownSerial)?;
    // Serialize with every revocation of this identity (and, for a
    // session-scoped one, with its session's teardown), then read the row
    // again under the lock: a revocation that committed while this request
    // waited is seen, and one that comes later revokes the serial issued here
    // too ([`IssuedSvidStore::lock_identity_on`]). The identity is locked
    // before the session, the order every caller uses.
    IssuedSvidStore::lock_identity_on(&mut tx, tenant, &found.vm_id)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?;
    if let Some(session) = found.session.as_ref() {
        IssuedSvidStore::lock_session_on(&mut tx, tenant, &session.session_id)
            .await
            .map_err(|e| RotationError::Internal(e.to_string()))?;
    }
    let record = IssuedSvidStore::get_by_serial_for_tenant_on(&mut tx, tenant, serial_hex)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?
        .ok_or(RotationError::UnknownSerial)?;
    if expected_spiffe_id.is_some_and(|expected| expected != record.spiffe_id) {
        return Err(RotationError::UnknownSerial);
    }

    if record.revoked_at.is_some() {
        return Err(RotationError::Revoked);
    }
    // Identity-Lifetimes.md §2: an expired but unrevoked SVID is renewed, so an
    // executor that stayed away past its lifetime (a hub too busy to keep its
    // connection, a machine asleep) renews instead of re-enrolling. Only the
    // identity's newest issuance renews once expired: a superseded
    // certificate's key, which may have leaked since, mints nothing. A
    // rotation, which carries no proof of possession, never renews an expired
    // serial.
    if record.expires_at <= chrono::Utc::now().timestamp() {
        if !renew_expired {
            return Err(RotationError::Expired);
        }
        let superseded = IssuedSvidStore::has_newer_unrevoked_issuance_on(
            &mut tx,
            tenant,
            &record.vm_id,
            record.issued_at,
        )
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?;
        if superseded {
            return Err(RotationError::Superseded);
        }
    }
    // Executor-Enrollment §3.1.1: a session-scoped identity lives no longer
    // than its session.
    if let Some(session) = record.session.as_ref() {
        let live = ah_local_db::session_is_live_on(&mut tx, &session.session_id)
            .await
            .map_err(|e| RotationError::Internal(e.to_string()))?;
        if !live {
            return Err(RotationError::SessionEnded);
        }
    }
    // Executor-Enrollment §3.1.1, K2, decision D5: no renewal reaches past the
    // session's hard deadline, and none is issued once it has passed.
    let lifetime_secs = svid_lifetime_secs(
        service.svid_lifetime_secs,
        record.session.as_ref(),
        chrono::Utc::now().timestamp(),
    )
    .ok_or(RotationError::SessionDeadlinePassed)?;

    let svid = service
        .svid_issuer
        .issue_leaf(&record.spiffe_id, &[], lifetime_secs)
        .map_err(|e| RotationError::Internal(e.to_string()))?;

    let svid = Arc::new(svid);
    let now_unix = chrono::Utc::now().timestamp();
    let row = IssuedSvidRow {
        serial_hex: svid.serial_hex.clone(),
        tenant: record.tenant,
        // OT5: rotation preserves the executor's team scope.
        team_id: record.team_id,
        // Fleet Connect M1: rotation preserves the owner binding too. Losing it
        // here would silently promote a personal laptop into the org-wide pool
        // the first time its SVID rotated.
        owner_user_id: record.owner_user_id,
        project: record.project,
        vm_id: record.vm_id,
        spiffe_id: record.spiffe_id,
        issued_at: now_unix,
        expires_at: svid.not_after_unix,
        revoked_at: None,
        // Executor-Enrollment §3.1.1: and so does the session scope; losing it
        // would turn a per-session VM into a pool executor.
        session: record.session,
        // K2, decision D4: and so does the class, unchanged. A renewal never
        // makes a standard identity managed (nor a managed one standard): the
        // class is the stored issuance's, and the renewal request carries none.
        managed: record.managed,
    };
    IssuedSvidStore::record_issued_on(&mut tx, &row)
        .await
        .map_err(|e| RotationError::Internal(e.to_string()))?;
    tx.commit().await.map_err(|e| RotationError::Internal(e.to_string()))?;
    // Logged once the new identity is committed, as a rotation or a renewal
    // (which also logs `executor_svid_renewed` with the old serial).
    log_svid_issued(
        how,
        &row.vm_id,
        &row.tenant,
        &svid.serial_hex,
        svid.not_after_unix,
    );
    Ok((svid, row))
}

#[derive(Debug, thiserror::Error)]
pub enum RotationError {
    #[error("serial not in issued-svid table")]
    UnknownSerial,
    #[error("svid has been revoked")]
    Revoked,
    #[error("svid has expired")]
    Expired,
    #[error("svid has expired and a newer issuance of its identity exists")]
    Superseded,
    #[error("the session the svid is bound to has ended")]
    SessionEnded,
    #[error("the session the svid is bound to has reached its deadline")]
    SessionDeadlinePassed,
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
///
/// The row is the caller's organization's executor: presence is keyed by
/// `(executor_id, org_id)` (an attested executor id is not unique across
/// organizations), so a multi-tenant heartbeat registers and refreshes the
/// caller's org's row and can never keep another organization's executor
/// under the same id alive. A single-user deployment has one organization.
pub async fn heartbeat(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
    Json(body): Json<HeartbeatRequest>,
) -> impl IntoResponse {
    let now = std::time::Instant::now();
    let registry = state.executor_presence.clone();
    let scope = crate::executor_presence::PresenceScope::for_request(
        state.config.deployment_mode,
        tenant_ctx.org_id().as_str(),
    );
    if registry.snapshot_in(&executor_id, &scope).await.is_none() {
        let vm_id = body.vm_id.unwrap_or_else(|| executor_id.clone());
        match &scope {
            crate::executor_presence::PresenceScope::Org(org_id) => {
                registry
                    .register_in_org(
                        &executor_id,
                        org_id,
                        &vm_id,
                        crate::executor_presence::EnrollmentProvenance::Unknown,
                        now,
                    )
                    .await;
            }
            crate::executor_presence::PresenceScope::Unscoped => {
                registry.register(&executor_id, &vm_id, now).await;
            }
        }
    }
    let _ = registry.record_heartbeat_in(&executor_id, &scope, now).await;
    let presence = registry
        .snapshot_in(&executor_id, &scope)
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

/// Log `executor_svid_issued` (specs/Fleet-Observability.md § 3.4) for an SVID
/// handed to an executor: `how` it was issued (`enrollment`, `rotation` or
/// `renewal`), whose it is and until when it is valid. The certificate and its
/// key are never logged; the serial names it.
fn log_svid_issued(
    how: &'static str,
    executor_id: &str,
    org_id: &str,
    serial_hex: &str,
    not_after_unix: i64,
) {
    let not_after = chrono::DateTime::<chrono::Utc>::from_timestamp(not_after_unix, 0)
        .map_or_else(|| "not reported".to_string(), |at| at.to_rfc3339());
    info!(
        target: "ah_audit",
        event = "executor_svid_issued",
        executor_id = %executor_id,
        how,
        org_id = %org_id,
        serial = %serial_hex,
        not_after = %not_after,
        "issued an executor SVID"
    );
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
                    owner_user_id: None,
                    project: None,
                    vm_id: vm_id.to_string(),
                    spiffe_id: format!("spiffe://agent-harbor.test/ah/executor/{vm_id}"),
                    issued_at: 1,
                    expires_at: i64::MAX,
                    revoked_at: None,
                    session: None,
                    managed: None,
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

    /// Hosted-Tenant-Isolation M6 (Batch 11c): a multi-tenant REST heartbeat
    /// registers and refreshes the calling organization's own presence row. An
    /// attested executor id is not unique across organizations, so org A's
    /// heartbeat under an id org B's executor holds must neither refresh org
    /// B's row (keeping it alive) nor report org B's presence to org A.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_heartbeat_touches_only_the_callers_org_row() {
        use crate::executor_presence::{EnrollmentProvenance, PresenceScope};
        use axum::response::IntoResponse;

        let config = ServerConfig {
            deployment_mode: crate::config::DeploymentMode::MultiTenant,
            ..ServerConfig::default()
        };
        let deps = MockServerDependencies::new(config).await.expect("mock deps");
        let state = deps.into_state();
        let registry = state.executor_presence.clone();
        let org_a = "0a0a0a0a-0000-4000-8000-00000000000a";
        let org_b = "0b0b0b0b-0000-4000-8000-00000000000b";
        let tenant = |org: &str| {
            TenantContext::new(ah_local_db::TenantId::new(org.to_string()).expect("uuid org"))
        };
        let executor_id = "i-0shared";
        let start = std::time::Instant::now();
        registry
            .register_in_org(
                executor_id,
                org_b,
                executor_id,
                EnrollmentProvenance::Operator,
                start,
            )
            .await;

        let response = super::heartbeat(
            Extension(tenant(org_a)),
            State(state.clone()),
            Path(executor_id.to_string()),
            Json(super::HeartbeatRequest::default()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);

        let org_a_row = registry
            .snapshot_in(executor_id, &PresenceScope::org(org_a))
            .await
            .expect("org A's heartbeat registers org A's own row");
        assert_eq!(org_a_row.org_id.as_deref(), Some(org_a));
        let org_b_row = registry
            .snapshot_in(executor_id, &PresenceScope::org(org_b))
            .await
            .expect("org B's row survives org A's heartbeat");
        assert_eq!(org_b_row.org_id.as_deref(), Some(org_b));
        assert_eq!(
            org_b_row.state.last_heartbeat, start,
            "org A's heartbeat must never refresh org B's executor under the same id"
        );
        assert_eq!(org_b_row.source, EnrollmentProvenance::Operator);
        assert_eq!(registry.snapshots_of_executor(executor_id).await.len(), 2);
    }
}

#[cfg(test)]
mod svid_logging_tests {
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("captured").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// An issued SVID is logged at INFO as `executor_svid_issued` with the
    /// executor, how it was issued and its expiry as an RFC 3339 time.
    #[test]
    fn an_issued_svid_is_logged_with_its_expiry() {
        let captured = Captured::default();
        let sink = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            super::log_svid_issued("renewal", "exec-1", "org-a", "0a1b", 1_794_067_200);
        });
        let text = String::from_utf8_lossy(&captured.0.lock().expect("captured")).into_owned();
        let issued: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("event=\"executor_svid_issued\""))
            .collect();
        assert_eq!(issued.len(), 1, "{text}");
        for field in [
            " INFO ",
            "executor_id=exec-1",
            "how=\"renewal\"",
            "org_id=org-a",
            "serial=0a1b",
            "not_after=2026-11-07T16:00:00+00:00",
        ] {
            assert!(issued[0].contains(field), "{field} missing: {}", issued[0]);
        }
    }
}
