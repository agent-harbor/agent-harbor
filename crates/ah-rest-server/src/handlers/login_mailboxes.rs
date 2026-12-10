// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production login-mailbox entry point: the owner-scoped
//! `/api/v1/login-mailboxes` routes (`specs/Email-Login-Link-Forwarding.md`
//! § "Production Login-Mailbox Entry Point"; Inbound Email M3B, the CM5
//! broker wiring of Credential-Automation M23).
//!
//! These routes are the only production writer of the login-mailbox registry
//! and the only production caller of
//! [`EmailLinkAuthenticator`]: they set a mailbox up (mint and register its
//! `login-<token>` address), rotate and revoke it, open and close the pending
//! login a login driver needs before it triggers a provider's login mail, and
//! take the forwarded link on whichever replica serves the request.
//!
//! # Authorization
//!
//! * The owner is `(org_id, user_id)`: the request's tenant and authenticated
//!   user, as the credentials routes resolve them. No user is `401`.
//! * Only user sessions may act (an `ah login` JWT, a user API key, a hosted
//!   browser session). A task-scoped SDK token or an executor's
//!   recording-upload token is `403` — the middleware already confines both
//!   to their own routes, and the handlers refuse them again so no future
//!   allowlist change can open a login mailbox to a coding agent.
//! * Every statement is filtered by the owner, so another user's or
//!   organization's mailbox is `404`, exactly like a mailbox that does not
//!   exist. An organization `owner` or `operator` role widens nothing.
//!
//! # Storage
//!
//! The owner row (`inbound_login_mailbox_owners`, tenant-scoped) is read or
//! locked first in the owner organization's transaction —
//! [`ah_local_db::Database::begin_tenant_tx`] on hosted PostgreSQL, where the
//! table is under forced row-level security — and only then are the
//! tenant-less login tables touched by the mailbox id it holds
//! ([`InboundLoginMailboxOwners`]). A server without an org-context provider
//! (SQLite, self-hosted PostgreSQL) uses a plain transaction; the explicit
//! owner filters scope it the same way.
//!
//! # Secrets
//!
//! The address is returned only by setup and rotate, and the link or code
//! only by take, which consumes the login in the same transaction. Nothing
//! logs them: log lines and audit rows carry the mailbox id and metadata
//! only, and every response carries `Cache-Control: no-store`.

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use ah_credentials::email_link::{EmailLinkAuthenticator, InboundAddress, InboxError};
use ah_credentials::inbound_address::{AddressTemplate, InboundAddressError, UserSlug};
use ah_credentials::login_sender_profiles::{
    CUSTOM_FORWARDING_CONFIRMATION_PROFILE, LoginSenderProfile, is_forwarding_confirmation_profile,
    validate_custom_confirmation_domain,
};
use ah_credentials::two_factor::{AutonomyLevel, AutonomyPolicy, RecordingLoginRequestSink};
use ah_credentials::validation::validate_account_name;
use ah_local_db::{
    CHANNEL_STATE_ACTIVE, CHANNEL_STATE_PENDING_VERIFICATION, ClosePendingOutcome,
    InboundLoginMailboxOwners, InboundLoginMailboxStore, LoginMailboxCreateOutcome,
    LoginMailboxOwnerRow, NewLoginMailbox, NewPendingLogin, RotatedAddress, TeamContext,
    TenantContext, login_token_sha256,
};
use ah_rest_api_contract::{
    ActivateLoginMailboxRequest, CreateLoginMailboxRequest, LoginMailboxAddressResponse,
    LoginMailboxArrival, LoginMailboxView, OpenPendingLoginRequest, OpenPendingLoginResponse,
    PendingLoginSummary, ProblemDetails, TakePendingLoginResponse,
    login_mailbox_problem as problem,
};

use crate::inbound_email::login_audit::{
    DbEmailLinkAuditSink, LoginMailboxAudit, LoginMailboxAuditDetails,
};
use crate::inbound_email::{InboundEmailSettings, RETRY_AFTER_SECS};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::recording_upload_auth::RecordingUploadAuthorization;
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;

/// Default window of a pending login, seconds.
pub const DEFAULT_PENDING_LOGIN_TTL_SECS: u64 = 300;
/// Shortest window a client may ask for, seconds.
pub const MIN_PENDING_LOGIN_TTL_SECS: u64 = 60;
/// Longest window a client may ask for, seconds.
pub const MAX_PENDING_LOGIN_TTL_SECS: u64 = 900;

/// The routes, relative to `/api/v1`. Mounted on every server: one without
/// inbound mailboxes answers every route `404 inbound-mailboxes-not-configured`.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/login-mailboxes",
            get(list_login_mailboxes).post(create_login_mailbox),
        )
        .route(
            "/login-mailboxes/:account",
            get(get_login_mailbox).delete(revoke_login_mailbox),
        )
        .route(
            "/login-mailboxes/:account/rotate",
            post(rotate_login_mailbox),
        )
        .route(
            "/login-mailboxes/:account/pending-logins",
            post(open_pending_login),
        )
        .route(
            "/login-mailboxes/:account/arrivals",
            get(list_login_mailbox_arrivals),
        )
        .route(
            "/login-mailboxes/:account/activate",
            post(activate_login_mailbox),
        )
        .route(
            "/login-mailboxes/:account/pending-logins/:nonce/take",
            post(take_pending_login),
        )
        .route(
            "/login-mailboxes/:account/pending-logins/:nonce",
            axum::routing::delete(close_pending_login),
        )
        .layer(axum::middleware::from_fn(no_store))
}

/// Every response of these routes, errors included, carries
/// `Cache-Control: no-store`: setup, rotate and take carry bearer material.
async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// ---------------------------------------------------------------------------
// Problems
// ---------------------------------------------------------------------------

/// A refusal of these routes: a Problem+JSON document whose `type` ends in
/// one of the [`problem`] codes. The detail never carries a secret.
#[derive(Debug)]
pub struct LoginMailboxProblem {
    status: StatusCode,
    code: &'static str,
    detail: String,
}

impl LoginMailboxProblem {
    fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
        }
    }

    fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            problem::UNAVAILABLE,
            detail,
        )
    }

    fn not_found(account: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            problem::NOT_FOUND,
            format!("no login mailbox for account {account}"),
        )
    }

    fn gone() -> Self {
        Self::new(
            StatusCode::GONE,
            problem::PENDING_LOGIN_GONE,
            "the pending login is consumed, closed, superseded or expired",
        )
    }
}

impl From<ah_local_db::Error> for LoginMailboxProblem {
    fn from(error: ah_local_db::Error) -> Self {
        // Database errors name the statement's failure, never bound values.
        tracing::warn!(error = %error, "login mailboxes: store failure");
        Self::unavailable("the login mailbox store is unavailable; retry later")
    }
}

impl From<sqlx::Error> for LoginMailboxProblem {
    fn from(error: sqlx::Error) -> Self {
        Self::from(ah_local_db::Error::from(error))
    }
}

impl IntoResponse for LoginMailboxProblem {
    fn into_response(self) -> Response {
        let body = ProblemDetails {
            problem_type: format!("{}{}", problem::TYPE_PREFIX, self.code),
            title: self.status.canonical_reason().unwrap_or("Error").to_string(),
            status: Some(self.status.as_u16()),
            detail: self.detail,
            errors: Default::default(),
        };
        let mut response = (self.status, Json(body)).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if self.status == StatusCode::SERVICE_UNAVAILABLE {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECS));
        }
        response
    }
}

type LmResult<T> = Result<T, LoginMailboxProblem>;

// ---------------------------------------------------------------------------
// Caller, configuration, transactions
// ---------------------------------------------------------------------------

/// The authenticated owner of the request.
struct Caller {
    tenant: TenantContext,
    org_id: String,
    user_id: String,
}

/// The credential extensions that are not user sessions.
struct NonUserCredentials {
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
}

/// Resolve the owner (module documentation, "Authorization").
async fn authorize(
    state: &AppState,
    team_ctx: &TeamContext,
    principal: &AuthenticatedTenantPrincipal,
    credentials: NonUserCredentials,
    operation: &str,
) -> LmResult<Caller> {
    let tenant = team_ctx.tenant().clone();
    if credentials.sdk.is_some() || credentials.recording.is_some() {
        LoginMailboxAudit::new(state.db.clone())
            .record(
                &tenant,
                operation,
                "forbidden",
                &LoginMailboxAuditDetails::default(),
            )
            .await;
        return Err(LoginMailboxProblem::new(
            StatusCode::FORBIDDEN,
            problem::FORBIDDEN_CREDENTIAL,
            "login mailboxes accept user sessions only",
        ));
    }
    let user_id = principal.user_id.clone().ok_or_else(|| {
        LoginMailboxProblem::new(
            StatusCode::UNAUTHORIZED,
            problem::UNAUTHENTICATED,
            "login mailboxes require an authenticated user",
        )
    })?;
    Ok(Caller {
        org_id: tenant.org_id().as_str().to_string(),
        tenant,
        user_id,
    })
}

/// The settings of a server with inbound mailboxes, or the `404` of one
/// without.
fn configured(state: &AppState) -> LmResult<(&InboundEmailSettings, &AddressTemplate)> {
    let settings = state.inbound_email.settings();
    let template = settings.address_template.as_ref().ok_or_else(|| {
        LoginMailboxProblem::new(
            StatusCode::NOT_FOUND,
            problem::NOT_CONFIGURED,
            "this server configures no inbound mailboxes ([inbound-email])",
        )
    })?;
    Ok((settings, template))
}

/// Begin the owner organization's transaction (module documentation,
/// "Storage").
async fn begin<'a>(
    state: &'a AppState,
    org_id: &str,
) -> LmResult<sqlx::Transaction<'a, sqlx::Any>> {
    if state.db.has_tenant_transaction_context() {
        Ok(state.db.begin_tenant_tx(org_id).await?)
    } else {
        Ok(state.db.pool().begin().await?)
    }
}

/// Parse a request document; anything else (raw sender domains included) is
/// `400`.
fn parse_body<T: DeserializeOwned>(body: &Bytes) -> LmResult<T> {
    serde_json::from_slice(body).map_err(|error| {
        LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_REQUEST,
            format!("invalid request body: {error}"),
        )
    })
}

fn from_millis(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms).single().unwrap_or(DateTime::<Utc>::MIN_UTC)
}

fn audit_details(row: &LoginMailboxOwnerRow) -> LoginMailboxAuditDetails {
    LoginMailboxAuditDetails {
        account: row.account.clone(),
        mailbox_id: Some(row.mailbox_id.clone()),
        slug: row.slug.clone(),
        ..LoginMailboxAuditDetails::default()
    }
}

/// The slug of a new address: the requested one, or the account name
/// lowercased with `_` mapped to `-`; `None` under a slug-less template.
fn address_slug(
    template: &AddressTemplate,
    account: &str,
    requested: Option<&str>,
) -> LmResult<Option<UserSlug>> {
    if !template.has_slug() {
        return Ok(None);
    }
    let raw = match requested {
        Some(slug) => slug.to_string(),
        None => account.to_ascii_lowercase().replace('_', "-"),
    };
    UserSlug::new(&raw).map(Some).map_err(|error| {
        LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_SLUG,
            format!("invalid slug: {error}"),
        )
    })
}

/// Mint an address for `mailbox_id`; a slug too long for the 64-octet local
/// part is `400 slug-too-long` (the address is never truncated).
fn mint_address(
    template: &AddressTemplate,
    mailbox_id: &str,
    slug: Option<UserSlug>,
) -> LmResult<InboundAddress> {
    InboundAddress::mint(mailbox_id, slug, template).map_err(|error| match error {
        InboundAddressError::LocalPartTooLong { .. } => LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::SLUG_TOO_LONG,
            "the slug makes the address's local part longer than 64 octets",
        ),
        other => LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_SLUG,
            format!("the address cannot be minted: {other}"),
        ),
    })
}

/// The mailbox's metadata view: its open, unexpired pending login, if any.
async fn view(
    conn: &mut sqlx::AnyConnection,
    row: LoginMailboxOwnerRow,
    now: DateTime<Utc>,
) -> LmResult<LoginMailboxView> {
    let pending = InboundLoginMailboxOwners::pending_logins(conn, &row.mailbox_id).await?;
    let pending_login = pending
        .into_iter()
        .rev()
        .find(|login| login.expires_at >= now.timestamp_millis())
        .and_then(|login| {
            Some(PendingLoginSummary {
                nonce: Uuid::parse_str(&login.nonce).ok()?,
                profile: row.pending_profile.clone(),
                expires_at: from_millis(login.expires_at),
            })
        });
    Ok(LoginMailboxView {
        account: row.account,
        slug: row.slug,
        registered_at: from_millis(row.created_at),
        rotated_at: row.rotated_at.map(from_millis),
        pending_login,
        channel_state: row.channel_state,
        activated_at: row.activated_at.map(from_millis),
    })
}

/// The sender profile an open names: a built-in or deployment profile, or
/// the setup-scoped forwarding-confirmation profile of a Tier-2 setup with
/// its one sender domain, refused when the domain overlaps a login sender
/// domain or the deployment's mail domain
/// (`specs/Email-Login-Link-Forwarding.md` § 5, "Inputs the harness
/// supplies, never the page").
fn resolve_open_profile(
    settings: &InboundEmailSettings,
    template: &AddressTemplate,
    request: &OpenPendingLoginRequest,
) -> LmResult<LoginSenderProfile> {
    if request.profile == CUSTOM_FORWARDING_CONFIRMATION_PROFILE {
        let domain = request.confirmation_sender_domain.as_deref().ok_or_else(|| {
            LoginMailboxProblem::new(
                StatusCode::BAD_REQUEST,
                problem::INVALID_REQUEST,
                "custom-forwarding-confirmation needs confirmationSenderDomain",
            )
        })?;
        let domain = validate_custom_confirmation_domain(
            domain,
            &settings.login_sender_profiles,
            Some(template.domain()),
        )
        .map_err(|error| {
            LoginMailboxProblem::new(
                StatusCode::BAD_REQUEST,
                problem::CONFIRMATION_DOMAIN_REFUSED,
                error.to_string(),
            )
        })?;
        return Ok(LoginSenderProfile {
            name: CUSTOM_FORWARDING_CONFIRMATION_PROFILE.to_string(),
            sender_domains: vec![domain],
            subject_contains: None,
            link_shape: None,
            built_in: false,
        });
    }
    if request.confirmation_sender_domain.is_some() {
        return Err(LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_REQUEST,
            "confirmationSenderDomain is taken by custom-forwarding-confirmation only",
        ));
    }
    settings.login_sender_profiles.get(&request.profile).cloned().ok_or_else(|| {
        LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::UNKNOWN_PROFILE,
            format!("unknown sender profile {:?}", request.profile),
        )
    })
}

fn parse_nonce(raw: &str) -> LmResult<Uuid> {
    Uuid::parse_str(raw).map_err(|_| {
        LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_REQUEST,
            "the pending-login nonce is not a UUID",
        )
    })
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `POST /api/v1/login-mailboxes`: set up the caller's login mailbox for one
/// account. The address appears in this response and in rotate's only.
#[utoipa::path(
    post,
    path = "/api/v1/login-mailboxes",
    request_body = CreateLoginMailboxRequest,
    responses(
        (status = 201, description = "Set up; the address is shown once", body = LoginMailboxAddressResponse),
        (status = 400, description = "invalid-account, invalid-slug, slug-too-long or invalid-request", body = ProblemDetails),
        (status = 401, description = "No authenticated user", body = ProblemDetails),
        (status = 403, description = "Not a user session", body = ProblemDetails),
        (status = 404, description = "inbound-mailboxes-not-configured", body = ProblemDetails),
        (status = 409, description = "login-mailbox-exists or login-mailbox-limit", body = ProblemDetails),
        (status = 503, description = "login-mailbox-unavailable (Retry-After)", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn create_login_mailbox(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    body: Bytes,
) -> LmResult<Response> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "register",
    )
    .await?;
    let (settings, template) = configured(&state)?;
    let request: CreateLoginMailboxRequest = parse_body(&body)?;
    validate_account_name(&request.account).map_err(|_| {
        LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_ACCOUNT,
            "the account name must be 1-64 characters of [A-Za-z0-9] joined by single '-' or '_'",
        )
    })?;
    let channel_state = match request.channel_state.as_deref() {
        None | Some(CHANNEL_STATE_ACTIVE) => CHANNEL_STATE_ACTIVE,
        Some(CHANNEL_STATE_PENDING_VERIFICATION) => CHANNEL_STATE_PENDING_VERIFICATION,
        Some(_) => {
            return Err(LoginMailboxProblem::new(
                StatusCode::BAD_REQUEST,
                problem::INVALID_REQUEST,
                "channelState must be active or pending-verification",
            ));
        }
    };
    let slug = address_slug(template, &request.account, request.slug.as_deref())?;
    let mailbox_id = Uuid::now_v7().to_string();
    let address = mint_address(template, &mailbox_id, slug)?;
    let token_sha256 = login_token_sha256(address.token().as_str());
    let now = Utc::now();

    let mut tx = begin(&state, &caller.org_id).await?;
    let outcome = InboundLoginMailboxOwners::create(
        tx.as_mut(),
        &NewLoginMailbox {
            mailbox_id: &mailbox_id,
            org_id: &caller.org_id,
            user_id: &caller.user_id,
            account: &request.account,
            slug: address.slug().map(UserSlug::as_str),
            token_sha256: &token_sha256,
            created_at: now.timestamp_millis(),
            max_per_user: settings.max_login_mailboxes_per_user,
            channel_state,
        },
    )
    .await?;
    let row = match outcome {
        LoginMailboxCreateOutcome::Created(row) => {
            tx.commit().await?;
            *row
        }
        LoginMailboxCreateOutcome::Exists => {
            tx.rollback().await?;
            return Err(LoginMailboxProblem::new(
                StatusCode::CONFLICT,
                problem::EXISTS,
                format!(
                    "account {} already has a login mailbox; rotate it instead",
                    request.account
                ),
            ));
        }
        LoginMailboxCreateOutcome::LimitReached { limit } => {
            tx.rollback().await?;
            return Err(LoginMailboxProblem::new(
                StatusCode::CONFLICT,
                problem::LIMIT,
                format!("at most {limit} login mailboxes per user"),
            ));
        }
    };
    tracing::info!(mailbox_id = %row.mailbox_id, "login mailbox set up");
    LoginMailboxAudit::new(state.db.clone())
        .record(&caller.tenant, "register", "ok", &audit_details(&row))
        .await;
    let response = LoginMailboxAddressResponse {
        account: row.account,
        slug: row.slug,
        address: address.address().to_string(),
        registered_at: now,
    };
    Ok((StatusCode::CREATED, Json(response)).into_response())
}

/// `GET /api/v1/login-mailboxes`: the caller's login mailboxes, metadata only.
#[utoipa::path(
    get,
    path = "/api/v1/login-mailboxes",
    responses(
        (status = 200, description = "The caller's mailboxes (never an address)", body = [LoginMailboxView]),
        (status = 401, description = "No authenticated user", body = ProblemDetails),
        (status = 404, description = "inbound-mailboxes-not-configured", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn list_login_mailboxes(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
) -> LmResult<Json<Vec<LoginMailboxView>>> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "list",
    )
    .await?;
    configured(&state)?;
    let now = Utc::now();
    let mut tx = begin(&state, &caller.org_id).await?;
    let rows =
        InboundLoginMailboxOwners::list(tx.as_mut(), &caller.org_id, &caller.user_id).await?;
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        views.push(view(tx.as_mut(), row, now).await?);
    }
    tx.commit().await?;
    Ok(Json(views))
}

/// `GET /api/v1/login-mailboxes/{account}`: one mailbox, metadata only.
#[utoipa::path(
    get,
    path = "/api/v1/login-mailboxes/{account}",
    params(("account" = String, Path, description = "The registry account name")),
    responses(
        (status = 200, description = "The mailbox (never an address)", body = LoginMailboxView),
        (status = 404, description = "No such mailbox of the caller, or inbound-mailboxes-not-configured", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn get_login_mailbox(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path(account): Path<String>,
) -> LmResult<Json<LoginMailboxView>> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "get",
    )
    .await?;
    configured(&state)?;
    let mut tx = begin(&state, &caller.org_id).await?;
    let row =
        InboundLoginMailboxOwners::get(tx.as_mut(), &caller.org_id, &caller.user_id, &account)
            .await?
            .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    let view = view(tx.as_mut(), row, Utc::now()).await?;
    tx.commit().await?;
    Ok(Json(view))
}

/// `POST /api/v1/login-mailboxes/{account}/rotate`: register a fresh address
/// and unregister the previous one, closing any open pending login, in one
/// transaction.
#[utoipa::path(
    post,
    path = "/api/v1/login-mailboxes/{account}/rotate",
    params(("account" = String, Path, description = "The registry account name")),
    responses(
        (status = 200, description = "Rotated; the new address is shown once", body = LoginMailboxAddressResponse),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails),
        (status = 503, description = "login-mailbox-unavailable (Retry-After)", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn rotate_login_mailbox(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path(account): Path<String>,
) -> LmResult<Response> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "rotate",
    )
    .await?;
    let (_, template) = configured(&state)?;
    let now = Utc::now();
    let mut tx = begin(&state, &caller.org_id).await?;
    let mut mint_problem = None;
    let rotated = InboundLoginMailboxOwners::rotate(
        tx.as_mut(),
        &caller.org_id,
        &caller.user_id,
        &account,
        now.timestamp_millis(),
        |row| {
            // The stored slug was valid when the mailbox was set up.
            let slug = if template.has_slug() {
                row.slug.as_deref().and_then(|slug| UserSlug::new(slug).ok())
            } else {
                None
            };
            match mint_address(template, &row.mailbox_id, slug) {
                Ok(address) => Ok(RotatedAddress {
                    token_sha256: login_token_sha256(address.token().as_str()),
                    slug: address.slug().map(|slug| slug.as_str().to_string()),
                    value: Some(address),
                }),
                Err(problem) => {
                    mint_problem = Some(problem);
                    Err(ah_local_db::Error::generic(
                        "the rotated address could not be minted",
                    ))
                }
            }
        },
    )
    .await;
    let rotated = match rotated {
        Ok(rotated) => rotated,
        Err(error) => return Err(mint_problem.unwrap_or_else(|| error.into())),
    };
    let Some((change, Some(address))) = rotated else {
        return Err(LoginMailboxProblem::not_found(&account));
    };
    tx.commit().await?;
    tracing::info!(mailbox_id = %change.owner.mailbox_id, "login mailbox rotated");
    let audit = LoginMailboxAudit::new(state.db.clone());
    audit
        .record(
            &caller.tenant,
            "rotate",
            "ok",
            &audit_details(&change.owner),
        )
        .await;
    for nonce in &change.closed_logins {
        audit
            .record(
                &caller.tenant,
                "close",
                "ok",
                &LoginMailboxAuditDetails {
                    nonce: Some(nonce.clone()),
                    ..audit_details(&change.owner)
                },
            )
            .await;
    }
    Ok((
        StatusCode::OK,
        Json(LoginMailboxAddressResponse {
            account: change.owner.account,
            slug: change.owner.slug,
            address: address.address().to_string(),
            registered_at: now,
        }),
    )
        .into_response())
}

/// `DELETE /api/v1/login-mailboxes/{account}`: unregister the address, close
/// the pending login (held mail deleted) and delete the owner row, in one
/// transaction.
#[utoipa::path(
    delete,
    path = "/api/v1/login-mailboxes/{account}",
    params(("account" = String, Path, description = "The registry account name")),
    responses(
        (status = 204, description = "Revoked"),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails),
        (status = 503, description = "login-mailbox-unavailable (Retry-After)", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn revoke_login_mailbox(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path(account): Path<String>,
) -> LmResult<StatusCode> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "unregister",
    )
    .await?;
    configured(&state)?;
    let mut tx = begin(&state, &caller.org_id).await?;
    let change =
        InboundLoginMailboxOwners::delete(tx.as_mut(), &caller.org_id, &caller.user_id, &account)
            .await?
            .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    tx.commit().await?;
    tracing::info!(mailbox_id = %change.owner.mailbox_id, "login mailbox revoked");
    LoginMailboxAudit::new(state.db.clone())
        .record(
            &caller.tenant,
            "unregister",
            "ok",
            &audit_details(&change.owner),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/login-mailboxes/{account}/pending-logins`: open a pending
/// login with a sender profile, superseding (closing) any other open login of
/// the mailbox.
#[utoipa::path(
    post,
    path = "/api/v1/login-mailboxes/{account}/pending-logins",
    params(("account" = String, Path, description = "The registry account name")),
    request_body = OpenPendingLoginRequest,
    responses(
        (status = 201, description = "Opened", body = OpenPendingLoginResponse),
        (status = 400, description = "unknown-sender-profile, invalid-ttl or invalid-request", body = ProblemDetails),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails),
        (status = 503, description = "login-mailbox-unavailable (Retry-After)", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn open_pending_login(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path(account): Path<String>,
    body: Bytes,
) -> LmResult<Response> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "open",
    )
    .await?;
    let (settings, template) = configured(&state)?;
    let request: OpenPendingLoginRequest = parse_body(&body)?;
    let purpose = match request.purpose.as_deref() {
        None | Some("login") => "login",
        Some("probe") => "probe",
        Some(_) => {
            return Err(LoginMailboxProblem::new(
                StatusCode::BAD_REQUEST,
                problem::INVALID_REQUEST,
                "purpose must be login or probe",
            ));
        }
    };
    let profile = resolve_open_profile(settings, template, &request)?;
    let confirmation = is_forwarding_confirmation_profile(&profile.name);
    if purpose == "probe" && confirmation {
        return Err(LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_REQUEST,
            "a delivery probe opens a login sender profile, not a forwarding-confirmation one",
        ));
    }
    let ttl_secs = request.ttl_seconds.unwrap_or(DEFAULT_PENDING_LOGIN_TTL_SECS);
    if !(MIN_PENDING_LOGIN_TTL_SECS..=MAX_PENDING_LOGIN_TTL_SECS).contains(&ttl_secs) {
        return Err(LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::INVALID_TTL,
            format!(
                "ttlSeconds must be between {MIN_PENDING_LOGIN_TTL_SECS} and \
                 {MAX_PENDING_LOGIN_TTL_SECS}"
            ),
        ));
    }
    let now = Utc::now();
    let expires_at = now + Duration::seconds(ttl_secs as i64);
    // Logins whose window has passed are pruned with their held mail on every
    // open, as `LoginMailboxes::open` does (Communication-Channels.md
    // "Bounded growth").
    InboundLoginMailboxStore::new(state.db.pool())
        .prune_expired(now.timestamp_millis())
        .await?;

    let nonce = Uuid::now_v7();
    let nonce_text = nonce.to_string();
    let mut tx = begin(&state, &caller.org_id).await?;
    // Write first: the state check below reads the owner row before the open
    // writes, and on SQLite a deferred transaction that read first fails at
    // once with SQLITE_BUSY when another connection holds the write lock
    // (`InboundLoginMailboxOwners::take_writer`); opens failed with `503`
    // while the server's start-up tasks were writing.
    InboundLoginMailboxOwners::take_writer(tx.as_mut()).await?;
    // A mailbox Tier 2 registered consumes no login mail until the gate
    // activated it: only probes and forwarding confirmations are opened.
    let current =
        InboundLoginMailboxOwners::get(tx.as_mut(), &caller.org_id, &caller.user_id, &account)
            .await?
            .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    if current.channel_state == CHANNEL_STATE_PENDING_VERIFICATION
        && purpose == "login"
        && !confirmation
    {
        tx.rollback().await?;
        LoginMailboxAudit::new(state.db.clone())
            .record(
                &caller.tenant,
                "open",
                "channel-not-active",
                &LoginMailboxAuditDetails {
                    profile: Some(profile.name.clone()),
                    purpose: Some(purpose.to_string()),
                    ..audit_details(&current)
                },
            )
            .await;
        return Err(LoginMailboxProblem::new(
            StatusCode::CONFLICT,
            problem::CHANNEL_NOT_ACTIVE,
            format!(
                "the login mailbox of account {account} is pending verification: it consumes no \
                 login mail until its forwarding rule passed the scope and delivery gate"
            ),
        ));
    }
    let (row, superseded) = InboundLoginMailboxOwners::open_pending_with_purpose(
        tx.as_mut(),
        &caller.org_id,
        &caller.user_id,
        &account,
        &NewPendingLogin {
            nonce: &nonce_text,
            allowed_sender_domains: &profile.sender_domains,
            subject_contains: profile.subject_contains.as_deref(),
            issued_at: now.timestamp_millis(),
            expires_at: expires_at.timestamp_millis(),
        },
        &profile.name,
        purpose,
    )
    .await?
    .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    tx.commit().await?;
    tracing::info!(mailbox_id = %row.mailbox_id, %nonce, "pending login opened");

    let audit = LoginMailboxAudit::new(state.db.clone());
    for old in &superseded {
        audit
            .record(
                &caller.tenant,
                "superseded",
                "ok",
                &LoginMailboxAuditDetails {
                    nonce: Some(old.clone()),
                    ..audit_details(&row)
                },
            )
            .await;
    }
    audit
        .record(
            &caller.tenant,
            "open",
            "ok",
            &LoginMailboxAuditDetails {
                profile: Some(profile.name.clone()),
                nonce: Some(nonce_text),
                expires_at: Some(expires_at),
                purpose: Some(purpose.to_string()),
                ..audit_details(&row)
            },
        )
        .await;
    Ok((
        StatusCode::CREATED,
        Json(OpenPendingLoginResponse {
            nonce,
            profile: profile.name,
            sender_domains: profile.sender_domains,
            expires_at,
        }),
    )
        .into_response())
}

/// `POST /api/v1/login-mailboxes/{account}/pending-logins/{nonce}/take`:
/// take the forwarded link or code of the open login, consuming it. `204`
/// while nothing is held yet.
#[utoipa::path(
    post,
    path = "/api/v1/login-mailboxes/{account}/pending-logins/{nonce}/take",
    params(
        ("account" = String, Path, description = "The registry account name"),
        ("nonce" = String, Path, description = "The pending login's nonce")
    ),
    responses(
        (status = 200, description = "Consumed: the link or code", body = TakePendingLoginResponse),
        (status = 204, description = "Nothing held yet; poll again"),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails),
        (status = 410, description = "pending-login-gone, or refused:<code> when the held mail carried no link", body = ProblemDetails),
        (status = 503, description = "login-mailbox-unavailable or login-mail-key-mismatch (Retry-After)", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn take_pending_login(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path((account, nonce)): Path<(String, String)>,
) -> LmResult<Response> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "take",
    )
    .await?;
    configured(&state)?;
    let nonce = parse_nonce(&nonce)?;
    let now = Utc::now();

    // The nonce must be the open login of the caller's mailbox.
    let mut tx = begin(&state, &caller.org_id).await?;
    let row =
        InboundLoginMailboxOwners::get(tx.as_mut(), &caller.org_id, &caller.user_id, &account)
            .await?
            .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    let pending = InboundLoginMailboxOwners::pending_logins(tx.as_mut(), &row.mailbox_id).await?;
    tx.commit().await?;
    let audit = LoginMailboxAudit::new(state.db.clone());
    let details = LoginMailboxAuditDetails {
        profile: row.pending_profile.clone(),
        nonce: Some(nonce.to_string()),
        ..audit_details(&row)
    };
    let open = pending
        .iter()
        .find(|login| login.nonce == nonce.to_string())
        .filter(|login| login.expires_at >= now.timestamp_millis());
    if open.is_none() {
        audit.record(&caller.tenant, "take", "gone", &details).await;
        return Err(LoginMailboxProblem::gone());
    }

    // Registering the mailbox is the owner's opt-in to the PlusEmail rung for
    // it on this server (the spec's Decision 3): the policy grants PlusEmail
    // to this mailbox id only.
    let mut policy = AutonomyPolicy::new(AutonomyLevel::HumanAlways);
    policy.set_account(row.mailbox_id.clone(), AutonomyLevel::PlusEmail);
    // Never raised: the policy above permits the take.
    let login_requests = RecordingLoginRequestSink::new();
    let link_audit = DbEmailLinkAuditSink::new(state.db.clone(), caller.tenant.clone());
    let authenticator = EmailLinkAuthenticator::new(
        row.mailbox_id.clone(),
        state.inbound_login_mailboxes.as_ref(),
        &policy,
        &login_requests,
        &link_audit,
    );
    let resolved = authenticator.resolve(now).await;
    // A consumed link is audited before it leaves the server.
    link_audit.flush().await;
    let resolved = match resolved {
        Ok(resolved) => resolved,
        Err(ah_credentials::Error::Inbox(InboxError::Empty)) => {
            audit.record(&caller.tenant, "take", "empty", &details).await;
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        Err(ah_credentials::Error::Inbox(InboxError::Refused(refusal))) => {
            let outcome = format!("refused:{}", refusal.as_str());
            audit.record(&caller.tenant, "take", &outcome, &details).await;
            return Err(LoginMailboxProblem::new(
                StatusCode::GONE,
                problem::PENDING_LOGIN_GONE,
                format!("the held login mail was refused ({outcome}); the login is consumed"),
            ));
        }
        Err(ah_credentials::Error::Inbox(InboxError::KeyMismatch)) => {
            audit.record(&caller.tenant, "take", "key_mismatch", &details).await;
            tracing::error!(
                mailbox_id = %row.mailbox_id,
                "held login mail does not open with this server's key; the replicas must share {}",
                ah_local_db::INBOUND_LOGIN_MAIL_KEY_ENV
            );
            return Err(LoginMailboxProblem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                problem::KEY_MISMATCH,
                "the held login mail was sealed under another replica's key; retry on a \
                 correctly keyed replica",
            ));
        }
        Err(error) => {
            audit.record(&caller.tenant, "take", "unavailable", &details).await;
            tracing::warn!(
                mailbox_id = %row.mailbox_id,
                error = error.public_classification(),
                "login mailboxes: take failed"
            );
            return Err(LoginMailboxProblem::unavailable(
                "the login mailbox is unavailable; retry later",
            ));
        }
    };
    if resolved.nonce != nonce {
        // One open login per mailbox makes the account's oldest held mail
        // always this login's; anything else is an internal invariant
        // failure (the mail of the other login is consumed and not returned).
        tracing::error!(
            mailbox_id = %row.mailbox_id,
            requested = %nonce,
            taken = %resolved.nonce,
            "login mailboxes: a take consumed another pending login's mail"
        );
        return Err(LoginMailboxProblem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal invariant failure: the take consumed another pending login",
        ));
    }
    if row.pending_purpose.as_deref() == Some("probe") {
        // The Tier-2 gate's positive probe: the mail arrived, which is all
        // it proves. Its link or code is wiped here, never returned and never
        // followed; the server remembers the probe for the activation.
        let sender_domain = resolved.sender_domain.clone();
        drop(resolved);
        let mut tx = begin(&state, &caller.org_id).await?;
        InboundLoginMailboxOwners::record_probe_taken(
            tx.as_mut(),
            &row.mailbox_id,
            &nonce.to_string(),
        )
        .await?;
        tx.commit().await?;
        audit
            .record(
                &caller.tenant,
                "take",
                "probe",
                &LoginMailboxAuditDetails {
                    sender_domain: Some(sender_domain.clone()),
                    purpose: Some("probe".to_string()),
                    ..details
                },
            )
            .await;
        tracing::info!(mailbox_id = %row.mailbox_id, %nonce, "delivery probe taken and wiped");
        return Ok((
            StatusCode::OK,
            Json(TakePendingLoginResponse {
                nonce,
                sender_domain,
                link: None,
                code: None,
                consumed_at: now,
            }),
        )
            .into_response());
    }
    audit
        .record(
            &caller.tenant,
            "take",
            "ok",
            &LoginMailboxAuditDetails {
                sender_domain: Some(resolved.sender_domain.clone()),
                ..details
            },
        )
        .await;
    tracing::info!(mailbox_id = %row.mailbox_id, %nonce, "pending login consumed");
    Ok((
        StatusCode::OK,
        Json(TakePendingLoginResponse {
            nonce,
            sender_domain: resolved.sender_domain.clone(),
            link: resolved.url.clone(),
            code: resolved.code.clone(),
            consumed_at: now,
        }),
    )
        .into_response())
}

/// `DELETE /api/v1/login-mailboxes/{account}/pending-logins/{nonce}`: close
/// the login, deleting anything held for it.
#[utoipa::path(
    delete,
    path = "/api/v1/login-mailboxes/{account}/pending-logins/{nonce}",
    params(
        ("account" = String, Path, description = "The registry account name"),
        ("nonce" = String, Path, description = "The pending login's nonce")
    ),
    responses(
        (status = 204, description = "Closed"),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails),
        (status = 410, description = "pending-login-gone", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn close_pending_login(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path((account, nonce)): Path<(String, String)>,
) -> LmResult<StatusCode> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "close",
    )
    .await?;
    configured(&state)?;
    let nonce = parse_nonce(&nonce)?;
    let mut tx = begin(&state, &caller.org_id).await?;
    let outcome = InboundLoginMailboxOwners::close_pending(
        tx.as_mut(),
        &caller.org_id,
        &caller.user_id,
        &account,
        &nonce.to_string(),
    )
    .await?;
    tx.commit().await?;
    let audit = LoginMailboxAudit::new(state.db.clone());
    match outcome {
        ClosePendingOutcome::NoMailbox => Err(LoginMailboxProblem::not_found(&account)),
        ClosePendingOutcome::NotOpen(row) => {
            let details = LoginMailboxAuditDetails {
                nonce: Some(nonce.to_string()),
                ..audit_details(&row)
            };
            audit.record(&caller.tenant, "close", "gone", &details).await;
            Err(LoginMailboxProblem::gone())
        }
        ClosePendingOutcome::Closed(row) => {
            let details = LoginMailboxAuditDetails {
                nonce: Some(nonce.to_string()),
                ..audit_details(&row)
            };
            audit.record(&caller.tenant, "close", "ok", &details).await;
            tracing::info!(mailbox_id = %row.mailbox_id, %nonce, "pending login closed");
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

/// `since` of the arrivals route.
#[derive(Debug, serde::Deserialize)]
pub struct ArrivalsQuery {
    /// RFC 3339; default: 24 hours ago (the record's retention).
    since: Option<String>,
}

/// `GET /api/v1/login-mailboxes/{account}/arrivals?since=<RFC 3339>`: the
/// mailbox's arrival record since a time — metadata only (time, sender
/// domain, whether it authenticated, the dispatch outcome;
/// `specs/Email-Login-Link-Forwarding.md` § 5, "Arrival record"). The Tier-2
/// gate's probes read it.
#[utoipa::path(
    get,
    path = "/api/v1/login-mailboxes/{account}/arrivals",
    params(
        ("account" = String, Path, description = "The registry account name"),
        ("since" = Option<String>, Query, description = "RFC 3339; default 24 hours ago")
    ),
    responses(
        (status = 200, description = "The arrivals, oldest first (metadata only)", body = [LoginMailboxArrival]),
        (status = 400, description = "invalid-request (since is not RFC 3339)", body = ProblemDetails),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn list_login_mailbox_arrivals(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path(account): Path<String>,
    axum::extract::Query(query): axum::extract::Query<ArrivalsQuery>,
) -> LmResult<Json<Vec<LoginMailboxArrival>>> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "arrivals",
    )
    .await?;
    configured(&state)?;
    let now = Utc::now();
    let since =
        match query.since.as_deref() {
            None => now - Duration::hours(24),
            Some(raw) => DateTime::parse_from_rfc3339(raw)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|_| {
                    LoginMailboxProblem::new(
                        StatusCode::BAD_REQUEST,
                        problem::INVALID_REQUEST,
                        "since must be an RFC 3339 time",
                    )
                })?,
        };
    InboundLoginMailboxStore::new(state.db.pool())
        .prune_arrivals(now.timestamp_millis())
        .await?;
    let mut tx = begin(&state, &caller.org_id).await?;
    let row =
        InboundLoginMailboxOwners::get(tx.as_mut(), &caller.org_id, &caller.user_id, &account)
            .await?
            .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    let rows =
        InboundLoginMailboxOwners::arrivals(tx.as_mut(), &row.mailbox_id, since.timestamp_millis())
            .await?;
    tx.commit().await?;
    Ok(Json(
        rows.into_iter()
            .map(|arrival| LoginMailboxArrival {
                arrived_at: from_millis(arrival.arrived_at),
                sender_domain: arrival.sender_domain,
                authenticated: arrival.authenticated,
                outcome: arrival.outcome,
            })
            .collect(),
    ))
}

/// The clock skew an activation's times may have against this server.
const ACTIVATION_CLOCK_SKEW_SECS: i64 = 60;

/// Refuse a verification record that does not show every gate part passed
/// (`400 verification-incomplete`); the sender domains it covers.
fn checked_record(
    settings: &InboundEmailSettings,
    template: &AddressTemplate,
    record: &ActivateLoginMailboxRequest,
    now: DateTime<Utc>,
) -> LmResult<Vec<String>> {
    let incomplete = |why: &str| {
        LoginMailboxProblem::new(
            StatusCode::BAD_REQUEST,
            problem::VERIFICATION_INCOMPLETE,
            format!("the verification record is incomplete: {why}"),
        )
    };
    // `verify` (§ 6) runs parts (b) and (c) after the operator confirmed
    // the expected rule; it has no read-back, but the same probes.
    if !matches!(record.mode.as_str(), "agent-interactive" | "verify") {
        return Err(incomplete("mode must be agent-interactive or verify"));
    }
    if !record.operator_confirmed {
        return Err(incomplete("the operator did not confirm the rule"));
    }
    if record.positive_probe.outcome != "passed" {
        return Err(incomplete("the positive delivery probe did not pass"));
    }
    if record.negative_probe.outcome != "passed" {
        return Err(incomplete("the negative delivery probe did not pass"));
    }
    if record.rule_digest.len() != 64 || !record.rule_digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(incomplete("ruleDigest must be a SHA-256 in hex"));
    }
    let negative = &record.negative_probe;
    let skew = Duration::seconds(ACTIVATION_CLOCK_SKEW_SECS);
    if negative.sent_at > negative.confirmed_at
        || negative.confirmed_at > negative.window_ended_at
        || negative.window_ended_at > now + skew
        || record.positive_probe.opened_at > record.positive_probe.completed_at
    {
        return Err(incomplete("the probe times are out of order"));
    }
    if record.sender_profiles.is_empty() {
        return Err(incomplete("no sender profile"));
    }
    let mut domains = Vec::new();
    for name in &record.sender_profiles {
        let profile = settings
            .login_sender_profiles
            .get(name)
            .filter(|p| !is_forwarding_confirmation_profile(&p.name))
            .ok_or_else(|| incomplete("a sender profile is not a login sender profile"))?;
        domains.extend(profile.sender_domains.iter().cloned());
    }
    if let Some(domain) = &record.confirmation_sender_domain {
        let domain = validate_custom_confirmation_domain(
            domain,
            &settings.login_sender_profiles,
            Some(template.domain()),
        )
        .map_err(|error| {
            LoginMailboxProblem::new(
                StatusCode::BAD_REQUEST,
                problem::CONFIRMATION_DOMAIN_REFUSED,
                error.to_string(),
            )
        })?;
        domains.push(domain);
    }
    Ok(domains)
}

/// `POST /api/v1/login-mailboxes/{account}/activate`: move a Tier-2 mailbox
/// from `pending-verification` to `active` with the gate's verification
/// record (`specs/Email-Login-Link-Forwarding.md` § 5, "Activation"). The
/// server checks the record against what it saw itself: the probe it saw
/// taken (by nonce), and no arrival from a sender outside the record's
/// profiles and confirmation domain since the check mail was sent. Audited
/// as `activate`.
#[utoipa::path(
    post,
    path = "/api/v1/login-mailboxes/{account}/activate",
    params(("account" = String, Path, description = "The registry account name")),
    request_body = ActivateLoginMailboxRequest,
    responses(
        (status = 200, description = "Activated", body = LoginMailboxView),
        (status = 400, description = "verification-incomplete, confirmation-domain-refused or invalid-request", body = ProblemDetails),
        (status = 404, description = "No such mailbox of the caller", body = ProblemDetails),
        (status = 409, description = "login-mailbox-active or verification-failed", body = ProblemDetails)
    ),
    tag = "login-mailboxes"
)]
pub async fn activate_login_mailbox(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    recording: Option<Extension<RecordingUploadAuthorization>>,
    State(state): State<AppState>,
    Path(account): Path<String>,
    body: Bytes,
) -> LmResult<Json<LoginMailboxView>> {
    let caller = authorize(
        &state,
        &team_ctx,
        &principal,
        NonUserCredentials { sdk, recording },
        "activate",
    )
    .await?;
    let (settings, template) = configured(&state)?;
    let record: ActivateLoginMailboxRequest = parse_body(&body)?;
    let now = Utc::now();
    let expected = checked_record(settings, template, &record, now)?;
    let audit = LoginMailboxAudit::new(state.db.clone());

    let mut tx = begin(&state, &caller.org_id).await?;
    // Write first: the checks below read before the activation writes
    // (`InboundLoginMailboxOwners::take_writer`).
    InboundLoginMailboxOwners::take_writer(tx.as_mut()).await?;
    let row =
        InboundLoginMailboxOwners::get(tx.as_mut(), &caller.org_id, &caller.user_id, &account)
            .await?
            .ok_or_else(|| LoginMailboxProblem::not_found(&account))?;
    let refuse = |code: &'static str, status: StatusCode, detail: String| {
        LoginMailboxProblem::new(status, code, detail)
    };
    if row.channel_state != CHANNEL_STATE_PENDING_VERIFICATION {
        tx.rollback().await?;
        audit
            .record(
                &caller.tenant,
                "activate",
                "already-active",
                &audit_details(&row),
            )
            .await;
        return Err(refuse(
            problem::ALREADY_ACTIVE,
            StatusCode::CONFLICT,
            format!("the login mailbox of account {account} is not pending verification"),
        ));
    }
    let probe_nonce = record.positive_probe.nonce.to_string();
    if row.probe_taken_nonce.as_deref() != Some(probe_nonce.as_str()) {
        tx.rollback().await?;
        audit
            .record(
                &caller.tenant,
                "activate",
                "probe-not-seen",
                &audit_details(&row),
            )
            .await;
        return Err(refuse(
            problem::VERIFICATION_FAILED,
            StatusCode::CONFLICT,
            "this server saw no delivery probe with that nonce taken".to_string(),
        ));
    }
    let arrivals = InboundLoginMailboxOwners::arrivals(
        tx.as_mut(),
        &row.mailbox_id,
        record.negative_probe.sent_at.timestamp_millis(),
    )
    .await?;
    if let Some(foreign) = arrivals
        .iter()
        .find(|a| !expected.contains(&a.sender_domain.to_ascii_lowercase()))
    {
        let detail = format!(
            "mail from {} reached the login mailbox after the check mail was sent: the \
             forwarding is not sender-scoped",
            foreign.sender_domain
        );
        tx.rollback().await?;
        audit
            .record(
                &caller.tenant,
                "activate",
                "foreign-arrival",
                &audit_details(&row),
            )
            .await;
        return Err(refuse(
            problem::VERIFICATION_FAILED,
            StatusCode::CONFLICT,
            detail,
        ));
    }
    let stored = serde_json::to_string(&record).map_err(|_| {
        LoginMailboxProblem::unavailable("the verification record could not be stored")
    })?;
    let Some(activated) = InboundLoginMailboxOwners::activate(
        tx.as_mut(),
        &caller.org_id,
        &caller.user_id,
        &account,
        &stored,
        now.timestamp_millis(),
    )
    .await?
    else {
        tx.rollback().await?;
        return Err(refuse(
            problem::ALREADY_ACTIVE,
            StatusCode::CONFLICT,
            format!("the login mailbox of account {account} is not pending verification"),
        ));
    };
    let view = view(tx.as_mut(), activated.clone(), now).await?;
    tx.commit().await?;
    tracing::info!(mailbox_id = %activated.mailbox_id, "login mailbox activated");
    audit
        .record(
            &caller.tenant,
            "activate",
            "ok",
            &LoginMailboxAuditDetails {
                channel_state: Some(CHANNEL_STATE_ACTIVE.to_string()),
                ..audit_details(&activated)
            },
        )
        .await;
    Ok(Json(view))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn default_slug_follows_the_account_name() {
        let template = AddressTemplate::for_mail_domain("mail.example.test").expect("template");
        assert_eq!(
            address_slug(&template, "Claude_Work", None)
                .expect("slug")
                .map(|s| s.as_str().to_string()),
            Some("claude-work".to_string())
        );
        assert_eq!(
            address_slug(&template, "x", Some("custom"))
                .expect("slug")
                .map(|s| s.as_str().to_string()),
            Some("custom".to_string())
        );
        let slugless =
            AddressTemplate::parse_template("{purpose}@ah.example.test").expect("template");
        assert!(address_slug(&slugless, "acct", Some("ignored")).expect("slug").is_none());
        assert_eq!(
            address_slug(&template, "x", Some("Bad Slug")).expect_err("invalid").code,
            problem::INVALID_SLUG
        );
        let long = "a".repeat(60);
        let slug = address_slug(&template, "x", Some(&long)).expect("slug charset is fine");
        assert_eq!(
            mint_address(&template, &Uuid::nil().to_string(), slug)
                .expect_err("too long")
                .code,
            problem::SLUG_TOO_LONG
        );
    }
}
