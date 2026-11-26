// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server enforces a session's consent against a Manager caller (FM23;
//! `specs/Manager-Agent.md` FM-AREQ8, operator decision 2026-11-26, relayed by
//! fm-mgr: B38 and the server-side consent rule).
//!
//! The Manager session's credential is an owner JWT, so the ordinary routes
//! accept it. On its own that would let a Manager answer a session that never
//! consented to being answered: the consent boundary
//! (`ah_manager_agent::decision::ConsentBoundary`) is otherwise enforced only
//! on the Manager's side. So the token the server mints for a Manager session
//! ([`mint_manager_jwt`]) carries a claim naming that session
//! ([`crate::auth::MANAGER_SESSION_CLAIM`]), set only by the server and signed
//! with the deployment's key. The tenant middleware validates the token and
//! exposes the claim as [`ManagerCaller`]; every route that acts on a session
//! calls [`enforce_manager_consent`], which, for a Manager caller only,
//!
//! 1. resolves the claimed session as a Manager session
//!    ([`crate::data_auth::manager_session`]: its execution contract's caller
//!    kind is `manager`) of the caller's own tenant, and refuses `403` when it
//!    is not (a worker, a missing session, another tenant's Manager);
//! 2. finds the target session in the caller's tenant (`404` otherwise, as
//!    the routes already answer);
//! 3. requires the target's stored `manager` block to consent to the kind of
//!    act ([`ActKind`]), `403` naming consent otherwise.
//!
//! A token without the claim is the installer's own and is unchanged. The
//! token is owner-wide in its tenant until scoped JWTs land
//! (`issues/2026-11-26-scoped-jwts-an-optional-scope-claim-enforced-deny-by-default.org`).

use ah_manager_agent::decision::{ConsentBoundary, consent_boundary_from_categories};
use ah_rest_api_contract::ManagerRequest;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};

use crate::auth::{Claims, KeyBoundClaims};
use crate::config::ServerConfig;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_local_db::TenantContext;

/// The Manager session the request's validated JWT names
/// ([`crate::auth::MANAGER_SESSION_CLAIM`]), or `None` for every other caller.
/// Inserted into the request's extensions by the tenant middleware, from a
/// token that validated; never from the request's body, headers or labels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManagerCaller(pub Option<String>);

/// The kind of act a caller does to a session; the shared vocabulary of every
/// route the Manager's consent guards (the `inbox answer` and `approve`
/// routes of FM23 step 3 name theirs here too).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActKind {
    /// Typing into the session: `POST /sessions/{id}/prompt` and
    /// `POST /sessions/{id}/input`, including a bare "continue". The
    /// framework's `allow_continue`, but granted only to a session that
    /// consented to something: a session with no auto-answer block gets no
    /// Manager act at all.
    Prompt,
    /// Answering a question the session is held on, `questions`
    /// (`allow_answer_blocking`).
    AnswerQuestion,
    /// Deciding a permission gate, `permissions` (`allow_answer_permission`).
    DecidePermission,
}

impl ActKind {
    fn describe(self) -> &'static str {
        match self {
            ActKind::Prompt => "prompt it",
            ActKind::AnswerQuestion => "answer its questions",
            ActKind::DecidePermission => "decide its permission requests",
        }
    }

    fn category(self) -> &'static str {
        match self {
            ActKind::Prompt => "any auto-answer category",
            ActKind::AnswerQuestion => "`questions`",
            ActKind::DecidePermission => "`permissions`",
        }
    }
}

/// Whether a session whose stored `manager` block is `block` consents to a
/// Manager doing `act`. The categories compile through the same function the
/// Manager's own decision framework uses
/// ([`consent_boundary_from_categories`]), so the two cannot disagree on what
/// `questions`, `permissions` or `all` cover. A missing block, an empty set
/// and `none` consent to nothing, `continue` included.
pub fn consent_permits(block: Option<&ManagerRequest>, act: ActKind) -> bool {
    let Some(block) = block else {
        return false;
    };
    let categories = block.effective_auto_answer();
    let consented = categories
        .iter()
        .any(|category| *category != ah_domain_types::AutoAnswerCategory::None);
    if !consented {
        return false;
    }
    let boundary: ConsentBoundary = consent_boundary_from_categories(&categories);
    match act {
        ActKind::Prompt => boundary.allow_continue,
        ActKind::AnswerQuestion => boundary.allow_answer_blocking,
        ActKind::DecidePermission => boundary.allow_answer_permission,
    }
}

/// Enforce the consent of `target_session_id` against a Manager caller doing
/// `act` as `tenant`. `Ok` for a caller that is not a Manager (no claim):
/// that is the installer's own act. See the module documentation for the
/// order of the checks.
pub async fn enforce_manager_consent(
    state: &AppState,
    tenant: &TenantContext,
    caller: Option<&ManagerCaller>,
    target_session_id: &str,
    act: ActKind,
) -> ServerResult<()> {
    let Some(claimed) = caller.and_then(|caller| caller.0.as_deref()) else {
        return Ok(());
    };
    let refuse = |why: String| {
        tracing::warn!(
            target: "ah_audit",
            event = "manager_consent_refused",
            manager_session = %claimed,
            target_session = %target_session_id,
            reason = %why,
            "refused a Manager's act"
        );
        Err(ServerError::Forbidden(why))
    };
    let Some(manager) = crate::data_auth::manager_session(state, claimed).await? else {
        return refuse(format!(
            "this credential names session {claimed} as its Manager session, which is not a \
             Manager session of this server; a Manager's act is refused unless its session is \
             known (consent is checked for every Manager caller)"
        ));
    };
    if manager.tenant.org_id() != tenant.org_id() {
        return refuse(format!(
            "this credential's Manager session {claimed} belongs to another organization"
        ));
    }
    let target = state
        .session_store
        .get_session_for_tenant(
            target_session_id,
            tenant.org_id().as_ref(),
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
        .await
        .map_err(|error| {
            ServerError::Internal(format!(
                "read session {target_session_id} for its consent: {error:#}"
            ))
        })?
        .ok_or_else(|| ServerError::SessionNotFound(target_session_id.to_string()))?;
    if consent_permits(target.manager_request.as_ref(), act) {
        return Ok(());
    }
    refuse(format!(
        "session {target_session_id} has not given the Manager its consent to {}: it needs an \
         auto-answer block covering {} (--auto-answer, FM-AREQ8); a session without one takes no \
         Manager act",
        act.describe(),
        act.category(),
    ))
}

/// Mint the owner-scoped Bearer JWT of Manager session `manager_session_id`:
/// `sub` is the installer, the organization is `tenant`, and the claim
/// [`crate::auth::MANAGER_SESSION_CLAIM`] names the Manager session. The
/// server mints it because executors do not hold the signing key. `ttl` is
/// how long it lives. It is as wide as its tenant's owner until scoped JWTs
/// land; the configured sandbox profile (B39) is what keeps other processes
/// from reading it.
pub fn mint_manager_jwt(
    state: &AppState,
    installer_sub: &str,
    tenant: &TenantContext,
    manager_session_id: &str,
    ttl: std::time::Duration,
) -> ServerResult<String> {
    mint_manager_jwt_with(
        &state.config,
        installer_sub,
        tenant,
        manager_session_id,
        ttl,
    )
}

/// [`mint_manager_jwt`] from the configuration alone.
pub fn mint_manager_jwt_with(
    config: &ServerConfig,
    installer_sub: &str,
    tenant: &TenantContext,
    manager_session_id: &str,
    ttl: std::time::Duration,
) -> ServerResult<String> {
    let secret =
        config
            .jwt_secret
            .as_deref()
            .filter(|secret| !secret.is_empty())
            .ok_or_else(|| {
                ServerError::Internal(
                    "no jwt_secret is configured, so no Manager credential can be minted"
                        .to_string(),
                )
            })?;
    let exp = chrono::Utc::now().timestamp().saturating_add(ttl.as_secs() as i64);
    let claims = KeyBoundClaims {
        claims: Claims {
            sub: installer_sub.to_string(),
            exp: usize::try_from(exp).unwrap_or(usize::MAX),
            iss: config.jwt_issuers.as_ref().and_then(|issuers| issuers.first().cloned()),
            aud: config.jwt_audiences.as_ref().and_then(|audiences| audiences.first().cloned()),
            org_id: Some(tenant.org_id().as_ref().to_string()),
            project_id: None,
            roles: vec!["owner".to_string()],
            active_team_id: None,
        },
        api_key_name: None,
        api_key_binding: None,
        manager_session: Some(manager_session_id.to_string()),
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|error| ServerError::Internal(format!("sign the Manager credential: {error}")))
}

/// The route handlers of the routes that act on a session: each is the
/// ordinary handler behind [`enforce_manager_consent`]. They wrap the ordinary
/// handlers instead of changing them, so those keep their signatures for their
/// direct callers; the router mounts these.
pub mod guarded {
    use axum::{
        Extension, Json,
        extract::{Path, State},
        response::Response,
    };
    use serde_json::Value;

    use super::{ActKind, ManagerCaller, enforce_manager_consent};
    use crate::ServerResult;
    use crate::error::ServerError;
    use crate::handlers::{feedback, running_agent, session_question_answer, sessions};
    use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
    use crate::state::AppState;
    use ah_local_db::{FeedbackRequestId, FeedbackRequestStore, TenantContext};
    use ah_rest_api_contract::{
        RespondToFeedbackRequest, RespondToFeedbackResponse, SessionPromptRequest,
    };

    /// `POST /api/v1/sessions/{id}/prompt`: [`ActKind::Prompt`].
    pub async fn prompt_session(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path(session_id): Path<String>,
        Json(payload): Json<SessionPromptRequest>,
    ) -> ServerResult<Response> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::Prompt,
        )
        .await?;
        sessions::prompt_session(
            Extension(tenant_ctx),
            Extension(principal),
            State(state),
            Path(session_id),
            Json(payload),
        )
        .await
    }

    /// `POST /api/v1/sessions/{id}/input`: [`ActKind::Prompt`].
    pub async fn post_input(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path(session_id): Path<String>,
        Json(payload): Json<running_agent::RunningAgentInputRequest>,
    ) -> ServerResult<Json<running_agent::RunningAgentInputResponse>> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::Prompt,
        )
        .await?;
        running_agent::post_input(
            Extension(tenant_ctx),
            Extension(principal),
            State(state),
            Path(session_id),
            Json(payload),
        )
        .await
    }

    /// `POST /api/v1/sessions/{id}/permissions/{req_id}`:
    /// [`ActKind::DecidePermission`].
    pub async fn post_respond_permission(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, req_id)): Path<(String, String)>,
        Json(payload): Json<running_agent::RunningAgentPermissionRequest>,
    ) -> ServerResult<Json<running_agent::RunningAgentPermissionResponse>> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::DecidePermission,
        )
        .await?;
        running_agent::post_respond_permission(
            Extension(tenant_ctx),
            State(state),
            Path((session_id, req_id)),
            Json(payload),
        )
        .await
    }

    /// `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`:
    /// [`ActKind::DecidePermission`] (a sandbox privilege gate is a permission
    /// the session waits on).
    pub async fn resolve_sudo_approval(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, request_id)): Path<(String, u64)>,
        Json(body): Json<ah_rest_api_contract::sudo::ResolveSudoApprovalRequest>,
    ) -> ServerResult<Json<ah_rest_api_contract::sudo::ResolveSudoApprovalResponse>> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::DecidePermission,
        )
        .await?;
        crate::handlers::sudo_approvals::resolve_sudo_approval(
            Extension(tenant_ctx),
            State(state),
            Path((session_id, request_id)),
            Json(body),
        )
        .await
    }

    /// `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision`:
    /// [`ActKind::DecidePermission`] (an egress gate the session waits on).
    pub async fn resolve_domain_approval(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, request_id)): Path<(String, u64)>,
        Json(body): Json<ah_rest_api_contract::domain::ResolveDomainApprovalRequest>,
    ) -> ServerResult<Json<ah_rest_api_contract::domain::ResolveDomainApprovalResponse>> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::DecidePermission,
        )
        .await?;
        crate::handlers::domain_approvals::resolve_domain_approval(
            Extension(tenant_ctx),
            State(state),
            Path((session_id, request_id)),
            Json(body),
        )
        .await
    }

    /// `POST /api/v1/sessions/{id}/feedback/{request}/respond`:
    /// [`ActKind::AnswerQuestion`].
    pub async fn respond_to_session_question(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, request_id)): Path<(String, String)>,
        Json(request): Json<RespondToFeedbackRequest>,
    ) -> ServerResult<Json<Value>> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::AnswerQuestion,
        )
        .await?;
        session_question_answer::respond_to_session_question(
            Extension(tenant_ctx),
            Extension(principal),
            Extension(authenticated),
            State(state),
            Path((session_id, request_id)),
            Json(request),
        )
        .await
    }

    /// `POST /api/v1/tasks/{id}/feedback/{fid}/respond`:
    /// [`ActKind::AnswerQuestion`] on the session the request names; a request
    /// that names none has no session to consent, so a Manager caller is
    /// refused.
    pub async fn respond_to_feedback(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((task_id, feedback_id)): Path<(String, String)>,
        Json(request): Json<RespondToFeedbackRequest>,
    ) -> ServerResult<Json<RespondToFeedbackResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        if caller.is_some_and(|caller| caller.0.is_some()) {
            // Only a request of this task decides; anything else is the
            // handler's own not-found.
            let record = match feedback_id.parse::<i64>() {
                Ok(fid) => FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx)
                    .get(FeedbackRequestId(fid))
                    .await?
                    .filter(|record| record.task_id == task_id),
                Err(_) => None,
            };
            if let Some(record) = record {
                match record.session_id.as_deref() {
                    Some(session_id) => {
                        enforce_manager_consent(
                            &state,
                            &tenant_ctx,
                            caller,
                            session_id,
                            ActKind::AnswerQuestion,
                        )
                        .await?;
                    }
                    None => {
                        return Err(ServerError::Forbidden(
                            "this feedback request names no session, so no session has given \
                             the Manager its consent to answer it (a session without an \
                             auto-answer block takes no Manager act)"
                                .to_string(),
                        ));
                    }
                }
            }
        }
        feedback::respond_to_feedback(
            Extension(tenant_ctx),
            Extension(principal),
            Extension(authenticated),
            State(state),
            Path((task_id, feedback_id)),
            Json(request),
        )
        .await
    }
}
