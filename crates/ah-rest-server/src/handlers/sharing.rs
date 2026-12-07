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
//! The **effective-capability intersection with org context** is enforced via
//! `effective_capability`. The caller's workspace role and the grantee's
//! org-context authority are resolved **server-side** by
//! [`crate::grantee_resolver::GranteeResolver`], bound to the authenticated
//! principal + the merged `[org]` configuration — there is NO request-header
//! seam, so a client cannot self-certify its authority. The *decisions* those
//! inputs feed (`WorkspaceRole::can_mint_share`, `authorize_token`,
//! `effective_capability`) are real and unit-tested.

use ah_local_db::{
    AuditEventStore, AuditEventType, CreateAuditEventParams, FsOperation, ResolvedShareGrant,
    ShareGrantRecord, ShareGrantStore, TenantContext, TenantId,
};
use ah_rest_api_contract::sharing::{
    ApprovalPolicy, MintShareRequest, MintShareResponse, ShareGrant, ShareListResponse, ShareMode,
    SharePreviewResponse, ShareScope, SharedViewDescriptor, TokenClaims, TokenRejection,
    WorkspaceRole, authorize_token, check_mint, effective_capability, resolve_origins,
    visibility_preview,
};
// The joiner response DTOs live in the contract crate so the rest-client can
// deserialize them; re-export here to preserve the existing
// `ah_rest_server::handlers::sharing::{DriveJoinResponse, DriveMessageResponse}`
// paths. The wire shape is byte-identical (same camelCase fields).
use ah_rest_api_contract::redaction::{RedactionPolicy, external_share_policy};
pub use ah_rest_api_contract::sharing::{DriveJoinResponse, DriveMessageResponse};
use ah_rest_api_contract::{
    ContextInjectionTag, Participant, ParticipantKind, ParticipantOrigin, ParticipantState,
    ParticipantTransition, ParticipantTrust, SessionEvent, SessionRoster, render_join_announcement,
};
use ah_running_agent::SessionDeliverer;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::Sse,
};
use serde::Deserialize;
use std::collections::HashMap;

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::{
    SessionSseStream, build_session_event_sse, load_session_events, require_tenant_session,
    require_tenant_session_row,
};
use crate::middleware::tenant::RequestPrincipal;
use crate::models::InternalSession;
use crate::session_delivery::deliver_to_session_as;
use crate::share_metering::{ShareOpenEvent, ShareParticipantClass};
use crate::state::AppState;

// ── Attribution seam ─────────────────────────────────────────────────────────
//
// Authorization is resolved server-side (see the module docs); the only request
// header the share handlers still read is `x-ah-user-id`, and only for
// **attribution** (who to record as the actor / created_by when no authenticated
// principal is present). It never influences an authorization decision.

/// Header naming the acting user (`ah_user_id`), when known. Consulted only as
/// the actor-id attribution fallback when no authenticated principal is present.
const HDR_USER_ID: &str = "x-ah-user-id";

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

// ── Server-side authorization (org-context M3) ───────────────────────────────

/// The acting identity for a request: the authenticated principal's subject when
/// present, falling back to the `x-ah-user-id` attribution header (single-user
/// callers). `None` when neither is present.
fn actor_id(principal: &RequestPrincipal, headers: &HeaderMap) -> Option<String> {
    principal
        .0
        .as_ref()
        .map(|claims| claims.sub.clone())
        .or_else(|| header_str(headers, HDR_USER_ID).map(str::to_string))
}

/// Resolve the caller workspace role + grantee org-context authority for a
/// request against `session`'s workspace root, via the installed
/// [`crate::grantee_resolver::GranteeResolver`] (the authenticated principal +
/// the merged `[org]` configuration). No request header is consulted.
async fn resolve_grantee(
    state: &AppState,
    principal: &RequestPrincipal,
    tenant: &TenantContext,
    session: &InternalSession,
) -> (WorkspaceRole, ah_org_context::OrgContextAuthority2) {
    let workspace_root = std::path::Path::new(session.session.workspace.mount_path.as_str());
    let project = principal.0.as_ref().and_then(|claims| claims.project_id.as_deref());
    let (role, authority) = state
        .grantee_resolver
        .resolve(principal.0.as_ref(), tenant, project, Some(workspace_root))
        .await;

    // Org-Team OT3 AND-gate: when the session is TEAM-OWNED (its OT1 `team_id`
    // sub-scope is set), access additionally requires live membership in that
    // team. This is a SEPARATE restrict-only conjunct applied over the
    // org-context authority — it never widens it, and an org-level session
    // (`team_id IS NULL`) passes through unchanged (the common case today).
    let owning_team = ah_local_db::models::SessionStore::team_id_for_session(
        state.db.pool(),
        &session.session.id,
    )
    .await
    .ok()
    .flatten();
    let authority = crate::grantee_resolver::apply_team_membership_gate(
        &state.db,
        principal.0.as_ref(),
        tenant,
        owning_team.as_deref(),
        authority,
    )
    .await;
    (role, authority)
}

// ── Conversions ──────────────────────────────────────────────────────────────

fn record_to_contract(rec: ShareGrantRecord) -> ShareGrant {
    ShareGrant {
        id: rec.id,
        session_id: rec.session_id,
        org_id: rec.org_id,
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

/// Current wall-clock time in Unix milliseconds — the timestamp encoding used by
/// the recorded [`SessionEvent`] stream (roster transitions, join announcements).
fn now_millis() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// Whether a session is still live (not in a terminal status).
fn session_is_live(session: &InternalSession) -> bool {
    !session.session.status.is_terminal()
}

fn tenant_ctx_for(org_id: &str) -> TenantContext {
    match TenantId::new(org_id.to_string()) {
        Ok(id) => TenantContext::new(id),
        Err(_) => TenantContext::default(),
    }
}

// ── Origin resolution (M5) ───────────────────────────────────────────────────

fn share_local_port(state: &AppState) -> u16 {
    state.server_port.unwrap_or_else(|| state.config.bind_addr.port())
}

/// The configured share origin (`sharing.share-base-url` → `service-base-url` →
/// loopback default) as a string, for the audit `origin` field. Best-effort: a
/// misconfigured origin yields `None` rather than failing the read/stream path
/// (the mint path is where a bad origin fails closed).
fn resolved_share_origin(state: &AppState) -> Option<String> {
    resolve_origins(
        state.config.public_base_url.as_deref(),
        state.config.sharing.share_base_url.as_deref(),
        share_local_port(state),
    )
    .ok()
    .map(|o| o.share_origin().as_str().to_string())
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
            "org_id": tenant_ctx.org_id().as_str(),
        })),
    };
    if let Err(err) = store.create(&params).await {
        tracing::warn!(error = %err, action, "failed to record share audit event");
    }
}

// ── Metering + enforced-SSO seams (M11) ──────────────────────────────────────
//
// The OSS server invokes both seams on every external-share open but ships an
// inert default: `share_meter`/`grantee_sso_gate` are `None`, so metering is a
// no-op and grantee logins are permitted (one trust domain). The commercial
// `@agent-harbor/platform` package injects real implementations — concurrent
// viewer/driver metering for billing, and enforced-SSO / hosted identity on the
// grantee login. Those backends are deliberately NOT implemented here.

/// Build the [`ShareOpenEvent`] describing an external open of `rec`.
fn share_open_event(
    rec: &ResolvedShareGrant,
    actor: Option<&str>,
    mode: ShareMode,
    class: ShareParticipantClass,
) -> ShareOpenEvent {
    ShareOpenEvent {
        org_id: rec.org_id.clone(),
        session_id: rec.session_id.clone(),
        grant_id: rec.id.clone(),
        actor: actor.map(str::to_string),
        scope: parse_scope(&rec.scope),
        mode,
        class,
    }
}

/// Report an external viewer/driver open to the commercial metering seam. No-op
/// on the OSS build (`share_meter` is `None`).
async fn meter_share_open(state: &AppState, event: &ShareOpenEvent) {
    if let Some(meter) = state.share_meter.clone() {
        meter.record_open(event).await;
    }
}

/// Apply the enforced-SSO seam to a grantee login. Permits on the OSS build
/// (`grantee_sso_gate` is `None`). A denial from an installed gate maps to 403.
async fn enforce_grantee_sso(state: &AppState, event: &ShareOpenEvent) -> ServerResult<()> {
    if let Some(gate) = state.grantee_sso_gate.clone() {
        gate.check_grantee_login(event).await.map_err(ServerError::Forbidden)?;
    }
    Ok(())
}

// ── Handlers ─────────────────────────────────────────────────────────────────

/// `POST /api/v1/sessions/{id}/shares` — mint a capability grant.
pub async fn mint_share(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    Extension(principal): Extension<RequestPrincipal>,
    headers: HeaderMap,
    Json(req): Json<MintShareRequest>,
) -> ServerResult<(StatusCode, Json<serde_json::Value>)> {
    // The session must exist and belong to the caller's tenant. Resolved first so
    // its workspace root is available for the org-context authority resolution.
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id, "mint_share").await?;

    // Baseline: minting requires >= operator on the workspace. The caller's role
    // is resolved server-side from the authenticated principal + org context.
    let (role, _authority) = resolve_grantee(&state, &principal, &tenant_ctx, &internal).await;
    let actor = actor_id(&principal, &headers);
    if !role.can_mint_share() {
        audit_share(
            &state,
            &tenant_ctx,
            "mint",
            &session_id,
            "-",
            actor.as_deref(),
            None,
            false,
            Some(format!("role {role:?} may not mint shares")),
        )
        .await;
        return Err(ServerError::Forbidden(format!(
            "minting a share requires at least operator on the workspace; caller holds {role:?}"
        )));
    }

    // Resolve the configured origin (M5) and fail closed on a bad external one.
    let origins = resolve_origins(
        state.config.public_base_url.as_deref(),
        state.config.sharing.share_base_url.as_deref(),
        share_local_port(&state),
    )
    .map_err(|e| ServerError::Internal(format!("share origin misconfigured: {e}")))?;

    check_mint(origins.share_origin(), req.scope)
        .map_err(|e| ServerError::BadRequest(format!("cannot mint a {:?} link: {e}", req.scope)))?;

    // Tenant / operator scope ceiling (Session-Sharing M11, `Session-Sharing.md`
    // §"Access Control" → "Scope ceiling by tenant policy"). `sharing.max-scope`
    // is the broadest audience an operator permits on this server; a mint of a
    // broader scope is refused. Because the narrowest `default-scope` is what the
    // Share control pre-selects, *Anyone with the link* is never a default — it is
    // an explicit opt-in the operator must both allow (`max-scope`) and the user
    // must deliberately choose. When `max-scope` is unset there is no operator
    // ceiling (a single-server OSS deployment has one trust domain); the hosted
    // per-tenant `share_policy` (default ceiling *Signed-in users*) is a
    // commercial overlay layered on this OSS-enforced baseline.
    if let Some(ceiling) = state.config.sharing.max_scope {
        if req.scope > ceiling {
            audit_share(
                &state,
                &tenant_ctx,
                "mint",
                &session_id,
                "-",
                actor.as_deref(),
                Some(origins.share_origin().as_str()),
                false,
                Some(format!(
                    "scope {:?} exceeds the configured share_policy ceiling {ceiling:?}",
                    req.scope
                )),
            )
            .await;
            return Err(ServerError::Forbidden(format!(
                "share scope {:?} exceeds this server's sharing.max-scope ceiling of {ceiling:?}; \
                 broadening it (e.g. enabling \"Anyone with the link\") is an explicit operator \
                 opt-in",
                req.scope
            )));
        }
    }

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

    let created_by = actor.clone();
    let id = uuid::Uuid::new_v4().to_string();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let created_at = now_secs();

    let new_grant = ah_local_db::NewShareGrant {
        id: id.clone(),
        session_id: session_id.clone(),
        org_id: tenant_ctx.org_id().as_str().to_string(),
        created_by: created_by.clone(),
        mode: req.mode.as_str().to_string(),
        scope: scope_tag(req.scope).to_string(),
        token: token.clone(),
        expires_at: req.expires_at,
        max_drivers: req.max_drivers,
        approval_policy: req.approval_policy.map(|p| p.as_str().to_string()),
        created_at,
    };

    let store = ShareGrantStore::new(state.db.as_ref());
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
        org_id: tenant_ctx.org_id().as_str().to_string(),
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
    Extension(principal): Extension<RequestPrincipal>,
) -> ServerResult<Json<ShareListResponse>> {
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id, "list_shares").await?;
    let (role, _authority) = resolve_grantee(&state, &principal, &tenant_ctx, &internal).await;
    if !role.can_mint_share() {
        return Err(ServerError::Forbidden(format!(
            "listing shares requires at least operator on the workspace; caller holds {role:?}"
        )));
    }

    let store = ShareGrantStore::new(state.db.as_ref());
    let rows = store
        .list_for_session(&session_id, tenant_ctx.org_id().as_str())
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
    Extension(principal): Extension<RequestPrincipal>,
    headers: HeaderMap,
) -> ServerResult<StatusCode> {
    // Confirm the session belongs to the caller's tenant (and get its workspace
    // root for the org-context role resolution) before authorizing the revoke.
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id, "revoke_share").await?;
    let (role, _authority) = resolve_grantee(&state, &principal, &tenant_ctx, &internal).await;
    if !role.can_mint_share() {
        return Err(ServerError::Forbidden(format!(
            "revoking a share requires at least operator on the workspace; caller holds {role:?}"
        )));
    }

    let store = ShareGrantStore::new(state.db.as_ref());
    let existing = store
        .get_for_tenant(&grant_id, tenant_ctx.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to load share grant: {e}")))?;
    let existing = match existing {
        Some(g) if g.session_id == session_id => g,
        _ => return Err(ServerError::NotFound(format!("share grant {grant_id}"))),
    };

    let revoked = store
        .revoke(&grant_id, tenant_ctx.org_id().as_str(), now_secs())
        .await
        .map_err(|e| ServerError::Internal(format!("failed to revoke share grant: {e}")))?;

    let origin = resolved_share_origin(&state);
    audit_share(
        &state,
        &tenant_ctx,
        "revoke",
        &session_id,
        &grant_id,
        actor_id(&principal, &headers).as_deref(),
        origin.as_deref(),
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
) -> ServerResult<ResolvedShareGrant> {
    // The permalink's `(session_id, token)` pair is the whole lookup key: the
    // store (on hosted PostgreSQL, the SECURITY DEFINER resolver) returns only
    // a live grant bound to BOTH, so an unknown, revoked or expired token, or a
    // valid token presented for another session, all resolve to nothing and
    // are refused alike, without revealing which.
    let store = ShareGrantStore::new(state.db.as_ref());
    let rec = store
        .resolve_for_session(session_id, token)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to resolve share token: {e}")))?
        .ok_or_else(|| ServerError::Forbidden("invalid share token".to_string()))?;

    // Mode (and, as defense in depth, session and expiry) stay enforced by
    // the pure fail-closed authorization.
    let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);
    let claims = TokenClaims {
        session_id: &rec.session_id,
        mode: granted_mode,
        scope: parse_scope(&rec.scope),
        expires_at: rec.expires_at,
        revoked_at: None,
    };
    authorize_token(&claims, session_id, requested_mode, now_secs()).map_err(reject_to_error)?;
    Ok(rec)
}

/// Resolve an external `st` share token for a read-only **viewer** surface —
/// the follower recording RPCs (`recording/moments`, `recording/seek`) and the
/// M4 completed-view builders (`/diff`, `/snapshots`, `/conversation`,
/// `/files`) — reusing [`resolve_token`], the same fail-closed token
/// authorization the SSE permalink uses (revoked / expired / session-mismatch
/// all reject). Returns the grant's OWNING tenant context and the
/// [`RedactionPolicy`] derived from the grant scope, exactly like
/// [`stream_permalink`]: external scope ⇒ [`RedactionPolicy::SecretsOnly`] (or
/// [`RedactionPolicy::ContentCategory`] when the operator opted extra categories
/// in via `sharing.redact-categories`), internal ⇒ [`RedactionPolicy::None`].
///
/// The scope decision comes from the grant record (server-side), so a client
/// cannot pass a param to downgrade redaction. Streaming/replay is a view
/// capability, so a valid token of any mode authorizes it (resolved at
/// [`ShareMode::View`]).
///
/// Callers authorize the resource (session membership / snapshot access) under
/// the returned OWNING tenant, not the caller's own tenant — the token is the
/// authorization.
pub(crate) async fn resolve_share_view_policy(
    state: &AppState,
    session_id: &str,
    token: &str,
) -> ServerResult<(TenantContext, RedactionPolicy)> {
    let rec = resolve_token(state, session_id, token, ShareMode::View).await?;
    let grant_scope = parse_scope(&rec.scope);
    let grant_tenant = tenant_ctx_for(&rec.org_id);
    // External ⇒ secrets-only by default, or content-category when the operator
    // opted in (`sharing.redact-categories`); internal ⇒ None (owner invariant).
    let policy = external_share_policy(&state.config.sharing, grant_scope.is_external());
    Ok((grant_tenant, policy))
}

/// Query extractor carrying only the optional `?st=<token>` share token. Used
/// alongside a handler's typed `Query` (axum re-parses the full query string per
/// extractor; the typed query ignores the unknown `st` field, and this ignores
/// the rest). This is the single param every read-only viewer handler consults
/// to detect an external grant.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ShareTokenQuery {
    /// The capability share token minted by `POST /sessions/{id}/shares`.
    #[serde(default)]
    pub st: Option<String>,
}

/// The shared scope-resolution seam every session-scoped read-only viewer
/// surface (`/diff`, `/conversation`, `/files`, and `/snapshots` filtered by a
/// session) routes through so `?st=` is honored identically.
///
/// - With an external `?st=<token>` grant present, the grant IS the
///   authorization: its OWNING tenant + the un-downgradable external
///   [`RedactionPolicy`] are returned. The caller then authorizes the resource
///   (`require_tenant_session` / snapshot access) under that returned tenant —
///   exactly like [`stream_permalink`] / the recording RPCs.
/// - With no token, the caller's own tenant + [`RedactionPolicy::None`] are
///   returned (the owner path, byte-identical and zero-overhead).
pub(crate) async fn resolve_share_view_scope(
    state: &AppState,
    session_id: &str,
    st_token: Option<&str>,
    tenant_ctx: &TenantContext,
) -> ServerResult<(TenantContext, RedactionPolicy)> {
    match st_token {
        Some(token) => resolve_share_view_policy(state, session_id, token).await,
        None => Ok((tenant_ctx.clone(), RedactionPolicy::None)),
    }
}

/// Resolve `?st=` for a snapshot addressed by ID (`GET /snapshots/{id}`,
/// `/snapshots/{id}/diff`). Unlike the session-path surfaces, the grant's
/// session is not in the request — it is derived from each snapshot's own
/// `session_id` metadata. Every referenced snapshot MUST belong to the token's
/// granted session (fail-closed `SessionMismatch` otherwise), so a per-session
/// external grant cannot fan out to the tenant's other sessions' snapshots. On
/// success returns the grant's OWNING tenant + external policy; the caller then
/// authorizes snapshot access under that tenant.
pub(crate) async fn resolve_snapshot_share_scope(
    state: &AppState,
    snapshot_ids: &[&str],
    token: &str,
) -> ServerResult<(TenantContext, RedactionPolicy)> {
    let mut resolved: Option<(TenantContext, RedactionPolicy)> = None;
    for id in snapshot_ids {
        // The snapshot's own session is the session the grant must authorize.
        let meta = state.agentharborfs_snapshots.get_snapshot(id)?;
        let session_id = meta.session_id.as_deref().ok_or_else(|| {
            ServerError::Forbidden(
                "share token does not authorize this snapshot (no session)".to_string(),
            )
        })?;
        let scope = resolve_share_view_policy(state, session_id, token).await?;
        resolved = Some(scope);
    }
    resolved.ok_or_else(|| ServerError::BadRequest("no snapshot to authorize".to_string()))
}

fn reject_to_error(rej: TokenRejection) -> ServerError {
    match rej {
        TokenRejection::SessionMismatch => {
            ServerError::Forbidden("share token does not authorize this session".to_string())
        }
        other => ServerError::Forbidden(other.to_string()),
    }
}

/// The longest share description, in characters.
const SHARE_DESCRIPTION_CHARS: usize = 120;

/// A session's description for its share descriptor: the first non-empty
/// line of its task prompt, cut to [`SHARE_DESCRIPTION_CHARS`]; `None` for an
/// empty prompt. The joiner makes it safe to print; this only bounds it.
fn share_description(prompt: &str) -> Option<String> {
    let line = prompt.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.chars().take(SHARE_DESCRIPTION_CHARS).collect())
}

/// `GET /api/v1/shared/{session_id}?st=<token>` — resolve a permalink into the
/// scoped view descriptor.
pub async fn resolve_shared(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    Extension(principal): Extension<RequestPrincipal>,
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

    // Resolve the session under the grant's owning tenant (the token is the
    // authorization; tenant comes from the grant, not the caller).
    let grant_tenant = tenant_ctx_for(&rec.org_id);
    let internal =
        require_tenant_session(&state, &grant_tenant, &session_id, "resolve_shared").await?;
    let live = session_is_live(&internal);

    // Drive/suggest are never anonymous: intersect the grant mode with the
    // grantee's org-context authority resolved server-side from the authenticated
    // principal (framework; per-mode enforcement is M8/M9).
    let (_role, authority) = resolve_grantee(&state, &principal, &grant_tenant, &internal).await;
    let effective = effective_capability(granted_mode, authority.to_org_authority());

    // External scopes force redaction on the grantee stream.
    let redacted = grant_scope.is_external();

    // Enforced-SSO seam (M11): gate the grantee login (no-op on OSS).
    let actor = actor_id(&principal, &headers);
    let open = share_open_event(
        &rec,
        actor.as_deref(),
        effective,
        ShareParticipantClass::Viewer,
    );
    enforce_grantee_sso(&state, &open).await?;

    let origin = resolved_share_origin(&state);
    audit_share(
        &state,
        &grant_tenant,
        "open",
        &session_id,
        &rec.id,
        actor.as_deref(),
        origin.as_deref(),
        true,
        None,
    )
    .await;

    // What a joiner shows when it asks before steering (`specs/Intents.md`
    // § Joining a shared session to drive it): the first line of the task
    // prompt, never for a redacted (external) grant.
    let description =
        (!redacted).then(|| share_description(&internal.session.task.prompt)).flatten();

    Ok(Json(SharedViewDescriptor {
        session_id,
        mode: effective,
        scope: grant_scope,
        live,
        redacted,
        description,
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
    let grant_tenant = tenant_ctx_for(&rec.org_id);

    // Enforce tenant-session membership under the grant's tenant before we open
    // the stream (404 on an unknown / mismatched session).
    require_tenant_session_row(&state, &grant_tenant, &session_id).await?;

    let after = super::sessions::session_event_resume_cursor(&params, &headers)?;
    // External scopes force redaction server-side; internal (org_members)
    // grantees see the unredacted stream. This scope is decided from the grant
    // record (resolved from the `st` capability token), so a client cannot
    // downgrade an external share to the owner (`None`) policy. An operator may
    // extend the external scrub beyond secrets via `sharing.redact-categories`.
    let redact = external_share_policy(&state.config.sharing, grant_scope.is_external());

    // Enforced-SSO + metering seams (M11): gate the grantee login (no-op on OSS)
    // and report the viewer open to the metering seam (no-op on OSS).
    let actor = header_str(&headers, HDR_USER_ID);
    let open = share_open_event(&rec, actor, ShareMode::View, ShareParticipantClass::Viewer);
    enforce_grantee_sso(&state, &open).await?;
    meter_share_open(&state, &open).await;

    let origin = resolved_share_origin(&state);
    audit_share(
        &state,
        &grant_tenant,
        "view",
        &session_id,
        &rec.id,
        actor,
        origin.as_deref(),
        true,
        None,
    )
    .await;

    build_session_event_sse(&state, &session_id, after, redact, None).await
}

// ── Collaborative Driving (M8) ───────────────────────────────────────────────
//
// A **Drive** grant turns each authenticated grantee into an attributed
// co-driving participant (`Session-Sharing.md` §"Collaborative Driving"):
//
// - Opening a drive link (`POST /shared/{id}/join?st=`) adds the grantee to the
//   roster as a `Collaborator` and emits the join announcement (M1). Drive is
//   never anonymous and requires the grantee's org-context `task.steer` grant
//   (via the M6 header seams); a grantee lacking it is **capped at suggest** —
//   for M8 we refuse drive input with a clear error and defer the suggestion
//   queue itself to M9.
// - A co-driver's message (`POST /shared/{id}/drive?st=`) is delivered through
//   the M0 [`Session::deliver_as`] path (via [`deliver_to_session_as`]) so it
//   reaches the agent framed `[from: Bob (guest)]` and is recorded — ordered
//   through the same durable inbox, with an optional `max_drivers` cap.
// - Owner authority: a driver the owner **downgraded** (Untrusted) or
//   **removed** (Left) via the M7 participant PATCH/DELETE endpoints can no
//   longer steer — their drive input is refused. A grant never exceeds the
//   owner's access and ends with it (revoke / expiry via [`resolve_token`]).

/// Request body for `POST /api/v1/shared/{session_id}/drive?st=<token>`.
#[derive(Debug, Clone, Deserialize)]
pub struct DriveMessageRequest {
    /// The co-driver's message to steer the agent with.
    pub message: String,
    /// Optional display-name override for the attribution header. Defaults to
    /// the grantee's id.
    #[serde(default, rename = "displayName", alias = "display_name")]
    pub display_name: Option<String>,
}

/// Build the `Collaborator` participant for a drive grantee.
fn collaborator_participant(grantee_id: &str, display_name: Option<&str>) -> Participant {
    Participant {
        participant_id: grantee_id.to_string(),
        kind: ParticipantKind::Collaborator,
        display_name: display_name.map(str::to_string).unwrap_or_else(|| grantee_id.to_string()),
        ah_user_id: Some(grantee_id.to_string()),
        trust: ParticipantTrust::Trusted,
        origin: ParticipantOrigin::default(),
    }
}

/// Resolve a drive token and authorize the grantee to steer directly.
///
/// Fail-closed order: the token must grant **drive** (a lower-mode token is
/// rejected by [`resolve_token`] with `InsufficientMode`); the grantee must be
/// authenticated (drive is never anonymous — an authenticated id is required);
/// and the org-context intersection ([`effective_capability`]) must yield
/// `drive` (i.e. the grantee's role holds `task.steer`). A grantee capped at
/// `suggest` is refused here — the suggestion queue itself lands with M9.
async fn authorize_drive(
    state: &AppState,
    session_id: &str,
    principal: &RequestPrincipal,
    headers: &HeaderMap,
    params: &HashMap<String, String>,
) -> ServerResult<(ResolvedShareGrant, String, TenantContext, InternalSession)> {
    let token = params
        .get("st")
        .map(String::as_str)
        .ok_or_else(|| ServerError::Forbidden("missing share token (st)".to_string()))?;

    // Fail-closed: a view/suggest token cannot reach drive.
    let rec = resolve_token(state, session_id, token, ShareMode::Drive).await?;
    let grant_tenant = tenant_ctx_for(&rec.org_id);

    // Resolve the session under the grant's owning tenant (its workspace root is
    // the org-context source; the InternalSession is returned so callers reuse it).
    let internal =
        require_tenant_session(state, &grant_tenant, session_id, "authorize_drive").await?;

    // Drive is never anonymous: an authenticated grantee identity is required.
    let grantee_id = actor_id(principal, headers).ok_or_else(|| {
        ServerError::Forbidden(
            "drive requires an authenticated grantee (no bound identity on the request)"
                .to_string(),
        )
    })?;

    // Intersect the grant mode with the grantee's org-context authority resolved
    // server-side from the authenticated principal. Drive requires a bound
    // identity holding `task.steer`; otherwise it caps at suggest and drive input
    // is refused (M9 owns the suggestion queue).
    let granted_mode = ShareMode::parse(&rec.mode).unwrap_or(ShareMode::View);
    let (_role, authority) = resolve_grantee(state, principal, &grant_tenant, &internal).await;
    let effective = effective_capability(granted_mode, authority.to_org_authority());
    if effective != ShareMode::Drive {
        audit_share(
            state,
            &grant_tenant,
            "drive",
            session_id,
            &rec.id,
            Some(&grantee_id),
            None,
            false,
            Some("grantee lacks org-context task.steer; capped at suggest".to_string()),
        )
        .await;
        return Err(ServerError::Forbidden(
            "drive requires the grantee's org-context task.steer grant; this grantee is capped at \
             suggest (their input would be recorded as a suggestion — the suggestion queue lands \
             with M9)"
                .to_string(),
        ));
    }

    // Enforced-SSO seam (M11): a drive grantee's login is gated on hosted
    // deployments (no-op on OSS — one trust domain).
    let open = share_open_event(
        &rec,
        Some(&grantee_id),
        effective,
        ShareParticipantClass::Driver,
    );
    enforce_grantee_sso(state, &open).await?;

    Ok((rec, grantee_id, grant_tenant, internal))
}

/// Enforce the grant's optional `max_drivers` cap when a *new* driver joins.
/// Existing drivers (already on the roster) are unaffected.
fn enforce_max_drivers(
    roster: &SessionRoster,
    rec: &ResolvedShareGrant,
    grantee_id: &str,
) -> ServerResult<()> {
    if let Some(cap) = rec.max_drivers {
        let active = roster
            .participants
            .iter()
            .filter(|e| {
                e.participant.kind == ParticipantKind::Collaborator
                    && e.state != ParticipantState::Left
                    && e.participant.trust == ParticipantTrust::Trusted
                    && e.participant.participant_id != grantee_id
            })
            .count() as i64;
        if active >= cap {
            return Err(ServerError::Forbidden(format!(
                "drive link is at its concurrency cap (max_drivers = {cap})"
            )));
        }
    }
    Ok(())
}

/// `POST /api/v1/shared/{session_id}/join?st=<token>` — open a **drive** link.
///
/// Adds the authenticated grantee to the roster as a `Collaborator` and emits
/// the join announcement (M1) so the agent knows a new co-driver can now send
/// messages. Idempotent: re-opening a link the grantee already joined does not
/// re-announce.
pub async fn join_shared_drive(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    Extension(principal): Extension<RequestPrincipal>,
    headers: HeaderMap,
) -> ServerResult<Json<DriveJoinResponse>> {
    let (rec, grantee_id, grant_tenant, _internal) =
        authorize_drive(&state, &session_id, &principal, &headers, &params).await?;

    let participant =
        collaborator_participant(&grantee_id, params.get("displayName").map(String::as_str));

    // Is the grantee already actively on the roster?
    let events = load_session_events(&state, &session_id, "sharing_join").await;
    let roster = SessionRoster::from_events(&events);
    let already = roster
        .get(&grantee_id)
        .map(|e| e.state != ParticipantState::Left)
        .unwrap_or(false);

    let announcement = render_join_announcement(&participant);
    if !already {
        // Owner authority + concurrency cap apply to a *new* driver.
        enforce_max_drivers(&roster, &rec, &grantee_id)?;
        let ts = now_millis();
        state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::participant(&participant, ParticipantTransition::Joined, ts),
            )
            .await?;
        state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::context_injection(
                    ContextInjectionTag::ParticipantJoined,
                    Some(&grantee_id),
                    announcement.clone(),
                    ts,
                ),
            )
            .await?;
    }

    // Metering seam (M11): report the driver open (no-op on OSS).
    let open = share_open_event(
        &rec,
        Some(&grantee_id),
        ShareMode::Drive,
        ShareParticipantClass::Driver,
    );
    meter_share_open(&state, &open).await;

    let origin = resolved_share_origin(&state);
    audit_share(
        &state,
        &grant_tenant,
        "open",
        &session_id,
        &rec.id,
        Some(&grantee_id),
        origin.as_deref(),
        true,
        None,
    )
    .await;

    Ok(Json(DriveJoinResponse {
        session_id,
        participant_id: grantee_id,
        mode: ShareMode::Drive,
        joined: !already,
        announcement,
    }))
}

/// `POST /api/v1/shared/{session_id}/drive?st=<token>` — a co-driver steers the
/// agent.
///
/// The message is delivered through the M0 [`Session::deliver_as`] path (via
/// [`deliver_to_session_as`]) with a `Collaborator` sender, so it reaches the
/// agent framed `[from: Bob (guest)]`, is recorded on the session, and is
/// ordered through the same durable inbox. Owner authority is enforced: a driver
/// the owner downgraded (Untrusted) or removed (Left) can no longer steer.
pub async fn drive_shared(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    Extension(principal): Extension<RequestPrincipal>,
    headers: HeaderMap,
    Json(req): Json<DriveMessageRequest>,
) -> ServerResult<Json<DriveMessageResponse>> {
    let message = req.message.trim().to_string();
    if message.is_empty() {
        return Err(ServerError::BadRequest(
            "drive message cannot be empty".to_string(),
        ));
    }

    let (rec, grantee_id, grant_tenant, internal) =
        authorize_drive(&state, &session_id, &principal, &headers, &params).await?;

    let participant = collaborator_participant(&grantee_id, req.display_name.as_deref());

    // Owner authority: a downgraded / removed driver may not steer (M7 Manage
    // panel Remove/Downgrade are the durable roster edits this reads).
    let events = load_session_events(&state, &session_id, "sharing_drive").await;
    let roster = SessionRoster::from_events(&events);
    let first_appearance = match roster.get(&grantee_id) {
        Some(entry) => {
            if entry.state == ParticipantState::Left {
                audit_share(
                    &state,
                    &grant_tenant,
                    "drive",
                    &session_id,
                    &rec.id,
                    Some(&grantee_id),
                    None,
                    false,
                    Some("driver was removed by the owner".to_string()),
                )
                .await;
                return Err(ServerError::Forbidden(
                    "drive capability was removed by the owner".to_string(),
                ));
            }
            if entry.participant.trust == ParticipantTrust::Untrusted {
                audit_share(
                    &state,
                    &grant_tenant,
                    "drive",
                    &session_id,
                    &rec.id,
                    Some(&grantee_id),
                    None,
                    false,
                    Some("driver was downgraded by the owner".to_string()),
                )
                .await;
                return Err(ServerError::Forbidden(
                    "drive capability was downgraded by the owner; this participant may no longer \
                     steer directly"
                        .to_string(),
                ));
            }
            false
        }
        None => {
            enforce_max_drivers(&roster, &rec, &grantee_id)?;
            true
        }
    };

    // On the grantee's first appearance, emit the system join announcement so
    // the agent's context reflects the new co-driver before their first message
    // (the roster `Joined` transition itself rides the deliver_as path below).
    if first_appearance {
        state
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::context_injection(
                    ContextInjectionTag::ParticipantJoined,
                    Some(&grantee_id),
                    render_join_announcement(&participant),
                    now_millis(),
                ),
            )
            .await?;
    }

    // Ordered, attributed delivery through the durable inbox / deliver_as.
    deliver_to_session_as(
        state.session_store.clone(),
        state.task_controller.clone(),
        None,
        &session_id,
        internal.session.status,
        &message,
        SessionDeliverer::Human,
        Some(participant.clone()),
    )
    .await?;

    // Metering seam (M11): report the driver steering open (no-op on OSS).
    let open = share_open_event(
        &rec,
        Some(&grantee_id),
        ShareMode::Drive,
        ShareParticipantClass::Driver,
    );
    meter_share_open(&state, &open).await;

    let origin = resolved_share_origin(&state);
    audit_share(
        &state,
        &grant_tenant,
        "drive",
        &session_id,
        &rec.id,
        Some(&grantee_id),
        origin.as_deref(),
        true,
        None,
    )
    .await;

    Ok(Json(DriveMessageResponse {
        session_id,
        accepted: true,
        attribution: participant.attribution_header(),
        participant_id: participant.participant_id,
        mode: ShareMode::Drive,
    }))
}
