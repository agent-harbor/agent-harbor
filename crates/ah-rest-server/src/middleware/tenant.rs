// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant isolation middleware for multi-tenant REST API.
//!
//! This middleware implements tenant resolution based on deployment mode:
//!
//! - **Single-User Mode** (default for SQLite): No JWT required, all requests
//!   automatically use the default tenant (tenant zero). This is the safety
//!   guardrail that prevents unauthenticated access to any tenant other than
//!   the default.
//!
//! - **Multi-Tenant Mode** (default for PostgreSQL): JWT required, tenant ID
//!   is extracted from the `org_id` claim. Requests without valid JWT are
//!   rejected with 401 Unauthorized. Requests with JWT but missing org_id
//!   claim are rejected with 403 Forbidden.
//!
//! # Security Model
//!
//! The middleware injects [`TenantContext`] into request extensions. All handlers
//! that access tenant-scoped data MUST extract this context and pass it to Store
//! operations. The Store layer then enforces tenant isolation at the database level.
//!
//! # Usage
//!
//! The middleware is applied at the server level in `server.rs`:
//!
//! ```ignore
//! let tenant_layer = TenantLayer::new(TenantMiddlewareConfig {
//!     deployment_mode: config.deployment_mode,
//!     auth_config: auth_config.clone(),
//! });
//!
//! let app = Router::new()
//!     .nest("/api/v1", api_routes)
//!     .layer(tenant_layer);
//! ```
//!
//! In handlers, extract TenantContext from extensions:
//!
//! ```ignore
//! async fn list_tasks(
//!     Extension(tenant_ctx): Extension<TenantContext>,
//!     State(state): State<AppState>,
//! ) -> Result<Json<TaskList>, ServerError> {
//!     let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);
//!     let tasks = task_store.list(&Default::default()).await?;
//!     Ok(Json(tasks))
//! }
//! ```

use crate::auth::{AuthConfig, Claims};
use crate::config::DeploymentMode;
use crate::sdk_auth::SdkTokenIssuer;
use crate::state::HostedPlatformStore;
use ah_local_db::{TeamContext, TeamId, TenantContext, TenantId};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

// Must match `handlers::hosted_platform::HOSTED_SESSION_COOKIE`: the harness
// session cookie is `__Host-`-prefixed to honour the production cookie
// security contract (Secure + Path=/ + no Domain).
const HOSTED_SESSION_COOKIE: &str = "__Host-ah_hosted_session";
/// The hosted harness's browser session cookie, for the hosted person
/// credential (`crate::person_passkey`), which binds a confirmation to it.
pub(crate) const HOSTED_SESSION_COOKIE_NAME: &str = HOSTED_SESSION_COOKIE;
const HOSTED_CSRF_HEADER: &str = "x-csrf-token";
/// Browser-selected team. This is an untrusted routing hint: the real hosted
/// cookie resolver re-authorizes it against live team AND organization
/// memberships before constructing either request context.
const SELECTED_TEAM_HEADER: &str = "x-ah-team";
/// Native browser transports (EventSource, WebSocket, and navigation/download)
/// cannot attach custom headers. This reserved, non-secret query parameter is
/// therefore the query-form twin of [`SELECTED_TEAM_HEADER`].
const SELECTED_TEAM_QUERY_PARAM: &str = "__ah_selected_team";
/// OSS-edition cooperative user attribution header (Remote-Mode M2). In
/// `DeploymentMode::SingleUser` a request may carry `X-User-Id: <user_id>` to
/// attribute the task/feedback it creates to a named user without a full
/// multi-tenant identity provider. This is a COOPERATIVE hint, not an
/// authenticated credential: it is only honoured in single-user mode (where the
/// tenant is already fixed to tenant-zero) and never widens tenant isolation.
/// See `specs/Remote-Mode.md` §3.1.
const USER_ID_HEADER: &str = "x-user-id";

/// Authenticated identity accompanying a resolved tenant. The tenant remains
/// the data-isolation boundary; handlers for privileged organization actions
/// additionally require the authoritative membership role carried here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthenticatedTenantPrincipal {
    pub user_id: Option<String>,
    pub role: Option<String>,
}

impl AuthenticatedTenantPrincipal {
    /// Whether this request may address resources explicitly owned by the
    /// organization rather than by an active team.
    ///
    /// Hosted organization membership carries an authoritative role. A missing
    /// role grants nothing: single-user/local requests are assigned the explicit
    /// owner role above, while an SDK or upstream context must not acquire
    /// organization-level authority merely because no role was resolved.
    pub fn can_access_org_level_resources(&self) -> bool {
        matches!(self.role.as_deref(), Some("owner" | "operator"))
    }
}

/// Apply the intra-organization team gate to an authoritative nullable
/// resource scope. Team-owned resources require the exact selected team;
/// organization-level resources require separately resolved organization
/// authority. Neither a missing team nor a missing role widens access.
pub(crate) fn request_can_access_team_scope(
    team_ctx: &TeamContext,
    include_org_level: bool,
    owning_team: Option<&str>,
) -> bool {
    match owning_team {
        Some(owning_team) => {
            team_ctx.team().is_some_and(|selected| selected.as_str() == owning_team)
        }
        None => include_org_level,
    }
}

/// The validated JWT [`Claims`] for the request, when the credential that
/// resolved the tenant was a Bearer JWT (`None` for single-user, SDK-token, and
/// hosted-cookie flows, which carry no JWT claims).
///
/// Inserted into request extensions by [`tenant_middleware`] alongside
/// [`TenantContext`] and [`AuthenticatedTenantPrincipal`], and extracted by the
/// share handlers so the server-side `GranteeResolver` can bind authorization to
/// the authenticated principal instead of request headers (org-context M3).
#[derive(Clone, Debug, Default)]
pub struct RequestPrincipal(pub Option<Claims>);

/// Configuration for the tenant middleware.
#[derive(Clone)]
pub struct TenantMiddlewareConfig {
    /// Deployment mode determines authentication requirements.
    pub deployment_mode: DeploymentMode,
    /// Authentication configuration for JWT validation.
    pub auth_config: AuthConfig,
    /// Hosted browser session store used for cookie-authenticated hosted routes.
    pub hosted_platform: Option<Arc<HostedPlatformStore>>,
    /// Forced-RLS request pool used by real hosted cookie/JWT authentication.
    /// This is deliberately the platform cell's request-role pool, not the
    /// migration/owner pool held by the product database wrapper.
    pub hosted_request_pool: Option<sqlx::AnyPool>,
    /// SDK token issuer used to extract tenant scope from AhSdkToken requests.
    pub sdk_tokens: Option<Arc<SdkTokenIssuer>>,
    /// Verifies enrolled executors' recording-upload tokens
    /// ([`crate::recording_upload_auth`]). `None`: the scheme is refused.
    /// Built by [`crate::recording_upload_auth::RecordingUploadTokens::for_server`].
    pub recording_upload_tokens: Option<crate::recording_upload_auth::RecordingUploadTokens>,
    /// The daemon's UI credential store. On a single-user hub with REST
    /// authentication it admits a browser that signed in with the WebUI password,
    /// by its cookie, to the routes beyond the data endpoints
    /// ([`password_session_admits`]). `None`: no cookie is admitted here.
    pub ui_auth: Option<Arc<crate::data_auth::UiAuth>>,
}

impl Default for TenantMiddlewareConfig {
    fn default() -> Self {
        Self {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig::default(),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        }
    }
}

/// Wrapper for TenantMiddlewareConfig to make it shareable across requests.
///
/// This is used with `axum::middleware::from_fn_with_state` to inject the config.
pub type TenantLayer = Arc<TenantMiddlewareConfig>;

/// Create a TenantLayer (Arc-wrapped config) for use with axum middleware.
pub fn create_tenant_layer(config: TenantMiddlewareConfig) -> TenantLayer {
    Arc::new(config)
}

/// Axum middleware function for tenant isolation.
///
/// This is used with `axum::middleware::from_fn_with_state`:
/// ```ignore
/// let tenant_config = create_tenant_layer(TenantMiddlewareConfig { ... });
/// let app = Router::new()
///     .layer(axum::middleware::from_fn_with_state(tenant_config, tenant_middleware));
/// ```
pub async fn tenant_middleware(
    axum::extract::State(config): axum::extract::State<TenantLayer>,
    mut req: Request,
    next: Next,
) -> Response {
    // Skip tenant resolution for certain paths that don't require tenant context
    let path = req.uri().path();
    if is_tenant_exempt_path(path)
        || is_llm_proxy_service_request(req.method(), path)
        // Voice-Apps.md § "Pairing and signed requests": an unpaired
        // endpoint's pairing request (limited per source address) and its
        // signed status request authenticate themselves.
        || crate::handlers::voice_endpoints::is_endpoint_request(req.method(), path)
    {
        // Still inject a default tenant context for compatibility. The
        // TeamContext extension is injected on ALL paths (OT2) so handlers can
        // always extract it; exempt paths carry the org-level default.
        req.extensions_mut().insert(TenantContext::default());
        req.extensions_mut().insert(TeamContext::default());
        req.extensions_mut().insert(RequestPrincipal::default());
        req.extensions_mut().insert(AuthenticatedTenantPrincipal::default());
        return next.run(req).await;
    }

    if req.extensions().get::<TenantContext>().is_some() {
        // A tenant context was injected upstream; make sure a principal is present
        // too so handlers that extract `RequestPrincipal` don't 500. Mirror the
        // TeamContext extension from the upstream tenant (org-level) if absent.
        if req.extensions().get::<RequestPrincipal>().is_none() {
            req.extensions_mut().insert(RequestPrincipal::default());
        }
        if req.extensions().get::<AuthenticatedTenantPrincipal>().is_none() {
            req.extensions_mut().insert(AuthenticatedTenantPrincipal::default());
        }
        if req.extensions().get::<TeamContext>().is_none() {
            let tenant = req.extensions().get::<TenantContext>().cloned().unwrap_or_default();
            req.extensions_mut().insert(TeamContext::new(tenant, None));
        }
        return next.run(req).await;
    }

    if matches!(config.deployment_mode, DeploymentMode::MultiTenant)
        && is_agentharborfs_share_bearer_request(
            req.method(),
            path,
            req.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()),
        )
    {
        req.extensions_mut().insert(TenantContext::default());
        req.extensions_mut().insert(TeamContext::default());
        req.extensions_mut().insert(RequestPrincipal::default());
        req.extensions_mut().insert(AuthenticatedTenantPrincipal::default());
        return next.run(req).await;
    }

    // Self-Hosted-Fleet M5: an enrolled executor's recording-upload token is a
    // credential of its own, accepted on exactly two routes of exactly one
    // session (`crate::recording_upload_auth`). Its `session_import` scope
    // (Fleet-Session-Archive.md §3, FSA4) is accepted on the import
    // registration route and the recording routes, and its
    // `chat_history_import` scope (HSS6) on the chat-history import route
    // only. It is resolved here,
    // before any other credential handling, so it can never fall through to a
    // route that would treat it as anything more.
    let recording_token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix(RECORDING_UPLOAD_PREFIX))
        .map(|token| token.trim().to_string());
    if let Some(token) = recording_token {
        let path = path.to_string();
        let method = req.method().clone();
        let query = req.uri().query().map(str::to_string);
        return match resolve_recording_upload_request(
            &config,
            &method,
            &path,
            query.as_deref(),
            &token,
        ) {
            Ok((claims, tenant_ctx)) => {
                tracing::info!(
                    target: "ah_audit",
                    event = "auth_success",
                    method = %method,
                    path = %path,
                    executor_id = %claims.executor_id,
                    org_id = %tenant_ctx.org_id().as_str(),
                    scope = %claims.scope,
                    auth_mode = "recording-token",
                    "authenticated an executor's recording upload"
                );
                req.extensions_mut().insert(TeamContext::new(tenant_ctx.clone(), None));
                req.extensions_mut().insert(tenant_ctx);
                req.extensions_mut().insert(RequestPrincipal(None));
                // The token's reach is bounded by the route check above, and
                // the recording handlers re-check that the session is the
                // executor's (placed on it, or imported by it). The role lets
                // the session team-scope gate reach the org-level sessions
                // both kinds are. A `session_import` token acts for the SVID's
                // owner, the user its imported sessions belong to.
                req.extensions_mut().insert(AuthenticatedTenantPrincipal {
                    user_id: claims.owner_user_id.clone(),
                    role: Some("owner".to_string()),
                });
                req.extensions_mut().insert(
                    crate::recording_upload_auth::RecordingUploadAuthorization(claims),
                );
                next.run(req).await
            }
            Err(error) => {
                let reason = match &error {
                    TenantError::Unauthorized(msg) | TenantError::Forbidden(msg) => msg.clone(),
                };
                tracing::warn!(
                    target: "ah_audit",
                    event = "auth_failure",
                    method = %method,
                    path = %path,
                    auth_mode = "recording-token",
                    reason = %reason,
                    "authentication rejected"
                );
                error.into_response()
            }
        };
    }

    // Self-Hosted-Fleet §3.9: a browser that signed in with the WebUI password
    // holds the owner's session, so on a single-user hub with REST
    // authentication its cookie admits the routes beyond the data endpoints,
    // as tenant zero, exactly as the unauthenticated single-user path does.
    // Only a request with no `Authorization` header and a password session's
    // cookie qualifies (`password_session_admits` checks the cookie's origin).
    if let Some(ui_auth) = config.ui_auth.as_deref() {
        if matches!(config.deployment_mode, DeploymentMode::SingleUser)
            && config.auth_config.requires_auth()
            && req.headers().get(header::AUTHORIZATION).is_none()
            && crate::data_auth::password_session_admits(
                ui_auth,
                req.headers(),
                req.method(),
                req.extensions()
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|axum::extract::ConnectInfo(addr)| addr.ip()),
            )
        {
            return admit_password_session(req, next).await;
        }
    }

    // Capture audit metadata before resolve_tenant_context consumes the
    // credentials.
    let path_for_audit = path.to_string();
    let method_for_audit = req.method().clone();
    let client_ip = client_ip_from_request(&req);
    let auth_mode = auth_mode_from_request(&req);
    // Parse the untrusted selected-team hint before resolving any credential or
    // tenant. Native SSE / WebSocket requests carry it in the URI, while normal
    // fetch requests use the header. Both forms enter the exact same strict
    // parser and the real hosted-cookie path re-authorizes the result live.
    let credentials = match TenantRequestCredentials::from_request(&req) {
        Ok(credentials) => credentials,
        Err(error) => return error.into_response(),
    };

    // Resolve tenant based on deployment mode
    match resolve_tenant_request(
        config.deployment_mode,
        credentials,
        config.auth_config.clone(),
        config.hosted_platform.clone(),
        config.hosted_request_pool.as_ref(),
        config.sdk_tokens.clone(),
    )
    .await
    {
        Ok((team_ctx, principal, claims)) => {
            let tenant_ctx = team_ctx.tenant().clone();
            // SC20 §7: emit a structured AuthSuccess event so audit
            // pipelines see "this principal accessed this path".
            tracing::info!(
                target: "ah_audit",
                event = "auth_success",
                client_ip = %client_ip,
                method = %method_for_audit,
                path = %path_for_audit,
                org_id = %tenant_ctx.org_id().as_str(),
                team_id = ?team_ctx.team().map(|t| t.as_str()),
                auth_mode = ?auth_mode,
                "authenticated request"
            );
            // Inject TenantContext into request extensions for handlers to use,
            // plus the authenticated principal (membership hint) and the validated
            // JWT claims (org-context grantee resolution). The TeamContext (OT2)
            // carries the resolved active team (intra-org refinement); the
            // TenantContext isolation primitive it wraps is unchanged.
            // FM23: the Manager session a validated Bearer token names, from the
            // signed claim only (`crate::manager_consent`).
            let manager_caller =
                crate::manager_consent::ManagerCaller(config.auth_config.manager_session_claim(
                    req.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()),
                ));
            // FM23 step 1b: a token that carries the Manager claim is deny by
            // default. Decided here, with the claim and before any handler,
            // so a route added later is refused until it is allowlisted.
            if let Some(manager_session) = manager_caller.0.as_deref() {
                if let Some(refusal) = crate::manager_consent::manager_token_refusal(
                    &method_for_audit,
                    &path_for_audit,
                    matches!(config.deployment_mode, DeploymentMode::MultiTenant),
                ) {
                    tracing::warn!(
                        target: "ah_audit",
                        event = "manager_token_refused",
                        manager_session = %manager_session,
                        method = %method_for_audit,
                        path = %path_for_audit,
                        "refused a Manager token outside its allowlist"
                    );
                    return crate::error::ServerError::Forbidden(refusal).into_response();
                }
            }
            // A role that only reads sends little but reads. Decided
            // here, with the role and before any handler, so a route added
            // later is refused as well.
            if let Some(sentence) = crate::read_only_roles::refusal(
                principal.role.as_deref(),
                &method_for_audit,
                req.uri(),
                req.headers(),
            ) {
                tracing::warn!(
                    target: "ah_audit",
                    event = "read_only_role_refused",
                    role = ?principal.role,
                    org_id = %tenant_ctx.org_id().as_str(),
                    method = %method_for_audit,
                    path = %path_for_audit,
                    "refused a request of a role that only reads"
                );
                return crate::error::ServerError::Forbidden(sentence).into_response();
            }
            let manager_token = manager_caller.0.is_some();
            req.extensions_mut().insert(manager_caller);
            req.extensions_mut().insert(RequestPrincipal(claims));
            req.extensions_mut().insert(principal);
            req.extensions_mut().insert(tenant_ctx);
            req.extensions_mut().insert(team_ctx);
            let response = next.run(req).await;
            // An allowed read must not hand a launch credential (an LLM
            // provider key a task carried) to a Manager token.
            if manager_token {
                return crate::manager_consent::redact_manager_response(response).await;
            }
            response
        }
        Err(error_response) => {
            // SC20 §7: emit a structured AuthFailure event so audit
            // pipelines can alert on credential-probe traffic.
            let (status_label, reason) = match &error_response {
                TenantError::Unauthorized(msg) => ("unauthorized", msg.clone()),
                TenantError::Forbidden(msg) => ("forbidden", msg.clone()),
            };
            tracing::warn!(
                target: "ah_audit",
                event = "auth_failure",
                client_ip = %client_ip,
                method = %method_for_audit,
                path = %path_for_audit,
                auth_mode = ?auth_mode,
                status = status_label,
                reason = %reason,
                "authentication rejected"
            );
            // LRC-AREQ4: the context breakdown's `401` carries its code
            // (`unauthorized`, API.md § Context Breakdown) like its other
            // errors.
            if matches!(error_response, TenantError::Unauthorized(_))
                && method_for_audit == Method::GET
                && path_for_audit.starts_with("/api/v1/sessions/")
                && path_for_audit.ends_with("/context-breakdown")
            {
                return crate::error::ServerError::from(crate::error::ContextBreakdownError::new(
                    ah_rest_api_contract::ContextBreakdownErrorCode::Unauthorized,
                    "no credential",
                ))
                .into_response();
            }
            // Return the error response
            error_response.into_response()
        }
    }
}

/// Best-effort client-IP extraction for audit emission. Prefers
/// `X-Forwarded-For` (first hop) when present, then `X-Real-IP`,
/// then falls back to the literal `"unknown"` placeholder.
fn client_ip_from_request(req: &Request<Body>) -> String {
    if let Some(xff) = req.headers().get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = xff.split(',').next() {
            let trimmed = first.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Some(real_ip) = req.headers().get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let trimmed = real_ip.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "unknown".to_string()
}

/// `Authorization` prefix of an executor's recording-upload token.
const RECORDING_UPLOAD_PREFIX: &str = "AhRecordingToken ";

/// Validate an executor's recording-upload token
/// ([`crate::recording_upload_auth`]) for `method` + `path`, returning its
/// claims and the tenant the request runs in.
///
/// * `recording_upload`: accepted only by a single-user server, only on
///   `POST /api/v1/sessions/{id}/recording/{append|finalize}`, and only for
///   the session the token names. It is also accepted on
///   `GET /api/v1/sessions/{id}/recording?format=ahr` of any session, which the
///   download handler then admits only for the session the token's
///   continuation continues (Fleet-Session-Archive.md §5). The hosted
///   platform does not accept it: its executors are not placed through this
///   path. The tenant is tenant zero.
/// * `session_import` (Fleet-Session-Archive.md §3, "Authentication"):
///   accepted in both deployment modes, on `POST /api/v1/sessions/import` and
///   on the recording routes of any session (the recording handlers admit only
///   the executor's own imported sessions). On a multi-tenant server the
///   tenant is the token's organization, and a token without an owner is
///   refused (the gateway issues none there); on a single-user server it is
///   tenant zero, as for every request there.
/// * `chat_history_import` (`specs/Hub-Synced-Session-Search.md` § "The
///   ingestion route", HSS6): accepted only by a single-user server, only on
///   `POST /api/v1/chat-history/import`. The tenant is tenant zero. A
///   multi-tenant server does not serve the route (`501`, answered before
///   this middleware by `crate::data_auth`), so it refuses the token.
///
/// Each needs a server with a recording-upload signing key.
fn resolve_recording_upload_request(
    config: &TenantMiddlewareConfig,
    method: &Method,
    path: &str,
    query: Option<&str>,
    token: &str,
) -> Result<
    (
        crate::recording_upload_auth::RecordingUploadClaims,
        TenantContext,
    ),
    TenantError,
> {
    use crate::recording_upload_auth::{
        RecordingUploadScope, chat_history_import_route, continuation_source_download_route,
        recording_upload_route, session_import_route,
    };
    let tokens = config.recording_upload_tokens.as_ref().ok_or_else(|| {
        TenantError::Unauthorized(
            "this server has no recording-upload signing key, so it accepts no \
             recording-upload token"
                .to_string(),
        )
    })?;
    let claims = tokens.validate(token).map_err(|_| {
        TenantError::Unauthorized("invalid or expired recording-upload token".to_string())
    })?;
    let multi_tenant = matches!(config.deployment_mode, DeploymentMode::MultiTenant);
    match claims.scope_kind() {
        Some(RecordingUploadScope::RecordingUpload) => {
            if multi_tenant {
                return Err(TenantError::Unauthorized(
                    "recording-upload tokens are accepted by single-user servers only".to_string(),
                ));
            }
            // The AHR of the session its continuation continues: the download
            // handler checks the link and the placement.
            if continuation_source_download_route(method, path, query).is_some() {
                return Ok((claims, TenantContext::default()));
            }
            match recording_upload_route(method, path) {
                Some(session_id) if session_id == claims.sid => {
                    Ok((claims, TenantContext::default()))
                }
                Some(_) => Err(TenantError::Forbidden(
                    "the recording-upload token was issued for another session".to_string(),
                )),
                None => Err(TenantError::Forbidden(
                    "a recording-upload token is accepted only on its session's recording routes"
                        .to_string(),
                )),
            }
        }
        Some(RecordingUploadScope::SessionImport) => {
            if recording_upload_route(method, path).is_none() && !session_import_route(method, path)
            {
                return Err(TenantError::Forbidden(
                    "a session-import token is accepted only on the import routes and the \
                     recording routes of the sessions its executor imported"
                        .to_string(),
                ));
            }
            if !multi_tenant {
                return Ok((claims, TenantContext::default()));
            }
            if claims.owner_user_id.is_none() {
                return Err(TenantError::Forbidden(
                    "a multi-tenant server accepts a session-import token only on behalf of a \
                     user"
                        .to_string(),
                ));
            }
            let org = TenantId::new(claims.org_id.clone()).map_err(|_| {
                TenantError::Unauthorized(
                    "the session-import token names an invalid organization".to_string(),
                )
            })?;
            Ok((claims, TenantContext::new(org)))
        }
        Some(RecordingUploadScope::ChatHistoryImport) => {
            if !chat_history_import_route(method, path) {
                return Err(TenantError::Forbidden(
                    "a chat-history-import token is accepted only on the chat-history import \
                     route"
                        .to_string(),
                ));
            }
            if multi_tenant {
                return Err(TenantError::Forbidden(
                    "a multi-tenant server does not import chat history".to_string(),
                ));
            }
            Ok((claims, TenantContext::default()))
        }
        None => Err(TenantError::Unauthorized(
            "invalid or expired recording-upload token".to_string(),
        )),
    }
}

/// Identify which credential the caller presented (without leaking the
/// credential itself).
fn auth_mode_from_request(req: &Request<Body>) -> &'static str {
    match req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        Some(v) if crate::auth::is_bearer_scheme(v) => "bearer-jwt",
        Some(v) if v.starts_with("ApiKey ") => "api-key",
        Some(v) if v.starts_with("AhSdkToken ") => "sdk-token",
        Some(v) if v.starts_with(RECORDING_UPLOAD_PREFIX) => "recording-token",
        Some(_) => "other",
        None => "none",
    }
}

/// Paths that are exempt from tenant resolution (health checks, docs, etc.)
///
/// These paths don't require tenant context and should work without authentication
/// in both single-user and multi-tenant modes.
fn is_tenant_exempt_path(path: &str) -> bool {
    // Health check endpoints (both with and without /api/v1 prefix)
    path == "/healthz"
        || path == "/api/v1/healthz"
        || path == "/readyz"
        || path == "/api/v1/readyz"
        || path == "/version"
        || path == "/api/v1/version"
        // The per-user daemon's build series (`ServerConfig::build_info_component`)
        || path == "/metrics"
        // OpenAPI documentation
        || path.starts_with("/docs/")
        || path == "/openapi.json"
        || path == "/api/v1/openapi.json"
        // Hosted platform public discovery and auth start routes.
        || path == "/"
        || path == "/api/v1/platform/capabilities"
        || path == "/api/v1/auth/signup"
        || path == "/api/v1/auth/signin"
        || path == "/api/v1/auth/logout"
        // Self-Hosted-Fleet §3.1: the OSS API-key session exchange and the
        // refresh_token grant authenticate their own caller (an ApiKey header or
        // a refresh token in the body), so they bypass the tenant resolver the
        // same way the hosted auth-start routes do.
        || path == "/api/v1/auth/api-key/session"
        // One-Click-Cloud-Launchers.md: the bootstrap-token redemption
        // authenticates its own caller by the single-use token in the body.
        || path == crate::handlers::bootstrap_token::REDEEM_PATH
        // SDS5: the WebUI's one-time login exchange authenticates the caller
        // by the single-use code it redeems (`crate::data_auth::ui_login`).
        || path == crate::data_auth::UI_LOGIN_PATH
        // M8 E2b: a launcher's registration of its session's connector record
        // authenticates its own caller by the single-use registration token in
        // its body (`handlers::session_connector_records`).
        || crate::handlers::session_connector_records::is_registration_path(path)
        // Self-Hosted-Fleet §3.9: the WebUI password sign-in authenticates its
        // own caller (the password, through its throttle).
        || path == crate::webui_password::PASSWORD_SESSION_PATH
        || path == crate::webui_passkey::SIGN_IN_METHODS_PATH
        || path == crate::webui_passkey::PASSKEY_SIGN_IN_OPTIONS_PATH
        || path == crate::webui_passkey::PASSKEY_SIGN_IN_PATH
        || path == "/api/v1/auth/token"
        || path == "/api/v1/auth/oauth/github"
        || path == "/api/v1/auth/oauth/github/callback"
        || path == "/api/v1/auth/passkeys/authentication/options"
        || path == "/api/v1/auth/passkeys/authentication/verify"
        // M15: real WebAuthn primary-login assertion is pre-session (the user is
        // proving identity), and the return-target / refresh-rotation endpoints
        // resolve their own signed tokens — none require a tenant session.
        || path == "/api/v1/auth/webauthn/authentication/verify"
        || path == "/api/v1/auth/return-target/resolve"
        || path == "/api/v1/auth/refresh/rotate"
        // Executor bootstrap redemption authenticates itself with a short-lived,
        // single-use enrollment JWT. The browser-authenticated mint endpoint is
        // deliberately NOT exempt; only redemption and one-time pickup bypass
        // the hosted cookie/JWT tenant resolver.
        || path == "/api/v1/executors/enroll"
        || path.starts_with("/api/v1/executors/bootstrap-pickup/")
        // Inbound Email M2: mail adapters authenticate every request with
        // their own HMAC signature (Communication-Channels.md "The inbound
        // message API"); there is no user session or tenant to resolve.
        || path == "/api/v1/inbound-email/messages"
        // The captcha ledger's helper routes (AQ12): the daemon's browser
        // helpers attest every call with the key the daemon registered them
        // with (`crate::captcha_ledger`); there is no user session to resolve.
        || path == crate::captcha_ledger::RESERVATIONS_PATH
        || path == crate::captcha_ledger::SETTLEMENTS_PATH
        // Inbound Email M8: the agent-mailbox relay webhooks authenticate with
        // the relay provider's own signature or Basic credentials.
        || path == "/api/v1/inbound-email/relay/mailgun/mime"
        || path == "/api/v1/inbound-email/relay/sendgrid"
        || path == "/api/v1/inbound-email/relay/postmark"
        // M15: generic social provider start/callback (GitHub, Google, Apple,
        // Microsoft, GitLab) are pre-session like the github + SSO routes.
        || is_public_social_path(path)
        || is_public_sso_path(path)
        // Public Telemetry Badges M4: the SVG and JSON badges are public by
        // design (an image in a README); the handler serves only what the
        // badge's owner opted into and answers every unavailable handle alike.
        || crate::handlers::badges::is_public_badge_path(path)
        // Forge webhook deliveries carry no user credential and are
        // authenticated by their handler (operator decision 2026-11-18;
        // External-Conversation-Routing.md "Webhook receivers"): the GitHub
        // App's route by the App-level signature before anything else is
        // read, the GitLab per-install route by its install id and routing
        // secret and then the hook's signature. Only these two shapes are
        // exempt; every other chat webhook route still needs a tenant.
        || crate::handlers::chat_webhook::is_github_app_webhook_path(path)
        || crate::handlers::chat_webhook::is_gitlab_install_webhook_path(path)
        // Mock control for E2E tests
        || path.starts_with("/__mock__")
}

/// The remote LLM proxy's service routes (`POST /api/v1/llm-proxy/tokens/introspect`,
/// `PUT /api/v1/llm-proxy/registration`, `POST /api/v1/llm-proxy/usage`, and the
/// context-breakdown asks `GET /api/v1/llm-proxy/context-requests` and `POST
/// /api/v1/llm-proxy/context-requests/{id}`). They authenticate the proxy's
/// service token themselves (`handlers::llm_proxy`), which no user resolver
/// would accept, and take their organization from that token. Method-aware:
/// `GET /api/v1/llm-proxy/registration` is a user route and is resolved
/// normally.
fn is_llm_proxy_service_request(method: &Method, path: &str) -> bool {
    (method == Method::POST && path == crate::handlers::llm_proxy::INTROSPECT_PATH)
        || (method == Method::PUT && path == crate::handlers::llm_proxy::REGISTRATION_PATH)
        || (method == Method::POST && path == crate::handlers::llm_proxy::USAGE_PATH)
        // LRC-AREQ4: the proxy polls for context-breakdown asks and answers them.
        || (method == Method::GET
            && path == ah_rest_api_contract::LLM_PROXY_CONTEXT_REQUESTS_PATH)
        || (method == Method::POST
            && path
                .strip_prefix(ah_rest_api_contract::LLM_PROXY_CONTEXT_REQUESTS_PATH)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|id| !id.is_empty() && !id.contains('/')))
        // M7: the proxy polls for the operator's account switches and answers
        // them the same way.
        || (method == Method::GET && path == ah_rest_api_contract::LLM_PROXY_SWITCH_REQUESTS_PATH)
        || (method == Method::POST
            && path
                .strip_prefix(ah_rest_api_contract::LLM_PROXY_SWITCH_REQUESTS_PATH)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|id| !id.is_empty() && !id.contains('/')))
}

fn is_public_sso_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/auth/sso/") else {
        return false;
    };
    rest.ends_with("/oidc/start")
        || rest.ends_with("/oidc/callback")
        || rest.ends_with("/saml/start")
        || rest.ends_with("/saml/acs")
}

/// Generic social-provider start/callback routes are pre-session (the user is
/// not yet authenticated), exactly like the github OAuth + enterprise SSO routes.
fn is_public_social_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/auth/social/") else {
        return false;
    };
    rest.ends_with("/start") || rest.ends_with("/callback")
}

fn is_agentharborfs_share_bearer_request(
    method: &Method,
    path: &str,
    authorization: Option<&str>,
) -> bool {
    if !matches!(method, &Method::GET | &Method::HEAD) {
        return false;
    }
    if !is_agentharborfs_share_capability_path(path) {
        return false;
    }
    let Some(token) = authorization.and_then(crate::auth::bearer_token) else {
        return false;
    };
    token.starts_with("ahct_")
}

fn is_agentharborfs_share_capability_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/agentharborfs/") else {
        return false;
    };
    let parts: Vec<_> = rest.split('/').collect();
    match parts.as_slice() {
        ["blobs", algorithm, hash] => !algorithm.is_empty() && !hash.is_empty(),
        ["branches", id, endpoint] | ["snapshots", id, endpoint] => {
            !id.is_empty() && matches!(*endpoint, "manifest" | "ahr")
        }
        _ => false,
    }
}

/// Admit a request authorized by a WebUI password session (see the caller in
/// [`tenant_middleware`]). The extensions match the single-user path's: the
/// default tenant, the owner role, and the cooperative `X-User-Id` attribution
/// the same path would have resolved.
async fn admit_password_session(mut req: Request, next: Next) -> Response {
    tracing::info!(
        target: "ah_audit",
        event = "auth_success",
        method = %req.method(),
        path = %req.uri().path(),
        auth_mode = "webui-password-session",
        "authenticated request"
    );
    let user_id = extract_user_id_header(req.headers());
    req.extensions_mut().insert(TenantContext::default());
    req.extensions_mut().insert(TeamContext::new(TenantContext::default(), None));
    req.extensions_mut().insert(RequestPrincipal(None));
    req.extensions_mut().insert(AuthenticatedTenantPrincipal {
        user_id,
        role: Some("owner".to_string()),
    });
    next.run(req).await
}

/// Resolve TenantContext from request based on deployment mode.
///
/// Returns Ok(TenantContext) on success, or Err(TenantError) with appropriate
/// HTTP status code and error message on failure.
#[cfg(test)]
async fn resolve_tenant_context(
    deployment_mode: DeploymentMode,
    credentials: TenantRequestCredentials,
    auth_config: AuthConfig,
    hosted_platform: Option<Arc<HostedPlatformStore>>,
    sdk_tokens: Option<Arc<SdkTokenIssuer>>,
) -> Result<TenantContext, TenantError> {
    resolve_tenant_request(
        deployment_mode,
        credentials,
        auth_config,
        hosted_platform,
        None,
        sdk_tokens,
    )
    .await
    .map(|(team, _principal, _claims)| team.into_tenant())
}

/// Resolve the request's [`TeamContext`] (Org-Team OT2): the org isolation
/// context plus the resolved active team. Widened from the org-only resolver —
/// it now ALSO returns the team, wrapped in a [`TeamContext`] whose inner
/// [`TenantContext`] is unchanged. The team is resolved (and any signed/hinted
/// team re-verified against live `team_members`) inside the credential-specific
/// resolvers below.
async fn resolve_tenant_request(
    deployment_mode: DeploymentMode,
    credentials: TenantRequestCredentials,
    auth_config: AuthConfig,
    hosted_platform: Option<Arc<HostedPlatformStore>>,
    hosted_request_pool: Option<&sqlx::AnyPool>,
    sdk_tokens: Option<Arc<SdkTokenIssuer>>,
) -> Result<(TeamContext, AuthenticatedTenantPrincipal, Option<Claims>), TenantError> {
    match deployment_mode {
        DeploymentMode::SingleUser => {
            let (tenant, user_id) =
                resolve_single_user_tenant_context(&credentials, auth_config, sdk_tokens)?;
            // Single-user mode has no team refinement (org-level). The resolved
            // `user_id` (from a per-user API key mapping or the cooperative
            // `X-User-Id` header) is carried on the principal so task creation
            // and question responses can attribute the acting user (M2).
            Ok((
                TeamContext::new(tenant, None),
                AuthenticatedTenantPrincipal {
                    user_id,
                    role: Some("owner".to_string()),
                },
                None,
            ))
        }
        DeploymentMode::MultiTenant => {
            // In real hosted mode browser cookies resolve against the platform
            // request-role pool. Bearer JWT membership is rechecked there too;
            // a signed tenant claim is never sufficient authority by itself.
            resolve_tenant_from_request_credentials(
                credentials,
                auth_config,
                hosted_platform,
                hosted_request_pool,
                sdk_tokens,
            )
            .await
        }
    }
}

/// Resolve the single-user tenant context AND the attributed `user_id`.
///
/// The tenant is always tenant-zero (single-user isolation never widens). The
/// returned `Option<String>` is the acting user's id, resolved (in order of
/// authority) from:
///
/// 1. a per-user API key that maps to a `user_id` (authenticated attribution —
///    [`AuthConfig::api_keys`]); otherwise
/// 2. the cooperative `X-User-Id` request header.
///
/// The `X-User-Id` header is a cooperative hint, not a credential: it is honoured
/// even on the unauthenticated single-user path (there is no other identity in an
/// OSS single-user deployment) but can never change the resolved tenant. An
/// invalid/absent API key is still rejected here (auth is not weakened); it is
/// never silently attributed.
fn resolve_single_user_tenant_context(
    credentials: &TenantRequestCredentials,
    auth_config: AuthConfig,
    sdk_tokens: Option<Arc<SdkTokenIssuer>>,
) -> Result<(TenantContext, Option<String>), TenantError> {
    // Cooperative attribution hint. Trimmed to a non-empty value or dropped.
    let header_user_id = extract_user_id_header(&credentials.headers);

    if !auth_config.requires_auth() {
        // Unauthenticated single-user mode: all requests use tenant zero, with
        // optional cooperative attribution via X-User-Id.
        return Ok((TenantContext::default(), header_user_id));
    }

    // The user_id attributed by an authenticated per-user API key, if any.
    let mut api_key_user_id = None;
    match credentials.auth_header.as_deref() {
        Some(auth) if auth.starts_with("ApiKey ") => {
            let api_key = crate::auth::scheme_credential(auth, "ApiKey")
                .ok_or_else(|| TenantError::Unauthorized("Invalid API key".to_string()))?;
            api_key_user_id = auth_config
                .validate_api_key(api_key)
                .map_err(|_| TenantError::Unauthorized("Invalid API key".to_string()))?;
        }
        Some(auth) if crate::auth::is_bearer_scheme(auth) => {
            let token = crate::auth::bearer_token(auth).unwrap_or_default();
            auth_config
                .validate_jwt(token)
                .map_err(|err| TenantError::Unauthorized(format!("Invalid JWT token: {err}")))?;
        }
        Some(auth) if auth.starts_with("AhSdkToken ") => {
            validate_single_user_sdk_token(auth, sdk_tokens)?;
        }
        _ => {
            return Err(TenantError::Unauthorized(
                "Missing or invalid Authorization header. Single-user mode has REST authentication configured.".to_string(),
            ));
        }
    }

    // API-key attribution is authenticated and therefore authoritative; fall
    // back to the cooperative X-User-Id header (e.g. a shared scalar api_key or
    // a Bearer/SDK credential that carries no per-user mapping).
    let user_id = api_key_user_id.or(header_user_id);
    Ok((TenantContext::default(), user_id))
}

/// Extract and sanitize the cooperative `X-User-Id` attribution header. Returns
/// the trimmed value, or `None` when the header is absent, non-text, or empty
/// after trimming.
pub(crate) fn extract_user_id_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(USER_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn validate_single_user_sdk_token(
    auth: &str,
    sdk_tokens: Option<Arc<SdkTokenIssuer>>,
) -> Result<(), TenantError> {
    let token = crate::auth::scheme_credential(auth, "AhSdkToken")
        .ok_or_else(|| TenantError::Unauthorized("Invalid AhSdkToken credential".to_string()))?;
    let Some(issuer) = sdk_tokens else {
        return Err(TenantError::Unauthorized(
            "AhSdkToken authentication is not configured".to_string(),
        ));
    };
    issuer
        .validate(token)
        .map(|_| ())
        .map_err(|err| TenantError::Unauthorized(format!("Invalid SDK token: {err}")))
}

#[derive(Clone)]
struct TenantRequestCredentials {
    method: Method,
    auth_header: Option<String>,
    session_id: Option<String>,
    csrf: Option<String>,
    selected_team: Option<TeamId>,
    headers: HeaderMap,
}

impl TenantRequestCredentials {
    fn from_request(req: &Request<Body>) -> Result<Self, TenantError> {
        Ok(Self {
            method: req.method().clone(),
            auth_header: req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            session_id: req
                .headers()
                .get(header::COOKIE)
                .and_then(|value| value.to_str().ok())
                .and_then(|cookie| cookie_value(cookie, HOSTED_SESSION_COOKIE)),
            csrf: req
                .headers()
                .get(HOSTED_CSRF_HEADER)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            selected_team: selected_team_hint(req.headers(), req.uri().query())?,
            headers: req.headers().clone(),
        })
    }
}

/// Extract and validate tenant from request credentials.
async fn resolve_tenant_from_request_credentials(
    credentials: TenantRequestCredentials,
    auth_config: AuthConfig,
    hosted_platform: Option<Arc<HostedPlatformStore>>,
    hosted_request_pool: Option<&sqlx::AnyPool>,
    sdk_tokens: Option<Arc<SdkTokenIssuer>>,
) -> Result<(TeamContext, AuthenticatedTenantPrincipal, Option<Claims>), TenantError> {
    let token = match credentials.auth_header.as_deref() {
        Some(auth) if crate::auth::is_bearer_scheme(auth) => {
            crate::auth::bearer_token(auth).unwrap_or_default()
        }
        Some(auth) if auth.starts_with("ApiKey ") => {
            return Err(TenantError::Unauthorized(
                "ApiKey authentication is not allowed in multi-tenant mode".to_string(),
            ));
        }
        Some(auth) if auth.starts_with("AhSdkToken ") => {
            let tenant = resolve_tenant_from_sdk_token(auth, sdk_tokens)?;
            // No hosted request pool on the SDK path ⇒ no live-membership
            // re-verification is possible, so the team refinement is org-level
            // (fail-closed). The SDK token's team hint is never trusted raw.
            return Ok((
                TeamContext::new(tenant, None),
                AuthenticatedTenantPrincipal::default(),
                None,
            ));
        }
        _ => {
            if ah_platform_api::middleware::session_cookie_value(&credentials.headers).is_some() {
                if let Some(pool) = hosted_request_pool {
                    return resolve_tenant_from_real_hosted_session(
                        credentials.method,
                        &credentials.headers,
                        pool,
                        credentials.csrf.as_deref(),
                        credentials.selected_team,
                    )
                    .await
                    .map(|(team_ctx, principal)| (team_ctx, principal, None));
                }
            }
            if let Some(session_id) = credentials.session_id {
                return resolve_tenant_from_hosted_fixture_session(
                    credentials.method,
                    hosted_platform,
                    &session_id,
                    credentials.csrf.as_deref(),
                )
                .await
                .map(|(tenant, principal)| (TeamContext::new(tenant, None), principal, None));
            }
            return Err(TenantError::Unauthorized(
                "Missing or invalid Authorization header. Multi-tenant mode requires Bearer JWT token.".to_string(),
            ));
        }
    };

    // Validate JWT and extract claims
    let claims = auth_config
        .validate_jwt(token)
        .map_err(|e| TenantError::Unauthorized(format!("Invalid JWT token: {}", e)))?;

    let (team, principal) = resolve_jwt_caller(&claims, hosted_request_pool).await?;
    Ok((team, principal, Some(claims)))
}

/// Resolve the caller an already-validated JWT names, exactly as the
/// multi-tenant REST tenant middleware does: the organization from the signed
/// `org_id` claim; the role from live organization membership on the hosted
/// request pool (refused when the user is no longer an active member) or, with
/// no pool, from the token's roles; and the active team from the signed hint,
/// re-verified against a live `team_members` row.
///
/// The REST middleware runs it on every Bearer request. The ACP gateway runs it
/// on every method that names a session (`acp::transport`), so a token whose
/// user left the organization stops acting in it on both surfaces at once.
pub(crate) async fn resolve_jwt_caller(
    claims: &Claims,
    hosted_request_pool: Option<&sqlx::AnyPool>,
) -> Result<(TeamContext, AuthenticatedTenantPrincipal), TenantError> {
    let tenant = extract_tenant_from_claims(claims)?;
    let role = if let Some(pool) = hosted_request_pool {
        Some(
            ah_platform_api::middleware::get_member_role(
                pool,
                &claims.sub,
                tenant.org_id().as_str(),
            )
            .await
            .map_err(|error| TenantError::Forbidden(error.to_string()))?,
        )
    } else {
        jwt_principal_role(&claims.roles)
    };

    // OT2: resolve the active team. The signed `active_team_id` claim is only a
    // HINT — `resolve_active_team` re-verifies it against a live `team_members`
    // row in the resolved org before trusting it (a forged/stale/cross-org value
    // is dropped, falling back to the user's first active team or org-level).
    // Without a hosted request pool there is no membership to check against, so
    // the team stays org-level (fail-closed).
    let team = resolve_active_team_hint(
        hosted_request_pool,
        tenant.org_id().as_str(),
        &claims.sub,
        claims.active_team_id.as_deref(),
    )
    .await?;
    Ok((
        TeamContext::new(tenant, team),
        AuthenticatedTenantPrincipal {
            user_id: Some(claims.sub.clone()),
            role,
        },
    ))
}

/// Project an unordered JWT role set onto the legacy single-role principal.
///
/// Canonical organization authority must win regardless of claim order. This
/// keeps a compatibility role such as `user` from masking a signed `owner` or
/// `operator` role while preserving the first nonempty role for installations
/// that use project-specific role names.
fn jwt_principal_role(roles: &[String]) -> Option<String> {
    for preferred in ["owner", "operator", "platform_admin", "admin"] {
        if roles.iter().any(|role| role == preferred) {
            return Some(preferred.to_string());
        }
    }
    roles.iter().find(|role| !role.trim().is_empty()).cloned()
}

/// Resolve the active team from a `hint` (a signed `active_team_id` claim or an
/// `acting_team_id` UI hint), re-verifying it against live `team_members`
/// membership within `org_id`. Returns `None` (org-level) when there is no pool
/// to check against or when no live team resolves. A live-membership query
/// failure is authorization failure, never an org-level fallback.
async fn resolve_active_team_hint(
    hosted_request_pool: Option<&sqlx::AnyPool>,
    org_id: &str,
    user_id: &str,
    hint: Option<&str>,
) -> Result<Option<TeamId>, TenantError> {
    let Some(pool) = hosted_request_pool else {
        return Ok(None);
    };
    match ah_local_db::resolve_active_team(pool, org_id, user_id, hint).await {
        Ok(team) => Ok(team),
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "active_team_resolution_error",
                org_id = %org_id,
                error = %error,
                "active-team live authorization failed"
            );
            Err(TenantError::Forbidden(
                "Active-team authorization is unavailable".to_string(),
            ))
        }
    }
}

fn resolve_tenant_from_sdk_token(
    auth: &str,
    sdk_tokens: Option<Arc<SdkTokenIssuer>>,
) -> Result<TenantContext, TenantError> {
    let token = crate::auth::scheme_credential(auth, "AhSdkToken")
        .ok_or_else(|| TenantError::Unauthorized("Invalid AhSdkToken credential".to_string()))?;
    let Some(issuer) = sdk_tokens else {
        return Err(TenantError::Unauthorized(
            "AhSdkToken authentication is not configured".to_string(),
        ));
    };
    let claims = issuer
        .validate(token)
        .map_err(|err| TenantError::Unauthorized(format!("Invalid SDK token: {err}")))?;
    let org_id = claims.org_id.ok_or_else(|| {
        TenantError::Forbidden("SDK token is missing tenant scope in multi-tenant mode".to_string())
    })?;
    let org_id = TenantId::new(org_id)
        .map_err(|err| TenantError::Forbidden(format!("SDK token tenant is invalid: {err}")))?;
    Ok(TenantContext::new(org_id))
}

async fn resolve_tenant_from_hosted_fixture_session(
    method: Method,
    hosted_platform: Option<Arc<HostedPlatformStore>>,
    session_id: &str,
    csrf: Option<&str>,
) -> Result<(TenantContext, AuthenticatedTenantPrincipal), TenantError> {
    let store = hosted_platform.as_ref().ok_or_else(|| {
        TenantError::Unauthorized("Hosted browser sessions are not configured".to_string())
    })?;
    let (session, user) = store.browser_session_user(session_id).await.ok_or_else(|| {
        TenantError::Unauthorized("Invalid hosted browser session cookie".to_string())
    })?;
    if is_state_changing_method(&method) {
        let csrf =
            csrf.ok_or_else(|| TenantError::Forbidden("CSRF token is required".to_string()))?;
        if csrf != session.csrf_token {
            return Err(TenantError::Forbidden("CSRF token is invalid".to_string()));
        }
    }
    let org_id = TenantId::new(&session.org_id)
        .map_err(|err| TenantError::Forbidden(format!("Invalid hosted session tenant: {err}")))?;
    Ok((
        TenantContext::new(org_id),
        AuthenticatedTenantPrincipal {
            user_id: Some(user.id),
            role: Some(user.role),
        },
    ))
}

async fn resolve_tenant_from_real_hosted_session(
    method: Method,
    headers: &HeaderMap,
    pool: &sqlx::AnyPool,
    csrf: Option<&str>,
    selected_team: Option<TeamId>,
) -> Result<(TeamContext, AuthenticatedTenantPrincipal), TenantError> {
    use sqlx::Row;

    let session = ah_platform_api::middleware::resolve_cookie_session(pool, headers)
        .await
        .map_err(|error| TenantError::Unauthorized(error.to_string()))?
        .ok_or_else(|| TenantError::Unauthorized("Hosted session cookie is missing".to_string()))?;
    if is_state_changing_method(&method) {
        let csrf =
            csrf.ok_or_else(|| TenantError::Forbidden("CSRF token is required".to_string()))?;
        if csrf != session.csrf_token {
            return Err(TenantError::Forbidden("CSRF token is invalid".to_string()));
        }
    }

    // A browser-selected team is a routing hint, not an authority-bearing org /
    // team pair. Parse it strictly, then derive the owning org and the caller's
    // org role in one live statement. The two SECURITY DEFINER membership
    // functions expose only this user's ACTIVE memberships in ACTIVE teams /
    // orgs under the forced-RLS request role. Joining them on org_id makes a
    // cross-org selection possible only when BOTH memberships are currently
    // live, while malformed, unknown, inactive, and non-member hints fail
    // closed instead of silently falling back to a broader/default view.
    if let Some(team) = selected_team {
        let rows = sqlx::query(
            "SELECT tm.org_id, om.role AS org_role
               FROM user_team_memberships($1) AS tm
               JOIN user_memberships($1) AS om
                 ON CAST(om.org_id AS TEXT) = CAST(tm.org_id AS TEXT)
              WHERE CAST(tm.team_id AS TEXT) = $2
              LIMIT 2",
        )
        .bind(&session.user.user_id)
        .bind(team.as_str())
        .fetch_all(pool)
        .await
        .map_err(|error| {
            tracing::error!(
                target: "ah_audit",
                event = "selected_team_authorization_error",
                user_id = %session.user.user_id,
                team_id = %team.as_str(),
                error = %error,
                "selected-team live authorization query failed"
            );
            TenantError::Forbidden("Selected team authorization is unavailable".to_string())
        })?;
        let row = match rows.as_slice() {
            [row] => row,
            [] => {
                return Err(TenantError::Forbidden(
                    "Selected team is not an active membership".to_string(),
                ));
            }
            _ => {
                // A team id is globally unique. Multiple bindings indicate a
                // broken authorization invariant; never choose one arbitrarily.
                return Err(TenantError::Forbidden(
                    "Selected team has an ambiguous organization binding".to_string(),
                ));
            }
        };
        let org_id: String = row.get("org_id");
        let role: String = row.get("org_role");
        let org_id = TenantId::new(org_id).map_err(|error| {
            TenantError::Forbidden(format!("Invalid selected-team organization: {error}"))
        })?;
        return Ok((
            TeamContext::new(TenantContext::new(org_id), Some(team)),
            AuthenticatedTenantPrincipal {
                user_id: Some(session.user.user_id),
                role: Some(role),
            },
        ));
    }

    // `acting_org_id` is only a UI hint, never authority. Prefer it when it is
    // still backed by a live membership; otherwise fall back to the user's
    // first authoritative active membership.
    let raw_session = ah_platform_api::middleware::session_cookie_value(headers)
        .ok_or_else(|| TenantError::Unauthorized("Hosted session cookie is missing".to_string()))?;
    let session_hash = ah_auth::hash_session_id(&raw_session);
    let hinted_org = sqlx::query_scalar::<_, Option<String>>(
        "SELECT CAST(acting_org_id AS TEXT) FROM auth_sessions WHERE id_hash = $1",
    )
    .bind(session_hash.clone())
    .fetch_optional(pool)
    .await
    .map_err(|error| TenantError::Unauthorized(format!("resolve hosted session org: {error}")))?
    .flatten();

    let mut binding = None;
    if let Some(org_id) = hinted_org {
        if let Ok(role) =
            ah_platform_api::middleware::get_member_role(pool, &session.user.user_id, &org_id).await
        {
            binding = Some((org_id, role));
        }
    }
    if binding.is_none() {
        let row = sqlx::query(
            "SELECT org_id, role FROM user_memberships($1) ORDER BY org_id ASC LIMIT 1",
        )
        .bind(&session.user.user_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| TenantError::Forbidden(format!("resolve active organization: {error}")))?;
        binding = row.map(|row| (row.get::<String, _>("org_id"), row.get::<String, _>("role")));
    }
    let (org_id, role) = binding.ok_or_else(|| {
        TenantError::Forbidden("User has no active organization membership".to_string())
    })?;

    // OT2: resolve the active team, mirroring the `acting_org_id` machinery
    // above. `acting_team_id` on `auth_sessions` is a UI hint only, never
    // authority: `resolve_active_team` re-verifies it against a live
    // `team_members` membership within the resolved org (via the
    // `user_team_memberships` SECURITY DEFINER function under forced RLS) before
    // trusting it, falling back to the user's first active team in the org or
    // org-level (None). A cross-org hint can never be honored (the re-check is
    // org-scoped). A membership or hint-query failure rejects authorization;
    // it never widens to an organization-level view.
    let hinted_team = sqlx::query_scalar::<_, Option<String>>(
        "SELECT CAST(acting_team_id AS TEXT) FROM auth_sessions WHERE id_hash = $1",
    )
    .bind(session_hash)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        tracing::error!(
            target: "ah_audit",
            event = "active_team_hint_query_error",
            user_id = %session.user.user_id,
            error = %error,
            "active-team session hint query failed"
        );
        TenantError::Forbidden("Active-team authorization is unavailable".to_string())
    })?
    .flatten();
    let team = resolve_active_team_hint(
        Some(pool),
        &org_id,
        &session.user.user_id,
        hinted_team.as_deref(),
    )
    .await?;

    let org_id = TenantId::new(&org_id)
        .map_err(|error| TenantError::Forbidden(format!("Invalid hosted organization: {error}")))?;
    Ok((
        TeamContext::new(TenantContext::new(org_id), team),
        AuthenticatedTenantPrincipal {
            user_id: Some(session.user.user_id),
            role: Some(role),
        },
    ))
}

/// Parse the selected-team hint as exactly one canonical, lower-case,
/// hyphenated UUID. HTTP permits duplicate field lines and URI query strings
/// permit duplicate keys; accepting the first would let intermediaries disagree
/// about which tenant refinement was selected, so either kind of duplicate is
/// rejected. When both transports are present they must select the same team.
fn selected_team_hint(
    headers: &HeaderMap,
    query: Option<&str>,
) -> Result<Option<TeamId>, TenantError> {
    let mut values = headers.get_all(SELECTED_TEAM_HEADER).iter();
    let header = values.next();
    if header.is_some() && values.next().is_some() {
        return Err(selected_team_forbidden(
            "header must not occur more than once",
        ));
    }
    let header = header
        .map(|value| {
            value
                .to_str()
                .map_err(|_| selected_team_forbidden("header is not valid text"))
                .and_then(parse_selected_team)
        })
        .transpose()?;

    let mut query_values = query
        .into_iter()
        .flat_map(|query| url::form_urlencoded::parse(query.as_bytes()))
        .filter_map(|(name, value)| (name == SELECTED_TEAM_QUERY_PARAM).then_some(value));
    let query = query_values.next();
    if query.is_some() && query_values.next().is_some() {
        return Err(selected_team_forbidden(
            "query parameter must not occur more than once",
        ));
    }
    let query = query.as_deref().map(parse_selected_team).transpose()?;

    match (header, query) {
        (Some(header), Some(query)) if header != query => Err(selected_team_forbidden(
            "header and query parameter conflict",
        )),
        (Some(team), _) | (_, Some(team)) => Ok(Some(team)),
        (None, None) => Ok(None),
    }
}

fn parse_selected_team(raw: &str) -> Result<TeamId, TenantError> {
    let parsed =
        uuid::Uuid::parse_str(raw).map_err(|_| selected_team_forbidden("hint is malformed"))?;
    if parsed.hyphenated().to_string() != raw {
        return Err(selected_team_forbidden(
            "hint must be a canonical lower-case hyphenated UUID",
        ));
    }
    TeamId::new(raw).map_err(|_| selected_team_forbidden("hint is malformed"))
}

fn selected_team_forbidden(reason: &str) -> TenantError {
    TenantError::Forbidden(format!("Selected team {reason}"))
}

fn is_state_changing_method(method: &Method) -> bool {
    !matches!(method, &Method::GET | &Method::HEAD | &Method::OPTIONS)
}

fn cookie_value(cookie_header: &str, name: &str) -> Option<String> {
    cookie_header.split(';').find_map(|part| {
        let (cookie_name, cookie_value) = part.trim().split_once('=')?;
        (cookie_name == name).then(|| cookie_value.to_string())
    })
}

/// Extract TenantContext from validated JWT claims.
fn extract_tenant_from_claims(claims: &Claims) -> Result<TenantContext, TenantError> {
    let tenant_id_str = claims.org_id.as_ref().ok_or_else(|| {
        TenantError::Forbidden(
            "JWT token is missing org_id claim. Multi-tenant access requires tenant binding."
                .to_string(),
        )
    })?;

    // Validate org_id format (must be valid UUID)
    let org_id = TenantId::new(tenant_id_str)
        .map_err(|e| TenantError::Forbidden(format!("Invalid org_id in JWT claims: {}", e)))?;

    Ok(TenantContext::new(org_id))
}

/// Error type for tenant resolution failures.
#[derive(Debug)]
pub enum TenantError {
    /// 401 Unauthorized - Authentication required but not provided or invalid
    Unauthorized(String),
    /// 403 Forbidden - Authenticated but missing tenant authorization
    Forbidden(String),
}

impl IntoResponse for TenantError {
    fn into_response(self) -> Response<Body> {
        match self {
            TenantError::Unauthorized(msg) => {
                let body = serde_json::json!({
                    "error": "unauthorized",
                    "message": msg,
                });
                Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap()
            }
            TenantError::Forbidden(msg) => {
                let body = serde_json::json!({
                    "error": "forbidden",
                    "message": msg,
                });
                Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request as HttpRequest;

    /// The log names a Bearer credential whatever the case of its scheme word.
    #[test]
    fn the_log_names_a_bearer_credential_in_any_case() {
        let mode = |authorization: &str| {
            let req = Request::builder()
                .header(header::AUTHORIZATION, authorization)
                .body(Body::empty())
                .unwrap();
            auth_mode_from_request(&req)
        };
        for scheme in ["Bearer", "bearer", "BEARER"] {
            assert_eq!(mode(&format!("{scheme} token")), "bearer-jwt", "{scheme}");
        }
        assert_eq!(mode("Basic token"), "other");
        assert_eq!(mode("ApiKey token"), "api-key");
    }

    /// Self-Hosted-Fleet M5: an executor's recording-upload token is accepted
    /// only by a single-user server with a session secret, only on the two
    /// recording routes, and only for the session it names.
    #[test]
    #[serial_test::parallel(env)]
    fn recording_upload_tokens_reach_only_their_sessions_recording_routes() {
        use crate::recording_upload_auth::{
            RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadGrant, RecordingUploadTokens,
        };
        let secret = "hub-session-secret";
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig {
                api_key: Some("hub-api-key".to_string()),
                jwt_secret: Some(secret.to_string()),
                ..AuthConfig::default()
            },
            recording_upload_tokens: RecordingUploadTokens::for_server(None, Some(secret)),
            ..TenantMiddlewareConfig::default()
        };
        let token = RecordingUploadTokens::from_session_secret(secret)
            .mint(
                RecordingUploadGrant {
                    session_id: "sess-1",
                    executor_id: "exec-a",
                    org_id: "org",
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint");

        for path in [
            "/api/v1/sessions/sess-1/recording/append",
            "/api/v1/sessions/sess-1/recording/finalize",
        ] {
            let (claims, tenant) =
                resolve_recording_upload_request(&config, &Method::POST, path, None, &token)
                    .expect("accepted on its own recording route");
            assert_eq!(claims.executor_id, "exec-a");
            assert_eq!(
                tenant.org_id().as_str(),
                TenantContext::default().org_id().as_str()
            );
        }
        for (method, path) in [
            (Method::POST, "/api/v1/sessions/sess-2/recording/append"),
            (Method::GET, "/api/v1/sessions/sess-1"),
            (Method::POST, "/api/v1/sessions/sess-1/prompt"),
            (Method::POST, "/api/v1/tasks"),
            (Method::POST, "/api/v1/executors/bootstrap-token"),
            (Method::POST, "/api/v1/sessions/import"),
        ] {
            assert!(
                matches!(
                    resolve_recording_upload_request(&config, &method, path, None, &token),
                    Err(TenantError::Forbidden(_))
                ),
                "{method} {path} must be refused"
            );
        }
        // An AHR download is admitted for any session id, exactly as
        // `format=ahr`, and only that: the download handler then admits it
        // for the one session the token's continuation continues
        // (Fleet-Session-Archive FSA7).
        let source = "/api/v1/sessions/source-1/recording";
        resolve_recording_upload_request(&config, &Method::GET, source, Some("format=ahr"), &token)
            .expect("the AHR download route is admitted for the handler to check");
        for (method, query) in [
            (Method::GET, None),
            (Method::GET, Some("format=json")),
            (Method::GET, Some("format=ahr&start_time=1")),
            (Method::POST, Some("format=ahr")),
        ] {
            assert!(
                matches!(
                    resolve_recording_upload_request(&config, &method, source, query, &token),
                    Err(TenantError::Forbidden(_))
                ),
                "{method} {source}?{query:?} must be refused"
            );
        }

        // Signed under another secret, tampered, or on a server without one.
        let other = TenantMiddlewareConfig {
            auth_config: AuthConfig {
                jwt_secret: Some("another-secret".to_string()),
                ..config.auth_config.clone()
            },
            recording_upload_tokens: RecordingUploadTokens::for_server(
                None,
                Some("another-secret"),
            ),
            ..config.clone()
        };
        let route = "/api/v1/sessions/sess-1/recording/append";
        assert!(matches!(
            resolve_recording_upload_request(&other, &Method::POST, route, None, &token),
            Err(TenantError::Unauthorized(_))
        ));
        let keyless = TenantMiddlewareConfig {
            auth_config: AuthConfig {
                jwt_secret: None,
                ..config.auth_config.clone()
            },
            recording_upload_tokens: RecordingUploadTokens::for_server(None, None),
            ..config.clone()
        };
        assert!(matches!(
            resolve_recording_upload_request(&keyless, &Method::POST, route, None, &token),
            Err(TenantError::Unauthorized(_))
        ));
        let hosted = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            ..config.clone()
        };
        assert!(matches!(
            resolve_recording_upload_request(&hosted, &Method::POST, route, None, &token),
            Err(TenantError::Unauthorized(_))
        ));

        // The scheme is not a bearer session: the JWT validator refuses it.
        assert!(config.auth_config.validate_jwt(&token).is_err());

        // A hub with no session secret whose in-process gateway signs with a
        // per-process key (`RecordingUploadTokens::for_hub`) accepts the
        // tokens that key signed, and only on their session's routes; the
        // secret-derived token above is not one of them.
        let ephemeral = RecordingUploadTokens::ephemeral();
        let ephemeral_hub = TenantMiddlewareConfig {
            recording_upload_tokens: RecordingUploadTokens::for_server(Some(&ephemeral), None),
            ..keyless.clone()
        };
        let ephemeral_token = ephemeral
            .mint(
                RecordingUploadGrant {
                    session_id: "sess-1",
                    executor_id: "exec-a",
                    org_id: "org",
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint");
        resolve_recording_upload_request(
            &ephemeral_hub,
            &Method::POST,
            route,
            None,
            &ephemeral_token,
        )
        .expect("accepted on its own recording route");
        assert!(matches!(
            resolve_recording_upload_request(
                &ephemeral_hub,
                &Method::POST,
                "/api/v1/sessions/sess-1/prompt",
                None,
                &ephemeral_token
            ),
            Err(TenantError::Forbidden(_))
        ));
        assert!(matches!(
            resolve_recording_upload_request(&ephemeral_hub, &Method::POST, route, None, &token),
            Err(TenantError::Unauthorized(_))
        ));
        assert!(ephemeral_hub.auth_config.validate_jwt(&ephemeral_token).is_err());
    }

    /// Fleet-Session-Archive FSA4: a `session_import` token is accepted in
    /// both deployment modes, on the import route and the recording routes
    /// only. On a multi-tenant server its tenant is its organization and it
    /// must name an owner; on a single-user server its tenant is tenant zero.
    #[test]
    #[serial_test::parallel(env)]
    fn session_import_tokens_reach_only_the_import_and_recording_routes() {
        use crate::recording_upload_auth::{
            RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadScope, RecordingUploadTokens,
            SessionImportGrant,
        };
        let secret = "hub-session-secret";
        let single_user = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig {
                api_key: Some("hub-api-key".to_string()),
                jwt_secret: Some(secret.to_string()),
                ..AuthConfig::default()
            },
            recording_upload_tokens: RecordingUploadTokens::for_server(None, Some(secret)),
            ..TenantMiddlewareConfig::default()
        };
        let multi_tenant = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            ..single_user.clone()
        };
        let signer = RecordingUploadTokens::from_session_secret(secret);
        let org = "11111111-2222-3333-4444-555555555555";
        let owned = signer
            .mint_session_import(
                SessionImportGrant {
                    executor_id: "exec-a",
                    org_id: org,
                    owner_user_id: Some("alice"),
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint");
        let ownerless = signer
            .mint_session_import(
                SessionImportGrant {
                    executor_id: "exec-a",
                    org_id: org,
                    owner_user_id: None,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint");

        let accepted = [
            (Method::POST, "/api/v1/sessions/import"),
            (Method::POST, "/api/v1/sessions/import/held"),
            (
                Method::POST,
                "/api/v1/sessions/any-session/recording/append",
            ),
            (
                Method::POST,
                "/api/v1/sessions/any-session/recording/finalize",
            ),
        ];
        for (method, path) in &accepted {
            let (claims, tenant) =
                resolve_recording_upload_request(&multi_tenant, method, path, None, &owned)
                    .expect("accepted on a multi-tenant server");
            assert_eq!(
                claims.scope_kind(),
                Some(RecordingUploadScope::SessionImport)
            );
            assert_eq!(claims.owner_user_id.as_deref(), Some("alice"));
            assert_eq!(tenant.org_id().as_str(), org, "the token's organization");
            for token in [&owned, &ownerless] {
                let (_, tenant) =
                    resolve_recording_upload_request(&single_user, method, path, None, token)
                        .expect("accepted on a single-user server, with or without an owner");
                assert_eq!(
                    tenant.org_id().as_str(),
                    TenantContext::default().org_id().as_str(),
                    "a single-user server serves tenant zero"
                );
            }
            assert!(
                matches!(
                    resolve_recording_upload_request(&multi_tenant, method, path, None, &ownerless),
                    Err(TenantError::Forbidden(_))
                ),
                "a multi-tenant server refuses a token without an owner on {path}"
            );
        }
        for (method, path) in [
            (Method::GET, "/api/v1/sessions/import"),
            (Method::GET, "/api/v1/sessions/any-session"),
            (Method::POST, "/api/v1/sessions/any-session/prompt"),
            (Method::POST, "/api/v1/sessions"),
            (Method::POST, "/api/v1/tasks"),
            (
                Method::GET,
                "/api/v1/sessions/any-session/recording/history",
            ),
        ] {
            for config in [&single_user, &multi_tenant] {
                assert!(
                    matches!(
                        resolve_recording_upload_request(config, &method, path, None, &owned),
                        Err(TenantError::Forbidden(_))
                    ),
                    "{method} {path} must be refused"
                );
            }
        }
        assert!(single_user.auth_config.validate_jwt(&owned).is_err());
    }

    /// HSS6 (`specs/Hub-Synced-Session-Search.md` § "The ingestion route"):
    /// a `chat_history_import` token admits the chat-history ingestion route
    /// and no other, on a single-user server, as tenant zero; a
    /// `session_import` token does not admit that route.
    #[test]
    #[serial_test::parallel(env)]
    fn chat_history_import_tokens_reach_only_the_chat_import_route() {
        use crate::recording_upload_auth::{
            RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadScope, RecordingUploadTokens,
            SessionImportGrant,
        };
        let secret = "hub-session-secret";
        let single_user = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig {
                api_key: Some("hub-api-key".to_string()),
                jwt_secret: Some(secret.to_string()),
                ..AuthConfig::default()
            },
            recording_upload_tokens: RecordingUploadTokens::for_server(None, Some(secret)),
            ..TenantMiddlewareConfig::default()
        };
        let multi_tenant = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            ..single_user.clone()
        };
        let signer = RecordingUploadTokens::from_session_secret(secret);
        let grant = SessionImportGrant {
            executor_id: "exec-a",
            org_id: "11111111-2222-3333-4444-555555555555",
            owner_user_id: Some("alice"),
        };
        let chat = signer
            .mint_chat_history_import(grant, RECORDING_UPLOAD_TOKEN_TTL)
            .expect("mint");
        let sessions = signer.mint_session_import(grant, RECORDING_UPLOAD_TOKEN_TTL).expect("mint");
        let route = "/api/v1/chat-history/import";

        let (claims, tenant) =
            resolve_recording_upload_request(&single_user, &Method::POST, route, None, &chat)
                .expect("accepted on the chat import route");
        assert_eq!(
            claims.scope_kind(),
            Some(RecordingUploadScope::ChatHistoryImport)
        );
        assert_eq!(
            tenant.org_id().as_str(),
            TenantContext::default().org_id().as_str(),
            "a single-user server serves tenant zero"
        );
        assert!(
            matches!(
                resolve_recording_upload_request(&multi_tenant, &Method::POST, route, None, &chat),
                Err(TenantError::Forbidden(_))
            ),
            "a multi-tenant server does not serve the route"
        );
        for (method, path) in [
            (Method::GET, route),
            (Method::POST, "/api/v1/chat-history/sessions"),
            (Method::POST, "/api/v1/sessions/import"),
            (Method::POST, "/api/v1/sessions/import/held"),
            (
                Method::POST,
                "/api/v1/sessions/any-session/recording/append",
            ),
            (
                Method::POST,
                "/api/v1/sessions/any-session/recording/finalize",
            ),
            (Method::POST, "/api/v1/tasks"),
        ] {
            assert!(
                matches!(
                    resolve_recording_upload_request(&single_user, &method, path, None, &chat),
                    Err(TenantError::Forbidden(_))
                ),
                "{method} {path} must refuse a chat-history-import token"
            );
        }
        assert!(
            matches!(
                resolve_recording_upload_request(
                    &single_user,
                    &Method::POST,
                    route,
                    None,
                    &sessions
                ),
                Err(TenantError::Forbidden(_))
            ),
            "a session-import token does not admit the chat import route"
        );
        assert!(single_user.auth_config.validate_jwt(&chat).is_err());
    }

    // ==========================================================================
    // Unit Tests for Deployment Mode Detection
    // ==========================================================================

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_single_user_mode_uses_default_tenant() {
        // In single-user mode, we should get the default tenant without any JWT
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig::default(),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        };

        let req = HttpRequest::builder().uri("/api/v1/tasks").body(Body::empty()).unwrap();

        let result = resolve_tenant_context(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.sdk_tokens.clone(),
        )
        .await;
        assert!(result.is_ok());
        let tenant_ctx = result.unwrap();
        assert_eq!(tenant_ctx.org_id().as_str(), ah_local_db::DEFAULT_TENANT_ID);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_multi_tenant_requires_jwt() {
        // In multi-tenant mode, requests without JWT should fail
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            auth_config: AuthConfig::default(),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        };

        let req = HttpRequest::builder().uri("/api/v1/tasks").body(Body::empty()).unwrap();

        let result = resolve_tenant_context(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.sdk_tokens.clone(),
        )
        .await;
        assert!(result.is_err());
        match result {
            Err(TenantError::Unauthorized(_)) => {} // Expected
            _ => panic!("Expected Unauthorized error"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_multi_tenant_rejects_api_key_auth_scheme() {
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            auth_config: AuthConfig::with_api_key("secret-api-key".to_string()),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        };

        let req = HttpRequest::builder()
            .uri("/api/v1/tasks")
            .header(header::AUTHORIZATION, "ApiKey secret-api-key")
            .body(Body::empty())
            .unwrap();

        let result = resolve_tenant_context(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.sdk_tokens.clone(),
        )
        .await;
        assert!(matches!(result, Err(TenantError::Unauthorized(msg)) if msg.contains("ApiKey")));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_multi_tenant_rejects_ah_sdk_token_auth_scheme() {
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            auth_config: AuthConfig::default(),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        };

        let req = HttpRequest::builder()
            .uri("/api/v1/tasks/task-1/loop-state")
            .header(header::AUTHORIZATION, "AhSdkToken token")
            .body(Body::empty())
            .unwrap();

        let result = resolve_tenant_context(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.sdk_tokens.clone(),
        )
        .await;
        assert!(
            matches!(result, Err(TenantError::Unauthorized(msg)) if msg.contains("AhSdkToken"))
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_multi_tenant_accepts_tenant_scoped_sdk_token() {
        let org_id = "123e4567-e89b-12d3-a456-426614174000";
        let issuer = Arc::new(SdkTokenIssuer::with_secret(b"tenant-sdk-secret".to_vec()));
        let token = issuer
            .mint_manager_token_for_tenant("task-1", Some(org_id))
            .expect("mint tenant SDK token");
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            auth_config: AuthConfig::default(),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: Some(issuer),
            recording_upload_tokens: None,
            ui_auth: None,
        };

        let req = HttpRequest::builder()
            .uri("/api/v1/tasks/task-1/loop-state")
            .header(header::AUTHORIZATION, format!("AhSdkToken {token}"))
            .body(Body::empty())
            .unwrap();

        let (team_ctx, principal, claims) = resolve_tenant_request(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.hosted_request_pool.as_ref(),
            config.sdk_tokens.clone(),
        )
        .await
        .expect("tenant SDK token should resolve tenant context");
        assert_eq!(team_ctx.tenant().org_id().as_str(), org_id);
        assert!(team_ctx.team().is_none());
        assert_eq!(principal, AuthenticatedTenantPrincipal::default());
        assert!(
            !principal.can_access_org_level_resources(),
            "an SDK tenant hint without live membership must not invent organization authority"
        );
        assert!(claims.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_single_user_preserves_api_key_and_sdk_default_tenant_behavior() {
        let issuer = Arc::new(SdkTokenIssuer::with_secret(
            b"single-user-sdk-secret".to_vec(),
        ));
        let sdk_token = issuer.mint_manager_token("task-1").expect("mint SDK token");
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig::with_api_key("secret-api-key".to_string()),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: Some(issuer),
            recording_upload_tokens: None,
            ui_auth: None,
        };

        for auth in [
            "ApiKey secret-api-key".to_string(),
            format!("AhSdkToken {sdk_token}"),
        ] {
            let req = HttpRequest::builder()
                .uri("/api/v1/tasks")
                .header(header::AUTHORIZATION, auth)
                .body(Body::empty())
                .unwrap();
            let tenant_ctx = resolve_tenant_context(
                config.deployment_mode,
                TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
                config.auth_config.clone(),
                config.hosted_platform.clone(),
                config.sdk_tokens.clone(),
            )
            .await
            .expect("tenant context");
            assert_eq!(tenant_ctx.org_id().as_str(), ah_local_db::DEFAULT_TENANT_ID);
        }
    }

    /// Remote-Mode M2: a per-user API key configured under `[auth.api_keys]`
    /// resolves `AuthenticatedTenantPrincipal.user_id` to the mapped user in
    /// single-user mode, while an unknown key is still rejected (auth is not
    /// weakened) and never silently attributed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_oss_api_key_maps_to_user_principal() {
        let mut api_keys = std::collections::HashMap::new();
        api_keys.insert("sk-alice-team-01".to_string(), "alice".to_string());
        let auth_config = AuthConfig::with_api_keys(api_keys);
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config,
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        };

        // A request presenting the configured per-user key is attributed to alice.
        let req = HttpRequest::builder()
            .uri("/api/v1/tasks")
            .header(header::AUTHORIZATION, "ApiKey sk-alice-team-01")
            .body(Body::empty())
            .unwrap();
        let (team_ctx, principal, claims) = resolve_tenant_request(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.hosted_request_pool.as_ref(),
            config.sdk_tokens.clone(),
        )
        .await
        .expect("configured api key should resolve");
        assert_eq!(
            team_ctx.tenant().org_id().as_str(),
            ah_local_db::DEFAULT_TENANT_ID
        );
        assert_eq!(
            principal.user_id.as_deref(),
            Some("alice"),
            "the api_keys map must attribute the principal to its mapped user"
        );
        assert!(claims.is_none());

        // SECURITY: an unknown key is rejected, never attributed to any user.
        let bad = HttpRequest::builder()
            .uri("/api/v1/tasks")
            .header(header::AUTHORIZATION, "ApiKey sk-not-configured")
            .body(Body::empty())
            .unwrap();
        let result = resolve_tenant_request(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&bad).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.hosted_request_pool.as_ref(),
            config.sdk_tokens.clone(),
        )
        .await;
        assert!(
            matches!(result, Err(TenantError::Unauthorized(_))),
            "an unknown api key must be rejected, not silently attributed"
        );
    }

    /// Remote-Mode M2: an `X-User-Id` header resolves the principal's `user_id`
    /// in single-user mode (cooperative OSS attribution), while the tenant stays
    /// pinned to tenant-zero.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_oss_x_user_id_header_resolves_user_id() {
        let config = TenantMiddlewareConfig {
            deployment_mode: DeploymentMode::SingleUser,
            auth_config: AuthConfig::default(),
            hosted_platform: None,
            hosted_request_pool: None,
            sdk_tokens: None,
            recording_upload_tokens: None,
            ui_auth: None,
        };

        let req = HttpRequest::builder()
            .uri("/api/v1/tasks")
            .header(USER_ID_HEADER, "bob")
            .body(Body::empty())
            .unwrap();
        let (team_ctx, principal, _claims) = resolve_tenant_request(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&req).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.hosted_request_pool.as_ref(),
            config.sdk_tokens.clone(),
        )
        .await
        .expect("X-User-Id should resolve in single-user mode");
        assert_eq!(
            team_ctx.tenant().org_id().as_str(),
            ah_local_db::DEFAULT_TENANT_ID,
            "the cooperative attribution header must never widen tenant isolation"
        );
        assert_eq!(
            principal.user_id.as_deref(),
            Some("bob"),
            "the X-User-Id header must resolve the principal's user_id"
        );

        // A blank X-User-Id is ignored (no phantom attribution).
        let blank = HttpRequest::builder()
            .uri("/api/v1/tasks")
            .header(USER_ID_HEADER, "   ")
            .body(Body::empty())
            .unwrap();
        let (_team, principal, _claims) = resolve_tenant_request(
            config.deployment_mode,
            TenantRequestCredentials::from_request(&blank).expect("valid request credentials"),
            config.auth_config.clone(),
            config.hosted_platform.clone(),
            config.hosted_request_pool.as_ref(),
            config.sdk_tokens.clone(),
        )
        .await
        .expect("blank X-User-Id still resolves the default tenant");
        assert_eq!(
            principal.user_id, None,
            "a blank X-User-Id must not attribute a user"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_exempt_paths() {
        // Health check endpoints (without prefix)
        assert!(is_tenant_exempt_path("/healthz"));
        assert!(is_tenant_exempt_path("/readyz"));
        assert!(is_tenant_exempt_path("/version"));
        // Health check endpoints (with /api/v1 prefix)
        assert!(is_tenant_exempt_path("/api/v1/healthz"));
        assert!(is_tenant_exempt_path("/api/v1/readyz"));
        assert!(is_tenant_exempt_path("/api/v1/version"));
        assert!(is_tenant_exempt_path("/metrics"));
        // OpenAPI documentation
        assert!(is_tenant_exempt_path("/docs/"));
        assert!(is_tenant_exempt_path("/docs/swagger"));
        assert!(is_tenant_exempt_path("/openapi.json"));
        assert!(is_tenant_exempt_path("/api/v1/openapi.json"));
        assert!(is_tenant_exempt_path("/api/v1/auth/oauth/github/callback"));
        assert!(is_tenant_exempt_path("/api/v1/auth/logout"));
        assert!(is_tenant_exempt_path("/api/v1/auth/sso/acme/oidc/callback"));
        assert!(is_tenant_exempt_path("/api/v1/executors/enroll"));
        assert!(is_tenant_exempt_path("/api/v1/inbound-email/messages"));
        assert!(!is_tenant_exempt_path("/api/v1/inbound-email/messages/x"));
        assert!(is_tenant_exempt_path(
            "/api/v1/inbound-email/relay/mailgun/mime"
        ));
        assert!(is_tenant_exempt_path(
            "/api/v1/inbound-email/relay/sendgrid"
        ));
        assert!(is_tenant_exempt_path(
            "/api/v1/inbound-email/relay/postmark"
        ));
        assert!(!is_tenant_exempt_path(
            "/api/v1/inbound-email/relay/mailgun"
        ));
        assert!(is_tenant_exempt_path(
            "/api/v1/executors/bootstrap-pickup/executor-1"
        ));
        // Mock control for E2E tests
        assert!(is_tenant_exempt_path("/__mock__/control"));

        // API endpoints require tenant context
        assert!(!is_tenant_exempt_path("/api/v1/tasks"));
        assert!(!is_tenant_exempt_path("/api/v1/sessions"));
        assert!(!is_tenant_exempt_path("/api/v1/executors/bootstrap-token"));
    }

    /// Only the two forge webhook shapes the operator decision of 2026-11-18
    /// admits are exempt: the GitHub App's one-segment route and GitLab's
    /// per-install `{install_id}/{secret}` route. Every other chat webhook
    /// shape (another network, GitLab's former one-segment URL, a non-numeric
    /// install id, an extra or empty segment) still needs a tenant.
    #[test]
    fn forge_webhook_exemption_admits_only_the_decided_shapes() {
        assert!(is_tenant_exempt_path(
            "/api/v1/chat/github/webhook/app-route"
        ));
        assert!(is_tenant_exempt_path(
            "/api/v1/chat/gitlab/webhook/42/s3cret"
        ));

        for refused in [
            "/api/v1/chat/github/webhook/",
            "/api/v1/chat/github/webhook/a/b",
            "/api/v1/chat/gitlab/webhook/s3cret",
            "/api/v1/chat/gitlab/webhook/x42/s3cret",
            "/api/v1/chat/gitlab/webhook/42/",
            "/api/v1/chat/gitlab/webhook//s3cret",
            "/api/v1/chat/gitlab/webhook/42/s3cret/extra",
            "/api/v1/chat/slack/webhook/s3cret",
            "/api/v1/chat/linear/webhook/42/s3cret",
            "/api/v1/chat/gitlab/webhook-rescue/42",
        ] {
            assert!(
                !is_tenant_exempt_path(refused),
                "{refused} must need a tenant"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn llm_proxy_service_exemption_is_method_and_path_exact() {
        let introspect = "/api/v1/llm-proxy/tokens/introspect";
        let registration = "/api/v1/llm-proxy/registration";
        assert!(is_llm_proxy_service_request(&Method::POST, introspect));
        assert!(is_llm_proxy_service_request(&Method::PUT, registration));
        // The device's read of the report is a user route.
        assert!(!is_llm_proxy_service_request(&Method::GET, registration));
        assert!(!is_llm_proxy_service_request(&Method::GET, introspect));
        for path in [
            "/api/v1/llm-proxy/device-tokens",
            "/api/v1/llm-proxy/service-tokens",
            "/api/v1/llm-proxy/tokens",
            "/api/v1/llm-proxy/registration/x",
            "/api/v1/llm-proxy/tokens/introspect/x",
        ] {
            assert!(!is_llm_proxy_service_request(&Method::POST, path), "{path}");
            assert!(!is_llm_proxy_service_request(&Method::PUT, path), "{path}");
            assert!(!is_tenant_exempt_path(path), "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agentharborfs_share_bearer_exemption_is_narrow() {
        assert!(is_agentharborfs_share_bearer_request(
            &Method::GET,
            "/api/v1/agentharborfs/branches/branch-1/manifest",
            Some("Bearer ahct_share-token")
        ));
        assert!(is_agentharborfs_share_bearer_request(
            &Method::HEAD,
            "/api/v1/agentharborfs/blobs/b3/abc123",
            Some("Bearer ahct_share-token")
        ));

        assert!(!is_agentharborfs_share_bearer_request(
            &Method::POST,
            "/api/v1/agentharborfs/branches/branch-1/manifest",
            Some("Bearer ahct_share-token")
        ));
        assert!(!is_agentharborfs_share_bearer_request(
            &Method::GET,
            "/api/v1/tasks",
            Some("Bearer ahct_share-token")
        ));
        assert!(!is_agentharborfs_share_bearer_request(
            &Method::GET,
            "/api/v1/agentharborfs/branches/branch-1/status",
            Some("Bearer ahct_share-token")
        ));
        assert!(!is_agentharborfs_share_bearer_request(
            &Method::GET,
            "/api/v1/agentharborfs/branches/branch-1/manifest",
            Some("Bearer regular-jwt")
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_tenant_from_claims_valid() {
        let claims = Claims {
            sub: "user-123".to_string(),
            exp: 9999999999,
            iss: None,
            aud: None,
            org_id: Some("123e4567-e89b-12d3-a456-426614174000".to_string()),
            project_id: None,
            roles: vec![],
            active_team_id: None,
        };

        let result = extract_tenant_from_claims(&claims);
        assert!(result.is_ok());
        let tenant_ctx = result.unwrap();
        assert_eq!(
            tenant_ctx.org_id().as_str(),
            "123e4567-e89b-12d3-a456-426614174000"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn jwt_principal_role_prefers_canonical_authority_independent_of_claim_order() {
        let roles =
            |values: &[&str]| values.iter().map(|value| (*value).to_string()).collect::<Vec<_>>();

        assert_eq!(
            jwt_principal_role(&roles(&["user", "operator"])).as_deref(),
            Some("operator")
        );
        assert_eq!(
            jwt_principal_role(&roles(&["operator", "user"])).as_deref(),
            Some("operator")
        );
        assert_eq!(
            jwt_principal_role(&roles(&["viewer", "owner", "operator"])).as_deref(),
            Some("owner")
        );
        assert_eq!(
            jwt_principal_role(&roles(&["project-reviewer", "viewer"])).as_deref(),
            Some("project-reviewer")
        );
        assert_eq!(jwt_principal_role(&roles(&["", "  "])), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_tenant_from_claims_missing() {
        let claims = Claims {
            sub: "user-123".to_string(),
            exp: 9999999999,
            iss: None,
            aud: None,
            org_id: None,
            project_id: None,
            roles: vec![],
            active_team_id: None,
        };

        let result = extract_tenant_from_claims(&claims);
        assert!(result.is_err());
        match result {
            Err(TenantError::Forbidden(msg)) => {
                assert!(msg.contains("missing org_id"));
            }
            _ => panic!("Expected Forbidden error"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_tenant_from_claims_invalid_uuid() {
        let claims = Claims {
            sub: "user-123".to_string(),
            exp: 9999999999,
            iss: None,
            aud: None,
            org_id: Some("not-a-valid-uuid".to_string()),
            project_id: None,
            roles: vec![],
            active_team_id: None,
        };

        let result = extract_tenant_from_claims(&claims);
        assert!(result.is_err());
        match result {
            Err(TenantError::Forbidden(msg)) => {
                assert!(msg.contains("Invalid org_id"));
            }
            _ => panic!("Expected Forbidden error"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn selected_team_header_requires_one_canonical_uuid() {
        let canonical = "11111111-1111-4111-8111-111111111111";
        let mut headers = HeaderMap::new();
        headers.insert(SELECTED_TEAM_HEADER, canonical.parse().unwrap());
        assert_eq!(
            selected_team_hint(&headers, None)
                .expect("canonical hint")
                .expect("selected team")
                .as_str(),
            canonical
        );

        let empty = HeaderMap::new();
        assert_eq!(
            selected_team_hint(
                &empty,
                Some(&format!(
                    "cursor=7&{SELECTED_TEAM_QUERY_PARAM}={canonical}&mode=observer"
                )),
            )
            .expect("canonical query hint")
            .expect("selected team")
            .as_str(),
            canonical
        );
        assert_eq!(
            selected_team_hint(
                &headers,
                Some(&format!("{SELECTED_TEAM_QUERY_PARAM}={canonical}&cursor=8")),
            )
            .expect("matching header and query hint")
            .expect("selected team")
            .as_str(),
            canonical
        );
        assert!(
            selected_team_hint(&empty, Some("cursor=9&mode=observer"))
                .expect("unrelated query parameters")
                .is_none()
        );

        for malformed in [
            "11111111111141118111111111111111",
            "11111111-1111-4111-8111-11111111111Z",
            "11111111-1111-4111-8111-11111111111A",
            "",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(SELECTED_TEAM_HEADER, malformed.parse().unwrap());
            assert!(matches!(
                selected_team_hint(&headers, None),
                Err(TenantError::Forbidden(_))
            ));
            assert!(matches!(
                selected_team_hint(
                    &HeaderMap::new(),
                    Some(&format!("{SELECTED_TEAM_QUERY_PARAM}={malformed}")),
                ),
                Err(TenantError::Forbidden(_))
            ));
        }

        let mut duplicated = HeaderMap::new();
        duplicated.append(SELECTED_TEAM_HEADER, canonical.parse().unwrap());
        duplicated.append(SELECTED_TEAM_HEADER, canonical.parse().unwrap());
        assert!(matches!(
            selected_team_hint(&duplicated, None),
            Err(TenantError::Forbidden(_))
        ));
        assert!(matches!(
            selected_team_hint(
                &HeaderMap::new(),
                Some(&format!(
                    "{SELECTED_TEAM_QUERY_PARAM}={canonical}&{SELECTED_TEAM_QUERY_PARAM}={canonical}"
                )),
            ),
            Err(TenantError::Forbidden(_))
        ));

        let other = "22222222-2222-4222-8222-222222222222";
        assert!(matches!(
            selected_team_hint(
                &headers,
                Some(&format!("{SELECTED_TEAM_QUERY_PARAM}={other}")),
            ),
            Err(TenantError::Forbidden(_))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tenant_error_unauthorized_response() {
        let error = TenantError::Unauthorized("test message".to_string());
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tenant_error_forbidden_response() {
        let error = TenantError::Forbidden("test message".to_string());
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}
