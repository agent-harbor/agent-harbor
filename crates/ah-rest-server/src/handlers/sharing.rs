// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M6** — permalinks, capability tokens, and the
//! access-control baseline (`Session-Sharing.md` §"Permalink and Token Model" /
//! §"Access Control").
//!
//! Routes:
//!
//! - `POST   /api/v1/sessions/{id}/shares` — **mint** a capability grant
//!   (requires >= `operator` on the workspace). `?dryRun=true` returns only the
//!   pre-mint visibility preview without persisting.
//! - `GET    /api/v1/sessions/{id}/shares` — **list** the session's grants
//!   (owner/operator only).
//! - `DELETE /api/v1/sessions/{id}/shares/{grant_id}` — **revoke** a grant
//!   (sets `revoked_at`, invalidating its token without touching the session or
//!   other grants).
//! - `GET    /api/v1/shared/{session_id}?st=<token>` — **resolve** a permalink
//!   into a scoped [`SharedViewDescriptor`] (view/suggest/drive; live/completed).
//! - `GET    /s/{session_id}?st=<token>` — the **stable permalink** SSE route:
//!   resolves the token, forces the grantee's redacted scope, and reuses the M4
//!   viewer streaming path (live history+tail while running, recording replay
//!   after end).
//!
//! ## What is enforced vs. framework
//!
//! The **baseline** is enforced here: minting requires >= `operator`; the token
//! is bound to `(session_id, mode, scope, exp)` and a lower-mode token cannot
//! reach a higher-mode capability; external scopes force redaction with a
//! pre-mint preview; every mint/open/view/revoke is audited; the minted link
//! uses the M5-configured origin and fails closed on a bad external origin.
//!
//! The **effective-capability intersection with org context** is a *framework*
//! (`effective_capability`): per-mode drive/suggest **enforcement** lands with
//! M8/M9, and the [[Organizational-Context]] role grants it intersects with do
//! not exist yet (M3 confirmed). Likewise, the OSS server has **no owner-vs-
//! grantee RBAC identity** (`TenantContext` is tenant-only), so the caller's
//! workspace role and the grantee's org-context authority are read from request
//! headers as an explicit seam that a real identity resolver will replace. The
//! *decisions* those inputs feed (`WorkspaceRole::can_mint_share`,
//! `authorize_token`, `effective_capability`) are real and unit-tested.

use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, FsOperation, ShareGrantRecord,
    ShareGrantStore, TenantContext, TenantId,
};
use ah_rest_api_contract::sharing::{
    ApprovalPolicy, MintShareRequest, MintShareResponse, OrgContextAuthority, ShareGrant,
    ShareListResponse, ShareMode, SharePreviewResponse, ShareScope, SharedViewDescriptor,
    TokenClaims, TokenRejection, WorkspaceRole, authorize_token, check_mint, effective_capability,
    resolve_origins, visibility_preview,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::Sse,
};
use std::collections::HashMap;

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::{
    SessionSseStream, build_session_event_sse, require_tenant_session,
};
use crate::models::InternalSession;
use crate::state::AppState;

// ── Header seams (stand in for unbuilt RBAC / org-context identity) ──────────

/// Header the caller's workspace role is read from until the OSS server grows a
/// real owner-vs-grantee identity. Absent = `owner` (the tenant owns its own
/// sessions in single-user mode, so ordinary minting keeps working).
const HDR_WORKSPACE_ROLE: &str = "x-ah-workspace-role";
/// Header naming the minting owner (`ah_user_id`), when known.
const HDR_USER_ID: &str = "x-ah-user-id";
/// Org-context seam: the grantee is authenticated (signed in).
const HDR_AUTHENTICATED: &str = "x-ah-authenticated";
/// Org-context seam: the grantee resolves to a bound person.
const HDR_BOUND_IDENTITY: &str = "x-ah-bound-identity";
/// Org-context seam: the grantee's org role holds `task.steer` for the project.
const HDR_TASK_STEER: &str = "x-ah-task-steer";

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn header_bool(headers: &HeaderMap, name: &str) -> bool {
    header_str(headers, name).is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("yes")
    })
}

/// Resolve the caller's workspace role from the seam header (default `owner`).
fn caller_role(headers: &HeaderMap) -> ServerResult<WorkspaceRole> {
    match header_str(headers, HDR_WORKSPACE_ROLE) {
        None => Ok(WorkspaceRole::Owner),
        Some(raw) => WorkspaceRole::parse(raw)
            .ok_or_else(|| ServerError::BadRequest(format!("unknown workspace role {raw:?}"))),
    }
}

/// Resolve the grantee's org-context authority from the seam headers. Absent =
/// the conservative anonymous default (everything `false`), which the
/// intersection caps at `view`.
fn grantee_authority(headers: &HeaderMap) -> OrgContextAuthority {
    OrgContextAuthority {
        authenticated: header_bool(headers, HDR_AUTHENTICATED),
        bound_identity: header_bool(headers, HDR_BOUND_IDENTITY),
        holds_task_steer: header_bool(headers, HDR_TASK_STEER),
    }
}

// ── Conversions ──────────────────────────────────────────────────────────────

fn record_to_contract(rec: ShareGrantRecord) -> ShareGrant {
    ShareGrant {
        id: rec.id,
        session_id: rec.session_id,
        tenant_id: rec.tenant_id,
        created_by: rec.created_by,
        mode: ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View),
        scope: parse_scope(&rec.scope),
        expires_at: rec.expires_at,
        revoked_at: rec.revoked_at,
        max_drivers: rec.max_drivers,
        approval_policy: rec.approval_policy.as_deref().and_then(ApprovalPolicy::parse),
        created_at: rec.created_at,
    }
}

fn parse_scope(tag: &str) -> ShareScope {
    match tag {
        "anyone_with_link" => ShareScope::AnyoneWithLink,
        "signed_in" => ShareScope::SignedIn,
        _ => ShareScope::OrgMembers,
    }
}

fn scope_tag(scope: ShareScope) -> &'static str {
    match scope {
        ShareScope::AnyoneWithLink => "anyone_with_link",
        ShareScope::SignedIn => "signed_in",
        ShareScope::OrgMembers => "org_members",
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Whether a session is still live (not in a terminal status).
fn session_is_live(session: &InternalSession) -> bool {
    use ah_rest_api_contract::SessionStatus;
    !matches!(
        session.session.status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Stopped
    )
}

fn tenant_ctx_for(tenant_id: &str) -> TenantContext {
    match TenantId::new(tenant_id.to_string()) {
        Ok(id) => TenantContext::new(id),
        Err(_) => TenantContext::default(),
    }
}

// ── Origin resolution (M5) ───────────────────────────────────────────────────

fn share_local_port(state: &AppState) -> u16 {
    state.server_port.unwrap_or_else(|| state.config.bind_addr.port())
}

// ── Audit ────────────────────────────────────────────────────────────────────

/// Record a share lifecycle event (mint / open / view / revoke) with actor,
/// grant, time, and origin per `Session-Sharing.md` §"Access Control" (Audit).
#[allow(clippy::too_many_arguments)]
async fn audit_share(
    state: &AppState,
    tenant_ctx: &TenantContext,
    action: &str,
    session_id: &str,
    grant_id: &str,
    actor: Option<&str>,
    origin: Option<&str>,
    allowed: bool,
    reason: Option<String>,
) {
    let store = AuditEventStore::new(state.db.pool(), tenant_ctx);
    let event_type = match action {
        "mint" => AuditEventType::ResourceCreated,
        "revoke" => AuditEventType::ResourceDeleted,
        _ if !allowed => AuditEventType::AuthzFailure,
        _ => AuditEventType::ApiAccess,
    };
    let params = CreateAuditEventParams {
        session_id: Some(session_id.to_string()),
        timestamp: now_secs(),
        event_type,
        path: format!("share:{action}:{grant_id}"),
        operation: FsOperation::Other(action.to_string()),
        pid: 0,
        allowed,
        reason,
        details: Some(serde_json::json!({
            "action": action,
            "session_id": session_id,
            "grant_id": grant_id,
            "actor": actor,
            "origin": origin,
            "tenant_id": tenant_ctx.tenant_id().as_str(),
        })),
    };
    if let Err(err) = store.create(&params).await {
        tracing::warn!(error = %err, action, "failed to record share audit event");
    }
}

// ── Handlers ─────────────────────────────────────────────────────────────────

/// `POST /api/v1/sessions/{id}/shares` — mint a capability grant.
pub async fn mint_share(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
    Json(req): Json<MintShareRequest>,
) -> ServerResult<(StatusCode, Json<serde_json::Value>)> {
    // Baseline: minting requires >= operator on the workspace.
    let role = caller_role(&headers)?;
    if !role.can_mint_share() {
        audit_share(
            &state,
            &tenant_ctx,
            "mint",
            &session_id,
            "-",
            header_str(&headers, HDR_USER_ID),
            None,
            false,
            Some(format!("role {role:?} may not mint shares")),
        )
        .await;
        return Err(ServerError::Forbidden(format!(
            "minting a share requires at least operator on the workspace; caller holds {role:?}"
        )));
    }

    // The session must exist and belong to the caller's tenant.
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    // Resolve the configured origin (M5) and fail closed on a bad external one.
    let origins = resolve_origins(
        state.config.public_base_url.as_deref(),
        None,
        share_local_port(&state),
    )
    .map_err(|e| ServerError::Internal(format!("share origin misconfigured: {e}")))?;

    check_mint(origins.share_origin(), req.scope)
        .map_err(|e| ServerError::BadRequest(format!("cannot mint a {:?} link: {e}", req.scope)))?;

    // Forced-redaction preview for scopes broader than org_members.
    let preview = visibility_preview(req.scope);

    // Dry-run: return the preview without persisting a grant.
    let dry_run = params.get("dryRun").is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || params.get("dry_run").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if dry_run {
        return Ok((
            StatusCode::OK,
            Json(serde_json::to_value(SharePreviewResponse { preview }).unwrap()),
        ));
    }

    let created_by = header_str(&headers, HDR_USER_ID).map(str::to_string);
    let id = uuid::Uuid::new_v4().to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let created_at = now_secs();

    let new_grant = ah_local_db::NewShareGrant {
        id: id.clone(),
        session_id: session_id.clone(),
        tenant_id: tenant_ctx.tenant_id().as_str().to_string(),
        created_by: created_by.clone(),
        mode: req.mode.as_str().to_string(),
        scope: scope_tag(req.scope).to_string(),
        token: token.clone(),
        expires_at: req.expires_at,
        max_drivers: req.max_drivers,
        approval_policy: req.approval_policy.map(|p| p.as_str().to_string()),
        created_at,
    };

    let store = ShareGrantStore::new(state.db.pool());
    store
        .create(&new_grant)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to persist share grant: {e}")))?;

    let permalink = origins.permalink(&session_id, &token);

    audit_share(
        &state,
        &tenant_ctx,
        "mint",
        &session_id,
        &id,
        created_by.as_deref(),
        Some(origins.share_origin().as_str()),
        true,
        None,
    )
    .await;

    let grant = ShareGrant {
        id,
        session_id: session_id.clone(),
        tenant_id: tenant_ctx.tenant_id().as_str().to_string(),
        created_by,
        mode: req.mode,
        scope: req.scope,
        expires_at: req.expires_at,
        revoked_at: None,
        max_drivers: req.max_drivers,
        approval_policy: req.approval_policy,
        created_at,
    };

    let response = MintShareResponse {
        grant,
        token,
        permalink,
        preview,
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(response).unwrap()),
    ))
}

/// `GET /api/v1/sessions/{id}/shares` — list the session's grants (owner/operator).
pub async fn list_shares(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> ServerResult<Json<ShareListResponse>> {
    let role = caller_role(&headers)?;
    if !role.can_mint_share() {
        return Err(ServerError::Forbidden(format!(
            "listing shares requires at least operator on the workspace; caller holds {role:?}"
        )));
    }
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    let store = ShareGrantStore::new(state.db.pool());
    let rows = store
        .list_for_session(&session_id, tenant_ctx.tenant_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to list share grants: {e}")))?;
    let shares = rows.into_iter().map(record_to_contract).collect();
    Ok(Json(ShareListResponse { shares }))
}

/// `DELETE /api/v1/sessions/{id}/shares/{grant_id}` — revoke a grant.
pub async fn revoke_share(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, grant_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ServerResult<StatusCode> {
    let role = caller_role(&headers)?;
    if !role.can_mint_share() {
        return Err(ServerError::Forbidden(format!(
            "revoking a share requires at least operator on the workspace; caller holds {role:?}"
        )));
    }

    let store = ShareGrantStore::new(state.db.pool());
    let existing = store
        .get_for_tenant(&grant_id, tenant_ctx.tenant_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load share grant: {e}")))?;
    let existing = match existing {
        Some(g) if g.session_id == session_id => g,
        _ => return Err(ServerError::NotFound(format!("share grant {grant_id}"))),
    };

    let revoked = store
        .revoke(&grant_id, tenant_ctx.tenant_id().as_str(), now_secs())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to revoke share grant: {e}")))?;

    audit_share(
        &state,
        &tenant_ctx,
        "revoke",
        &session_id,
        &grant_id,
        header_str(&headers, HDR_USER_ID),
        None,
        true,
        (!revoked).then(|| "grant was already revoked".to_string()),
    )
    .await;

    let _ = existing;
    Ok(StatusCode::NO_CONTENT)
}

/// Resolve `st=<token>` for `session_id` at `requested_mode`, returning the
/// grant record on success. Fail-closed via [`authorize_token`].
async fn resolve_token(
    state: &AppState,
    session_id: &str,
    token: &str,
    requested_mode: ShareMode,
) -> ServerResult<ShareGrantRecord> {
    let store = ShareGrantStore::new(state.db.pool());
    let rec = store
        .get_by_token(token)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to resolve share token: {e}")))?
        .ok_or_else(|| ServerError::Forbidden("invalid share token".to_string()))?;

    let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);
    let claims = TokenClaims {
        session_id: &rec.session_id,
        mode: granted_mode,
        scope: parse_scope(&rec.scope),
        expires_at: rec.expires_at,
        revoked_at: rec.revoked_at,
    };
    authorize_token(&claims, session_id, requested_mode, now_secs()).map_err(reject_to_error)?;
    Ok(rec)
}

fn reject_to_error(rej: TokenRejection) -> ServerError {
    match rej {
        TokenRejection::SessionMismatch => {
            ServerError::Forbidden("share token does not authorize this session".to_string())
        }
        other => ServerError::Forbidden(other.to_string()),
    }
}

/// `GET /api/v1/shared/{session_id}?st=<token>` — resolve a permalink into the
/// scoped view descriptor.
pub async fn resolve_shared(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> ServerResult<Json<SharedViewDescriptor>> {
    let token = params
        .get("st")
        .map(String::as_str)
        .ok_or_else(|| ServerError::Forbidden("missing share token (st)".to_string()))?;

    // The mode the caller wants to exercise; a view token cannot reach a higher
    // mode (`authorize_token` → InsufficientMode → 403).
    let requested_mode =
        params.get("mode").and_then(|m| ShareMode::parse(m)).unwrap_or(ShareMode::View);

    let rec = resolve_token(&state, &session_id, token, requested_mode).await?;
    let grant_scope = parse_scope(&rec.scope);
    let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);

    // Drive/suggest are never anonymous: intersect the grant mode with the
    // grantee's org-context authority (framework; per-mode enforcement is M8/M9).
    let authority = grantee_authority(&headers);
    let effective = effective_capability(granted_mode, authority);

    // Resolve the session under the grant's owning tenant (the token is the
    // authorization; tenant comes from the grant, not the caller).
    let grant_tenant = tenant_ctx_for(&rec.tenant_id);
    let internal = require_tenant_session(&state, &grant_tenant, &session_id).await?;
    let live = session_is_live(&internal);

    // External scopes force redaction on the grantee stream.
    let redacted = grant_scope.is_external();

    audit_share(
        &state,
        &grant_tenant,
        "open",
        &session_id,
        &rec.id,
        header_str(&headers, HDR_USER_ID),
        None,
        true,
        None,
    )
    .await;

    Ok(Json(SharedViewDescriptor {
        session_id,
        mode: effective,
        scope: grant_scope,
        live,
        redacted,
    }))
}

/// `GET /s/{session_id}?st=<token>` — the stable permalink route. Resolves the
/// token, forces the grantee's redacted scope for external audiences, and reuses
/// the M4 viewer streaming path (live history+tail while running, recording
/// replay after end).
pub async fn stream_permalink(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> ServerResult<Sse<SessionSseStream>> {
    let token = params
        .get("st")
        .map(String::as_str)
        .ok_or_else(|| ServerError::Forbidden("missing share token (st)".to_string()))?;

    // Streaming is a view capability; a valid token of any mode authorizes it.
    let rec = resolve_token(&state, &session_id, token, ShareMode::View).await?;
    let grant_scope = parse_scope(&rec.scope);
    let grant_tenant = tenant_ctx_for(&rec.tenant_id);

    // Enforce tenant-session membership under the grant's tenant before we open
    // the stream (404 on an unknown / mismatched session).
    require_tenant_session(&state, &grant_tenant, &session_id).await?;

    let after = params.get("after").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    // External scopes force redaction; internal (org_members) grantees see the
    // unredacted stream.
    let redact = grant_scope.is_external();

    audit_share(
        &state,
        &grant_tenant,
        "view",
        &session_id,
        &rec.id,
        header_str(&headers, HDR_USER_ID),
        None,
        true,
        None,
    )
    .await;

    build_session_event_sse(&state, &session_id, after, redact).await
}
