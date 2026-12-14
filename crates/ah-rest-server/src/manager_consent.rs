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
    /// Answering an async feedback request, one the session sent and keeps
    /// working past rather than one it is held on: `feedback`
    /// (`allow_async_feedback`; `specs/REST-Service/API.md` § A Manager
    /// session's own claim and `specs/Manager-Agent.md` § The evaluation
    /// scheduler, q7, approved 2026-12-10).
    AnswerFeedback,
}

impl ActKind {
    fn describe(self) -> &'static str {
        match self {
            ActKind::Prompt => "prompt it",
            ActKind::AnswerQuestion => "answer its questions",
            ActKind::DecidePermission => "decide its permission requests",
            ActKind::AnswerFeedback => "answer its feedback requests",
        }
    }

    fn category(self) -> &'static str {
        match self {
            ActKind::Prompt => "any auto-answer category",
            ActKind::AnswerQuestion => "`questions`",
            ActKind::DecidePermission => "`permissions`",
            ActKind::AnswerFeedback => "`feedback`",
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
        ActKind::AnswerFeedback => boundary.allow_async_feedback,
    }
}

/// The act a Manager takes on a waiting inbox item of `kind`, whose consent
/// its claim needs (`specs/REST-Service/API.md` § Claim an inbox item, "A
/// Manager session's own claim"): a question is [`ActKind::AnswerQuestion`]
/// and a permission gate [`ActKind::DecidePermission`], told apart as the
/// evaluation scheduler tells them apart
/// ([`crate::evaluation_scheduler::question_gate_of`]: a pending question no
/// question text explains may be a gate). An ended turn is a prompt
/// ([`ActKind::Prompt`]), which the scheduler also lets any consented session
/// take. `None` for the kinds the scheduler never hands a Manager (a login,
/// an approval, a budget, async feedback, a sudo or egress gate, an AREQ, an
/// interactive command, a call's verdict, an unreviewed note): those are a
/// person's to decide, and no consent covers them.
pub fn act_for_item(kind: ah_inbox::InboxItemKind, has_question: bool) -> Option<ActKind> {
    use ah_inbox::InboxItemKind;
    use ah_manager_agent::decision::QuestionGate;
    match kind {
        InboxItemKind::BlockedQuestion | InboxItemKind::PermissionGate => {
            match crate::evaluation_scheduler::question_gate_of(kind, has_question) {
                QuestionGate::Question => Some(ActKind::AnswerQuestion),
                QuestionGate::Permission => Some(ActKind::DecidePermission),
            }
        }
        InboxItemKind::EndedTurn => Some(ActKind::Prompt),
        // An async feedback request is answered under `feedback` (q7).
        InboxItemKind::AsyncFeedback => Some(ActKind::AnswerFeedback),
        InboxItemKind::LoginRequest
        | InboxItemKind::LoginExpired
        | InboxItemKind::ApprovalRequest
        | InboxItemKind::BudgetApprovalRequired
        | InboxItemKind::SecurityApproval
        | InboxItemKind::AreqApproval
        | InboxItemKind::InteractiveCommand
        | InboxItemKind::CallVerdict
        | InboxItemKind::UnreviewedNote => None,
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
    if let Err(why) = verify_manager_session(state, tenant, claimed).await? {
        return refuse(why);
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

/// Enforce the consent a Manager caller needs to answer, or claim, a feedback
/// request of task `task_id` that names no session (an `async_feedback` item
/// `feedback:<requestId>`; q7, approved 2026-12-10, `specs/REST-Service/API.md`
/// § A Manager session's own claim). No session consents for it: the default
/// auto-answer set of the user who created the task does
/// ([`task_creator_allows_feedback`]). The token must still name a Manager
/// session of `tenant`, as for any Manager act ([`enforce_manager_consent`]).
/// `Ok` for a caller that is not a Manager.
pub async fn enforce_default_set_consent(
    state: &AppState,
    tenant: &TenantContext,
    caller: Option<&ManagerCaller>,
    task_id: &str,
) -> ServerResult<()> {
    let Some(claimed) = caller.and_then(|caller| caller.0.as_deref()) else {
        return Ok(());
    };
    let refuse = |why: String| {
        tracing::warn!(
            target: "ah_audit",
            event = "manager_consent_refused",
            manager_session = %claimed,
            target_task = %task_id,
            reason = %why,
            "refused a Manager's act on a request that names no session"
        );
        Err(ServerError::Forbidden(why))
    };
    if let Err(why) = verify_manager_session(state, tenant, claimed).await? {
        return refuse(why);
    }
    if task_creator_allows_feedback(state, tenant, task_id).await? {
        return Ok(());
    }
    refuse(format!(
        "this feedback request of task {task_id} names no session, and the default auto-answer \
         set of the task's creator (manager_default_auto_answer) does not give the Manager its \
         consent: it holds neither {} nor `all`",
        ActKind::AnswerFeedback.category(),
    ))
}

/// Whether `claimed`, the Manager session a validated credential names, is a
/// Manager session of this server (its execution contract's caller kind is
/// `manager`) in `tenant`: `Ok(Err(why))` when it is not, which every Manager
/// act refuses `403`.
async fn verify_manager_session(
    state: &AppState,
    tenant: &TenantContext,
    claimed: &str,
) -> ServerResult<Result<(), String>> {
    let Some(manager) = crate::data_auth::manager_session(state, claimed).await? else {
        return Ok(Err(format!(
            "this credential names session {claimed} as its Manager session, which is not a \
             Manager session of this server; a Manager's act is refused unless its session is \
             known (consent is checked for every Manager caller)"
        )));
    };
    if manager.tenant.org_id() != tenant.org_id() {
        return Ok(Err(format!(
            "this credential's Manager session {claimed} belongs to another organization"
        )));
    }
    Ok(Ok(()))
}

/// The session a feedback request a Manager creates is raised as: `None` for
/// a caller that is not a Manager; for a Manager, its own session, the one
/// its credential names (`specs/Manager-Agent.md` § A sub-agent's question,
/// FM-AREQ55: a reframed question is the Manager's own wait, and the answer
/// to a request is routed to its session), once
///
/// 1. the credential names a Manager session of the tenant (`403`), and
/// 2. a `sessionId` the request carries is that session (`403`).
///
/// Nothing else is checked here: a `reframes` the request carries is checked
/// as it is for every caller (`crate::handlers::feedback::create_task_feedback`).
pub(crate) async fn manager_feedback_session(
    state: &AppState,
    tenant: &TenantContext,
    caller: Option<&ManagerCaller>,
    task_id: &str,
    request: &ah_rest_api_contract::CreateFeedbackRequest,
) -> ServerResult<Option<String>> {
    let Some(claimed) = caller.and_then(|caller| caller.0.as_deref()) else {
        return Ok(None);
    };
    let why = match verify_manager_session(state, tenant, claimed).await? {
        Err(why) => why,
        Ok(()) => match request.session_id.as_deref().filter(|sent| *sent != claimed) {
            None => return Ok(Some(claimed.to_string())),
            Some(sent) => format!(
                "a Manager's feedback request is its own wait: it is raised as Manager session \
                 {claimed}, never as session {sent}, so its answer reaches no other session"
            ),
        },
    };
    tracing::warn!(
        target: "ah_audit",
        event = "manager_feedback_refused",
        manager_session = %claimed,
        task = %task_id,
        reason = %why,
        "refused a Manager's feedback request"
    );
    Err(ServerError::Forbidden(why))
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
    let exp = chrono::Utc::now()
        .timestamp()
        .saturating_add(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX));
    mint_manager_jwt_until(config, installer_sub, tenant, manager_session_id, exp)
}

/// [`mint_manager_jwt_with`] expiring at `expires_at` (Unix seconds): the
/// end of its lifetime (FM23 step 5, Q4: a placed session's hard deadline; a
/// local launch's session capability token lifetime from the launch).
pub fn mint_manager_jwt_until(
    config: &ServerConfig,
    installer_sub: &str,
    tenant: &TenantContext,
    manager_session_id: &str,
    expires_at: i64,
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
    let claims = KeyBoundClaims {
        claims: Claims {
            sub: installer_sub.to_string(),
            exp: usize::try_from(expires_at).unwrap_or(0),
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

/// The environment variable that carries a Manager session's Bearer JWT; the
/// ordinary CLI reads it as its credential.
pub const MANAGER_JWT_ENV: &str = "AH_JWT";

/// The environment variable that names the server a Manager session's CLI
/// talks to: the server's origin, to which the CLI appends `/api/v1/...`.
pub const API_BASE_URL_ENV: &str = "AH_API_BASE_URL";

/// The subject of a single-user server's owner, used as the Manager's `sub`
/// when the server has no user to name (single-user deployments identify no
/// one but the owner).
pub const LOCAL_OWNER_SUBJECT: &str = "owner";

/// What the server needs to give a Manager session the credentials of the
/// ordinary CLI (FM23 step 2, B38): the signing configuration, the server's
/// URL as a local session reaches it, and how long a credential minted for a
/// local launch lives. The executor holds this, not `jwt_secret`: the minting
/// is the server's, behind [`Self::environment`], which hands the executor
/// the two variables and nothing else.
#[derive(Clone)]
pub struct ManagerCredentials {
    config: std::sync::Arc<ServerConfig>,
    api_base_url: Option<String>,
    lifetime: std::time::Duration,
}

impl std::fmt::Debug for ManagerCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagerCredentials")
            .field("api_base_url", &self.api_base_url)
            .field("lifetime", &self.lifetime)
            .finish_non_exhaustive()
    }
}

impl ManagerCredentials {
    /// Credentials minted from `config` (a clone: the Manager slots it holds
    /// are shared handles, so the installers recorded later are seen), each
    /// living `lifetime` from the launch that mints it. The URL is the one a
    /// session on this host reaches the server by
    /// ([`crate::sdk_auth::sdk_base_url_for_config`]: `AH_SERVER_PORT`, else
    /// the configured bind port), without its `/api/v1`; a server bound to an
    /// ephemeral port has none, and then a Manager session gets no
    /// credential ([`Self::with_api_base_url`] names one).
    pub fn new(config: &ServerConfig, lifetime: std::time::Duration) -> Self {
        let api_base_url = crate::sdk_auth::sdk_base_url_for_config(config)
            .map(|url| url.trim_end_matches("/api/v1").to_string());
        Self {
            config: std::sync::Arc::new(config.clone()),
            api_base_url,
            lifetime,
        }
    }

    /// [`Self::new`] living as long as the session capability tokens `issuer`
    /// mints (30 days by default), so a local Manager session's credential and
    /// its `AH_SESSION_TOKEN` end together. FM23 step 5, Q4 (approved
    /// 2026-11-29 by operator, relayed by fm-mgr): a session the server's own
    /// executor launches has no placement deadline and nothing ends it at the
    /// maximum session lifetime, so its credential keeps the session token's
    /// lifetime; only a placed session's credential expires at its placement
    /// deadline ([`crate::hosted_placement`]). Every launch, a relaunch
    /// included, mints a fresh one.
    pub fn for_session_tokens(
        config: &ServerConfig,
        issuer: &crate::sdk_auth::SdkTokenIssuer,
    ) -> Self {
        Self::new(config, issuer.session_capability_ttl())
    }

    /// Name the URL a Manager session reaches this server by.
    pub fn with_api_base_url(mut self, url: impl Into<String>) -> Self {
        self.api_base_url = Some(url.into().trim_end_matches('/').to_string());
        self
    }

    /// The environment of Manager session `session_id` of `tenant`:
    /// [`MANAGER_JWT_ENV`] (a fresh credential naming the session, its `sub`
    /// the installer, living this credential's lifetime from now) and
    /// [`API_BASE_URL_ENV`]. `db` is the server's database, where the
    /// session's installer is stored. `Err` is the reason there is none (no
    /// URL a session can reach, no signing key, no installer): the launch then
    /// goes without, because a credential that cannot be used is never
    /// minted.
    pub async fn environment(
        &self,
        db: &ah_local_db::Database,
        session_id: &str,
        tenant: &str,
        principal: Option<&str>,
    ) -> Result<Vec<(String, String)>, String> {
        let Some(url) = self.api_base_url.as_deref() else {
            return Err(
                "this server knows no URL its sessions reach it by (it is bound to an \
                 ephemeral port and AH_SERVER_PORT is unset)"
                    .to_string(),
            );
        };
        let expires_at = chrono::Utc::now()
            .timestamp()
            .saturating_add(i64::try_from(self.lifetime.as_secs()).unwrap_or(i64::MAX));
        manager_session_environment(
            &self.config,
            db,
            url,
            expires_at,
            session_id,
            tenant,
            principal,
        )
        .await
    }
}

/// The Manager's installer for Manager session `session_id` of `tenant` on
/// the server configured by `config`, whose database is `db`: the user the
/// launch was admitted for, else the installer stored with the session's
/// durable record (`manager_session_installers`, FM23 step 5, Q3: the source
/// of truth after a restart), else the owner recorded in memory when the
/// tenant first talked to its Manager (written back to the session's record
/// then, so a restart keeps it), else, on a single-user server, its owner. A
/// multi-tenant server with none has no one to name, and mints nothing. Only
/// an owner is ever recorded as an installer ([`ManagerTenantSlots`] records
/// owners only), so the durable record never names a member.
///
/// [`ManagerTenantSlots`]: crate::manager_fresh_spawn::ManagerTenantSlots
async fn manager_installer(
    config: &ServerConfig,
    db: &ah_local_db::Database,
    tenant: &str,
    session_id: &str,
    principal: Option<&str>,
) -> Option<String> {
    if let Some(principal) = principal.filter(|user| !user.trim().is_empty()) {
        return Some(principal.to_string());
    }
    let stored = ah_local_db::ManagerSessionInstallers::for_database(db);
    match stored.installer_of(tenant, session_id).await {
        Ok(Some(installer)) => return Some(installer),
        Ok(None) => {}
        Err(error) => tracing::warn!(
            session_id,
            tenant,
            %error,
            "could not read the Manager session's stored installer; using the one in memory"
        ),
    }
    if let Some(installer) = config.manager_tenants.installer_of(tenant) {
        if let Err(error) = stored.record(tenant, session_id, &installer).await {
            tracing::warn!(
                session_id,
                tenant,
                %error,
                "could not store the Manager session's installer; a restart will not know it"
            );
        }
        return Some(installer);
    }
    (config.deployment_mode != crate::config::DeploymentMode::MultiTenant)
        .then(|| LOCAL_OWNER_SUBJECT.to_string())
}

/// Store the installer of each Manager session of `session_ids` (just
/// launched for `tenant`) with its durable record (FM23 step 5, Q3, approved
/// 2026-11-29 by operator, relayed by fm-mgr): the owner the conversation
/// routes recorded in memory, so a restarted server still knows whom the
/// session's credential names. Nothing when the tenant has none (a member's
/// talk records nothing; a single-user server's owner needs no record). A
/// failure is logged, not fatal: the in-memory record still serves this
/// process.
pub(crate) async fn record_manager_session_installers(
    state: &AppState,
    tenant: &TenantContext,
    session_ids: &[String],
) {
    let org_id = tenant.org_id().as_ref();
    let Some(installer) = state.config.manager_tenants.installer_of(org_id) else {
        return;
    };
    let stored = ah_local_db::ManagerSessionInstallers::for_database(state.db.as_ref());
    for session_id in session_ids {
        if let Err(error) = stored.record(org_id, session_id, &installer).await {
            tracing::warn!(
                session_id = %session_id,
                org_id,
                %error,
                "could not store the Manager session's installer; a restart will not know it"
            );
        }
    }
}

/// The environment of Manager session `session_id` of `tenant`, whose
/// launch was admitted for `principal`, on the server configured by
/// `config` with the database `db`: [`MANAGER_JWT_ENV`] (a credential minted
/// now, expiring at `expires_at`, Unix seconds, the end of the session's
/// lifetime; naming the session, its `sub` the installer,
/// [`manager_installer`]) and [`API_BASE_URL_ENV`] (`api_base_url`, the
/// origin the session reaches this server by, without `/api/v1`). Both a
/// local launch ([`ManagerCredentials::environment`]) and the dispatch or
/// resume of a session placed on a remote executor
/// ([`crate::hosted_placement`]) build it here. `Err` is the reason there is
/// none (no signing key, no installer, an invalid tenant, a lifetime that
/// has ended).
pub(crate) async fn manager_session_environment(
    config: &ServerConfig,
    db: &ah_local_db::Database,
    api_base_url: &str,
    expires_at: i64,
    session_id: &str,
    tenant: &str,
    principal: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    if expires_at <= chrono::Utc::now().timestamp() {
        return Err(format!(
            "the lifetime of session {session_id} ended at {expires_at} (Unix seconds)"
        ));
    }
    let installer = manager_installer(config, db, tenant, session_id, principal)
        .await
        .ok_or_else(|| format!("organization {tenant} has no recorded installer to act as"))?;
    let tenant_context = TenantContext::new(
        ah_local_db::TenantId::new(tenant)
            .map_err(|error| format!("organization {tenant} is not valid: {error}"))?,
    );
    let token = mint_manager_jwt_until(config, &installer, &tenant_context, session_id, expires_at)
        .map_err(|error| error.to_string())?;
    Ok(vec![
        (MANAGER_JWT_ENV.to_string(), token),
        (
            API_BASE_URL_ENV.to_string(),
            api_base_url.trim_end_matches('/').to_string(),
        ),
    ])
}

/// The refusal a token that carries the Manager claim gets on the real-hosted
/// platform router.
pub const MANAGER_TOKEN_PLATFORM_REFUSAL: &str = "a Manager token may not call the platform routes";

/// Middleware of the real-hosted platform router (`cell.router`, merged into
/// the app outside the tenant middleware, so [`MANAGER_TOKEN_ALLOWLIST`] never
/// sees it): a request authenticated by a Bearer that validates and carries
/// the Manager claim is refused `403`. Without this the Manager's token would
/// fail there only by accident, because it lacks the `email` and `iat` the
/// platform's own claims need; this makes the refusal explicit and independent
/// of what those claims require.
pub async fn refuse_manager_token_on_platform_router(
    axum::extract::State(auth_config): axum::extract::State<crate::auth::AuthConfig>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let authorization = request
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if auth_config.manager_session_claim(authorization).is_some() {
        return ServerError::Forbidden(MANAGER_TOKEN_PLATFORM_REFUSAL.to_string()).into_response();
    }
    next.run(request).await
}

/// The refusal a Manager token gets on a route outside
/// [`MANAGER_TOKEN_ALLOWLIST`].
pub const MANAGER_TOKEN_REFUSAL: &str = "a Manager token may not call this route";

/// One route a Manager token may call: `method` (HEAD follows GET), `pattern`
/// relative to `/api/v1` (`:name` matches one non-empty segment, a final
/// `*name` the rest of the path; see `pattern_matches`), and why.
#[derive(Clone, Copy, Debug)]
pub struct ManagerAllowed {
    pub method: &'static str,
    pub pattern: &'static str,
    pub why: &'static str,
}

const fn allow(method: &'static str, pattern: &'static str, why: &'static str) -> ManagerAllowed {
    ManagerAllowed {
        method,
        pattern,
        why,
    }
}

/// What a token that carries the Manager claim may call; every other route
/// answers `403` ([`MANAGER_TOKEN_REFUSAL`]). FM23 step 1b: B38 is "A now, C
/// later", and this is the interim, Manager-only application of C (a scoped
/// token, deny by default), keyed on the signed claim. It was proposed by the
/// driver and told to fm-mgr; the operator has not approved this list. The
/// general scoped JWT is
/// `issues/2026-11-26-scoped-jwts-an-optional-scope-claim-enforced-deny-by-default.org`.
///
/// The rules the entries follow:
///
/// - Reads are `GET` (and `HEAD`) of what `ah session list`, `ah agent status`,
///   `ah task list`, `ah inbox` and the Manager's own conversations read. Nothing
///   that returns a secret or a credential is here (credentials, vault, LLM
///   proxy tokens, enrollment and bootstrap tokens, snapshot-intent tokens,
///   recording upload auth, webhook secrets), and nothing that returns a
///   session's content beyond its status and event stream (files, diffs, logs,
///   LLM traffic, recording, conversation export, shares).
/// - Server-sent event streams that only read (`/events`, `/inbox/events`)
///   are allowed. The `/terminal` and `/pty` WebSockets are `GET` upgrades that
///   type into a session, so they are NOT here.
/// - Creation is what the ordinary CLI does: `POST /tasks` and `POST /sessions`.
///   Stopping, pausing, deleting, branching and the rest of the session
///   controls are not here.
/// - The act routes are the nine guarded ones of step 1 (the seven session acts
///   and the two lists the Manager reads to find a pending sudo or domain
///   decision); the handler then enforces the target's consent
///   ([`enforce_manager_consent`]).
///
/// - `POST /sessions/:id/messages` (`ah agent command message`) is allowed to
///   any session of the tenant with NO consent check (approved 2026-11-28 by
///   operator, relayed by fm-mgr): a briefing is a message the receiving
///   session may ignore (B33), unlike a prompt, which it acts on. The handler's
///   own tenant check still answers 404 for another tenant's session.
///
/// - Every feedback route, `/tasks/:id/feedback…` (create, list, read,
///   withdraw, the exploration record, and the content routes: list, serve,
///   upload, delete), as any session token has them (FM-AREQ55; approved
///   2026-11-27 by ZK (ah-manager-questions q2), the full routes approved
///   2026-12-02 by ZK (FM-AREQ55 simplified)). A request a Manager creates is
///   raised as its own session ([`manager_feedback_session`]); answering one
///   stays the consent-guarded `respond` below.
///
/// - `POST` and `DELETE /inbox/items/:item_id/claim` are the Manager session's
///   own claim (approved 2026-12-06 by operator, relayed by fm-mgr): under its
///   session id only, and a claim only on an item whose session consented to
///   the item's act. `POST /sessions/:id/manager-decision` stays off the list:
///   a Manager session answers through the guarded routes above.
///
/// FM23 step 3a's `ah inbox answer` and `ah inbox approve` (B32) add no entry:
/// they post to `/sessions/:id/feedback/:request/respond` and
/// `/sessions/:id/permissions/:req_id` below, which are guarded. The routes that
/// decide an approval request (`/approval-requests/:id/decision`,
/// `/areqs/:key/approve|reject`, `/proposals/:id/approve`,
/// `/conversation-dispatches/:id/approve|reject`) are NOT here: the operator
/// decides them.
pub const MANAGER_TOKEN_ALLOWLIST: &[ManagerAllowed] = &[
    // Reads for `ah session list` and `ah agent status`.
    allow("GET", "/sessions", "ah session list"),
    allow(
        "GET",
        "/sessions/resolve",
        "a handle or id prefix to a session (ah session ...)",
    ),
    allow("GET", "/sessions/:id", "one session's record and liveness"),
    allow(
        "GET",
        "/sessions/:id/info",
        "ah agent status: the session's status and fleet",
    ),
    allow(
        "GET",
        "/sessions/:id/events",
        "ah agent status --follow: the session's event stream (SSE, read only)",
    ),
    allow(
        "GET",
        "/sessions/:id/events/history",
        "the session's events from a cursor",
    ),
    allow(
        "GET",
        "/sessions/:id/sudo-approvals",
        "the pending sudo decisions the Manager may decide within consent",
    ),
    allow(
        "GET",
        "/sessions/:id/domain-approvals",
        "the pending domain decisions the Manager may decide within consent",
    ),
    // Tasks, the inbox, the fleet.
    allow("GET", "/tasks", "ah task list"),
    allow("GET", "/tasks/:id", "one task"),
    allow("GET", "/tasks/:id/sessions", "a task's sessions"),
    allow(
        "GET",
        "/tasks/:id/events",
        "a task's event stream (SSE, read only)",
    ),
    allow(
        "GET",
        "/tasks/:id/feedback",
        "the feedback requests a task raised",
    ),
    allow("GET", "/tasks/:id/feedback/:fid", "one feedback request"),
    allow("GET", "/inbox", "ah inbox: the items waiting"),
    allow(
        "GET",
        "/inbox/events",
        "the inbox's change stream (SSE, read only)",
    ),
    allow("GET", "/executors", "where a worker can be placed"),
    allow("GET", "/executors/summary", "the fleet's executor summary"),
    allow(
        "GET",
        "/executors/fleet-availability",
        "which executors are available",
    ),
    allow("GET", "/agents", "the agents a worker can run"),
    // Creation the ordinary CLI uses.
    allow(
        "POST",
        "/tasks",
        "ah task create, ah session new, ah <agent> over AH_API_BASE_URL",
    ),
    allow("POST", "/sessions", "ah session new: a session on a task"),
    // The Manager's own conversation routes (`data_auth::is_session_manager_route`).
    allow(
        "GET",
        "/manager/conversations",
        "the Manager's conversations",
    ),
    allow("POST", "/manager/conversations", "start a conversation"),
    allow("GET", "/manager/conversations/:id", "one conversation"),
    allow(
        "GET",
        "/manager/conversations/:id/turns",
        "a conversation's turns",
    ),
    allow("POST", "/manager/conversations/:id/turns", "post a turn"),
    allow(
        "POST",
        "/manager/conversations/:id/settle",
        "settle a conversation",
    ),
    allow(
        "POST",
        "/manager/conversations/:id/reopen",
        "reopen a conversation",
    ),
    allow(
        "GET",
        "/areqs",
        "the AREQ ledger (refused on a multi-tenant hub: FM25)",
    ),
    allow(
        "GET",
        "/areqs/:key",
        "one AREQ (refused on a multi-tenant hub: FM25)",
    ),
    allow(
        "GET",
        "/active-branches",
        "the active branches (refused on a multi-tenant hub: FM25)",
    ),
    allow(
        "GET",
        "/initiatives",
        "the initiatives (refused on a multi-tenant hub: FM25)",
    ),
    // The consent-guarded acts (each handler calls `enforce_manager_consent`).
    allow("POST", "/sessions/:id/prompt", "guarded: ActKind::Prompt"),
    allow("POST", "/sessions/:id/input", "guarded: ActKind::Prompt"),
    allow(
        "POST",
        "/sessions/:id/feedback/:request/respond",
        "guarded: ActKind::AnswerQuestion (DecidePermission for a held permission gate)",
    ),
    allow(
        "POST",
        "/tasks/:id/feedback/:fid/respond",
        "guarded: ActKind::AnswerQuestion",
    ),
    allow(
        "POST",
        "/sessions/:id/permissions/:req_id",
        "guarded: ActKind::DecidePermission",
    ),
    allow(
        "POST",
        "/sessions/:id/sudo-approvals/:rid/decision",
        "guarded: ActKind::DecidePermission",
    ),
    allow(
        "POST",
        "/sessions/:id/domain-approvals/:rid/decision",
        "guarded: ActKind::DecidePermission",
    ),
    // The Manager session's own claim (approved 2026-12-06 by operator, relayed
    // by fm-mgr; `specs/REST-Service/API.md` § Claim an inbox item, "A Manager
    // session's own claim"): the handler records it under the token's Manager
    // session id, refuses any other claimant, and a claim needs the item
    // session's consent to the item's act ([`act_for_item`]); a release needs
    // none.
    allow(
        "POST",
        "/inbox/items/:item_id/claim",
        "the Manager session's own claim, under its session id; guarded: the item's act \
         (act_for_item)",
    ),
    allow(
        "DELETE",
        "/inbox/items/:item_id/claim",
        "release the Manager session's own claim, under its session id; no consent",
    ),
    // Briefing, NOT consent-guarded (approved 2026-11-28 by operator, relayed
    // by fm-mgr): `ah agent command message`, to any session of the tenant.
    allow(
        "POST",
        "/sessions/:id/messages",
        "ah agent command message: brief any session of the tenant, no consent check \
         (B33: a briefing is a message the receiving session may ignore)",
    ),
    // Every feedback route, as any session token has it (FM-AREQ55,
    // approved 2026-12-02 by ZK): a Manager's request is raised as its own
    // session (`manager_feedback_session`). The list and the read are above,
    // the consent-guarded answer with the acts.
    allow(
        "POST",
        "/tasks/:id/feedback",
        "create a feedback request, raised as the Manager's own session",
    ),
    allow(
        "DELETE",
        "/tasks/:id/feedback/:fid",
        "withdraw a feedback request",
    ),
    allow(
        "PUT",
        "/tasks/:id/feedback/:fid/exploration",
        "record a feedback request's exploration",
    ),
    allow(
        "GET",
        "/tasks/:id/feedback/:fid/content",
        "list a feedback request's content",
    ),
    allow(
        "GET",
        "/tasks/:id/feedback/:fid/content/",
        "a feedback request's custom form index",
    ),
    allow(
        "GET",
        "/tasks/:id/feedback/:fid/content/*path",
        "read a feedback request's content",
    ),
    allow(
        "PUT",
        "/tasks/:id/feedback/:fid/content/*path",
        "upload a feedback request's content",
    ),
    allow(
        "DELETE",
        "/tasks/:id/feedback/:fid/content/*path",
        "delete a feedback request's content",
    ),
];

/// Whether `segments` (a request path below `/api/v1`, split on `/`) match
/// `pattern`: a literal segment matches itself, `:name` one non-empty
/// segment, and `*name`, which only ends a pattern, one or more remaining
/// segments, none empty, `.` or `..` (axum's catch-all, minus those
/// spellings).
fn pattern_matches(pattern: &str, segments: &[&str]) -> bool {
    let mut pattern_segments = pattern.trim_start_matches('/').split('/');
    let mut path_segments = segments.iter();
    loop {
        match (pattern_segments.next(), path_segments.next()) {
            (None, None) => return true,
            (Some(want), Some(got)) if want.starts_with('*') => {
                // The catch-all ends the pattern and takes the rest of the
                // path, which must hold no empty and no dot segment (the
                // handler refuses those too; the rule does not rely on it).
                let plain = |segment: &str| !matches!(segment, "" | "." | "..");
                return pattern_segments.next().is_none()
                    && plain(got)
                    && path_segments.all(|rest| plain(rest));
            }
            (Some(want), Some(got)) => {
                if want.starts_with(':') {
                    if got.is_empty() {
                        return false;
                    }
                } else if want != *got {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Whether a request authenticated by a Manager token may call `method`
/// `path` (the full request path, `/api/v1/...`): only the entries of
/// [`MANAGER_TOKEN_ALLOWLIST`]. Fail closed: a path outside `/api/v1`, an
/// empty segment (`//`, a trailing `/`, except where an entry spells it, as
/// the feedback content index `/tasks/:id/feedback/:fid/content/` does), an
/// unknown route and an unknown method are all `false`. Pure, so a new route is denied until it is listed.
pub fn manager_token_may_call(method: &axum::http::Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/") else {
        return false;
    };
    let method = if method == axum::http::Method::HEAD {
        "GET"
    } else {
        method.as_str()
    };
    let segments: Vec<&str> = rest.split('/').collect();
    MANAGER_TOKEN_ALLOWLIST
        .iter()
        .any(|entry| entry.method == method && pattern_matches(entry.pattern, &segments))
}

/// The refusal for a Manager-token request, or `None` when it may proceed:
/// outside the allowlist, or an AREQ ledger read on a multi-tenant hub (one
/// hub-wide ledger with no tenant filter, FM25, as `data_auth` refuses it to
/// a session token there).
pub fn manager_token_refusal(
    method: &axum::http::Method,
    path: &str,
    multi_tenant: bool,
) -> Option<String> {
    if !manager_token_may_call(method, path) {
        return Some(MANAGER_TOKEN_REFUSAL.to_string());
    }
    if multi_tenant && crate::data_auth::is_areq_ledger_read_route(method, path) {
        return Some(format!(
            "{MANAGER_TOKEN_REFUSAL}: the AREQ ledger is one hub-wide ledger that is not \
             tenant-scoped (FM25), so it cannot be read on a multi-tenant hub"
        ));
    }
    None
}

/// The largest JSON body [`redact_manager_response`] buffers to scrub.
const MANAGER_REDACT_LIMIT: usize = 32 * 1024 * 1024;

/// Replace every launch credential field (`apiKey`, `api_key`) of `value`.
pub fn redact_launch_credentials(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if key == "apiKey" || key == "api_key" {
                    if inner.is_string() {
                        *inner = serde_json::Value::String("[redacted]".to_string());
                    }
                } else {
                    redact_launch_credentials(inner);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_launch_credentials),
        _ => {}
    }
}

/// The response to a Manager-token request with launch credentials scrubbed:
/// a JSON body is parsed, [`redact_launch_credentials`] applied and written
/// back; any other body (an event stream) passes through. A JSON body that
/// is too large or does not parse is withheld rather than passed unscrubbed.
pub async fn redact_manager_response(
    response: axum::response::Response,
) -> axum::response::Response {
    use axum::http::header;
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !is_json {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let withheld = || {
        axum::response::IntoResponse::into_response(ServerError::Internal(
            "a response for a Manager token could not be scrubbed of launch credentials"
                .to_string(),
        ))
    };
    let Ok(bytes) = axum::body::to_bytes(body, MANAGER_REDACT_LIMIT).await else {
        return withheld();
    };
    if bytes.is_empty() {
        return axum::response::Response::from_parts(parts, axum::body::Body::empty());
    }
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return withheld();
    };
    redact_launch_credentials(&mut value);
    let Ok(scrubbed) = serde_json::to_vec(&value) else {
        return withheld();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    axum::response::Response::from_parts(parts, axum::body::Body::from(scrubbed))
}

/// The route handlers of the routes that act on a session: each is the
/// ordinary handler behind [`enforce_manager_consent`]. They wrap the ordinary
/// handlers instead of changing them, so those keep their signatures for their
/// direct callers; the router mounts these.
/// The user a feedback request of `task_id` that names no session acts for,
/// and whether their default auto-answer set (`manager_default_auto_answer`,
/// or its default when unset) lets a Manager answer it: it names `feedback`
/// or `all` (q7, approved 2026-12-10; `specs/REST-Service/API.md` § A Manager
/// session's own claim and § User Preferences). The user is the one who
/// created the task, or the deployment owner when the task records no
/// creator; a Manager turn answering the request is charged to that user's
/// own budget (`specs/Spend-Circuit-Breakers.md` § "The Manager's own
/// budget"). `None` when the task is not in `tenant`.
pub async fn task_default_set(
    state: &AppState,
    tenant: &TenantContext,
    task_id: &str,
) -> ServerResult<Option<(String, bool)>> {
    let task = ah_local_db::TaskStore::for_database(state.db.as_ref(), tenant)
        .get(&ah_local_db::TaskId(task_id.to_string()))
        .await
        .map_err(|error| ServerError::Internal(format!("read task {task_id}: {error}")))?;
    let Some(task) = task else {
        return Ok(None);
    };
    let creator = task.created_by_user_id.as_deref();
    let preferences = crate::handlers::user::read_preferences_of(&state.config, tenant, creator)?;
    let user = creator.unwrap_or(crate::handlers::user::OWNER_DOCUMENT).to_string();
    Ok(Some((
        user,
        crate::handlers::user::default_set_allows_feedback(&preferences),
    )))
}

/// Whether the user who created `task_id` lets a Manager answer that task's
/// feedback requests that name no session ([`task_default_set`]); `false`
/// when the task is not in `tenant`.
pub async fn task_creator_allows_feedback(
    state: &AppState,
    tenant: &TenantContext,
    task_id: &str,
) -> ServerResult<bool> {
    Ok(task_default_set(state, tenant, task_id)
        .await?
        .is_some_and(|(_, allows)| allows))
}

pub mod guarded {
    use axum::{
        Extension, Json,
        extract::{Path, State},
        http::HeaderMap,
        response::Response,
    };
    use serde_json::Value;
    use std::future::Future;
    use std::pin::Pin;

    use super::{ActKind, ManagerCaller, enforce_manager_consent, manager_feedback_session};
    use crate::ServerResult;
    use crate::handlers::{feedback, running_agent, session_question_answer, sessions};
    use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
    use crate::state::AppState;
    use ah_local_db::{FeedbackRequestId, FeedbackRequestStore, TenantContext};
    use ah_rest_api_contract::{
        CreateFeedbackRequest, CreateFeedbackResponse, RespondToFeedbackRequest,
        RespondToFeedbackResponse, SessionPromptRequest,
    };

    /// The act a Manager's answer to `request` on `session_id` is: deciding a
    /// held permission gate (`permissions`), answering a question the session
    /// is held on (`questions`), or answering an async feedback request it
    /// sent and kept working past (`feedback`; q7, approved 2026-12-10).
    async fn answer_act(
        state: &AppState,
        tenant_ctx: &TenantContext,
        session_id: &str,
        request: &str,
    ) -> ServerResult<ActKind> {
        if session_question_answer::request_is_permission_gate(state, session_id, request).await? {
            return Ok(ActKind::DecidePermission);
        }
        if session_question_answer::request_is_held(state, session_id, request).await? {
            return Ok(ActKind::AnswerQuestion);
        }
        // Not held on it: a feedback request of the session is async; any
        // other id stays a question, as before.
        let feedback = match request.parse::<i64>() {
            Ok(fid) => FeedbackRequestStore::for_database(state.db.as_ref(), tenant_ctx)
                .get(FeedbackRequestId(fid))
                .await?
                .is_some_and(|record| record.session_id.as_deref() == Some(session_id)),
            Err(_) => false,
        };
        Ok(if feedback {
            ActKind::AnswerFeedback
        } else {
            ActKind::AnswerQuestion
        })
    }

    /// Whether the caller's send is the user's: neither a Manager's (its
    /// token names its session) nor an agent's (a session capability token
    /// or an SDK token). Only the user's send wins over a composing Manager,
    /// and only the user stops one
    /// ([`crate::handlers::inbox::stop_inbox_item_manager`]).
    pub(crate) fn users(headers: &HeaderMap, manager: Option<&ManagerCaller>) -> bool {
        manager.is_none_or(|caller| caller.0.is_none())
            && !crate::data_auth::presents_agent_credential(headers)
    }

    /// Carry out `send`, the caller's answer to `session_id`. The user's
    /// send wins over a composing Manager (`specs/Manager-Agent.md` § The
    /// evaluation scheduler, "The user's send wins"; B35, decided 2026-11-26
    /// by operator, relayed by fm-mgr): before it is delivered, the session's
    /// items are taken for the operator, which ends every Manager's claim on
    /// them and cancels their evaluations here, so nothing a Manager decides
    /// afterwards is delivered. It is never refused for a claim. A send that
    /// fails gives the items back (the cancelled evaluations are retried).
    ///
    /// `send` arrives boxed, and every guarded route boxes the handler it
    /// wraps: inlined, that handler's state machine was held in the guarded
    /// route's future and in this one, and their unoptimized poll frames,
    /// stacked on the route's middleware, overflowed a 2 MiB worker stack in a
    /// debug build (`issues/2026-12-08-the-inbox-answer-and-approve-consent-test-overflows-a-tokio-worker-stack.org`).
    /// Boxed, each layer holds a pointer.
    async fn sent<T>(
        state: &AppState,
        headers: &HeaderMap,
        manager: Option<&ManagerCaller>,
        session_id: &str,
        send: Pin<Box<impl Future<Output = ServerResult<T>>>>,
    ) -> ServerResult<T> {
        let users = users(headers, manager);
        if users {
            crate::handlers::inbox::the_user_answers(state, session_id);
        }
        let sent = send.await;
        if users && sent.is_err() {
            state.config.inbox_claims.operator_withdraws(session_id);
        }
        sent
    }

    /// `POST /api/v1/sessions/{id}/prompt`: [`ActKind::Prompt`].
    // Each argument is an axum extractor the route needs; the session
    // principal is the eighth (ANC-AREQ7, a session as the sender).
    #[allow(clippy::too_many_arguments)]
    pub async fn prompt_session(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        data_principal: Option<Extension<crate::data_auth::DataPrincipal>>,
        State(state): State<AppState>,
        Path(session_id): Path<String>,
        headers: HeaderMap,
        Json(payload): Json<SessionPromptRequest>,
    ) -> ServerResult<Response> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        enforce_manager_consent(&state, &tenant_ctx, caller, &session_id, ActKind::Prompt).await?;
        let send = Box::pin(sessions::prompt_session(
            Extension(tenant_ctx),
            Extension(principal),
            data_principal,
            State(state.clone()),
            Path(session_id.clone()),
            Json(payload),
        ));
        sent(&state, &headers, caller, &session_id, send).await
    }

    /// `POST /api/v1/sessions/{id}/input`: [`ActKind::Prompt`].
    pub async fn post_input(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path(session_id): Path<String>,
        headers: HeaderMap,
        Json(payload): Json<running_agent::RunningAgentInputRequest>,
    ) -> ServerResult<Json<running_agent::RunningAgentInputResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        enforce_manager_consent(&state, &tenant_ctx, caller, &session_id, ActKind::Prompt).await?;
        let send = Box::pin(running_agent::post_input(
            Extension(tenant_ctx),
            Extension(principal),
            State(state.clone()),
            Path(session_id.clone()),
            Json(payload),
        ));
        sent(&state, &headers, caller, &session_id, send).await
    }

    /// `POST /api/v1/sessions/{id}/interrupt`: [`ActKind::Prompt`] (a
    /// turn's interrupt steers the session as a prompt does).
    pub async fn post_interrupt(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path(session_id): Path<String>,
    ) -> ServerResult<Json<running_agent::InterruptTurnResponse>> {
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            manager.as_ref().map(|Extension(caller)| caller),
            &session_id,
            ActKind::Prompt,
        )
        .await?;
        Box::pin(running_agent::post_interrupt(
            Extension(tenant_ctx),
            State(state),
            Path(session_id),
        ))
        .await
    }

    /// `POST /api/v1/sessions/{id}/permissions/{req_id}`:
    /// [`ActKind::DecidePermission`].
    #[allow(clippy::too_many_arguments)] // Each argument is one axum extractor.
    pub async fn post_respond_permission(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, req_id)): Path<(String, String)>,
        headers: HeaderMap,
        Json(payload): Json<running_agent::RunningAgentPermissionRequest>,
    ) -> ServerResult<Json<running_agent::RunningAgentPermissionResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            caller,
            &session_id,
            ActKind::DecidePermission,
        )
        .await?;
        let send = Box::pin(running_agent::post_respond_permission(
            Extension(tenant_ctx),
            Extension(principal),
            Extension(authenticated),
            State(state.clone()),
            Path((session_id.clone(), req_id)),
            Json(payload),
        ));
        sent(&state, &headers, caller, &session_id, send).await
    }

    /// `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`:
    /// [`ActKind::DecidePermission`] (a sandbox privilege gate is a permission
    /// the session waits on).
    pub async fn resolve_sudo_approval(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, request_id)): Path<(String, u64)>,
        headers: HeaderMap,
        Json(body): Json<ah_rest_api_contract::sudo::ResolveSudoApprovalRequest>,
    ) -> ServerResult<Json<ah_rest_api_contract::sudo::ResolveSudoApprovalResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            caller,
            &session_id,
            ActKind::DecidePermission,
        )
        .await?;
        let send = Box::pin(crate::handlers::sudo_approvals::resolve_sudo_approval(
            Extension(tenant_ctx),
            State(state.clone()),
            Path((session_id.clone(), request_id)),
            Json(body),
        ));
        sent(&state, &headers, caller, &session_id, send).await
    }

    /// `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision`:
    /// [`ActKind::DecidePermission`] (an egress gate the session waits on).
    pub async fn resolve_domain_approval(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, request_id)): Path<(String, u64)>,
        headers: HeaderMap,
        Json(body): Json<ah_rest_api_contract::domain::ResolveDomainApprovalRequest>,
    ) -> ServerResult<Json<ah_rest_api_contract::domain::ResolveDomainApprovalResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        enforce_manager_consent(
            &state,
            &tenant_ctx,
            caller,
            &session_id,
            ActKind::DecidePermission,
        )
        .await?;
        let send = Box::pin(crate::handlers::domain_approvals::resolve_domain_approval(
            Extension(tenant_ctx),
            State(state.clone()),
            Path((session_id.clone(), request_id)),
            Json(body),
        ));
        sent(&state, &headers, caller, &session_id, send).await
    }

    /// `POST /api/v1/sessions/{id}/feedback/{request}/respond`:
    /// [`ActKind::AnswerQuestion`], or [`ActKind::DecidePermission`] when the
    /// request is a held permission gate.
    #[allow(clippy::too_many_arguments)] // Each argument is one axum extractor.
    pub async fn respond_to_session_question(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((session_id, request_id)): Path<(String, String)>,
        headers: HeaderMap,
        Json(request): Json<RespondToFeedbackRequest>,
    ) -> ServerResult<Json<Value>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        // A gate's answer decides a permission, not a question: it needs
        // `permissions`, whichever route carries it (`answer_text` maps "Allow
        // once", `confirm` and the like onto a gate's options).
        let act = if caller.is_some_and(|caller| caller.0.is_some()) {
            answer_act(&state, &tenant_ctx, &session_id, &request_id).await?
        } else {
            ActKind::AnswerQuestion
        };
        enforce_manager_consent(&state, &tenant_ctx, caller, &session_id, act).await?;
        let send = Box::pin(session_question_answer::respond_to_session_question(
            Extension(tenant_ctx),
            Extension(principal),
            Extension(authenticated),
            State(state.clone()),
            Path((session_id.clone(), request_id)),
            Json(request),
        ));
        sent(&state, &headers, caller, &session_id, send).await
    }

    /// `POST /api/v1/tasks/{id}/feedback/{fid}/respond`: the act
    /// [`answer_act`] names, on the session the request names; a request that
    /// names none is opted in by its task creator's default auto-answer set
    /// instead ([`enforce_default_set_consent`], q7).
    #[allow(clippy::too_many_arguments)] // Each argument is one axum extractor.
    pub async fn respond_to_feedback(
        Extension(tenant_ctx): Extension<TenantContext>,
        Extension(principal): Extension<RequestPrincipal>,
        Extension(authenticated): Extension<AuthenticatedTenantPrincipal>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path((task_id, feedback_id)): Path<(String, String)>,
        headers: HeaderMap,
        Json(request): Json<RespondToFeedbackRequest>,
    ) -> ServerResult<Json<RespondToFeedbackResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        // Only a request of this task decides; anything else is the
        // handler's own not-found.
        let record = match feedback_id.parse::<i64>() {
            Ok(fid) => FeedbackRequestStore::for_database(state.db.as_ref(), &tenant_ctx)
                .get(FeedbackRequestId(fid))
                .await?
                .filter(|record| record.task_id == task_id),
            Err(_) => None,
        };
        let session_id = record.as_ref().and_then(|record| record.session_id.clone());
        if caller.is_some_and(|caller| caller.0.is_some()) {
            if let Some(record) = record {
                match record.session_id.as_deref() {
                    Some(session_id) => {
                        let act =
                            answer_act(&state, &tenant_ctx, session_id, &record.id.0.to_string())
                                .await?;
                        enforce_manager_consent(&state, &tenant_ctx, caller, session_id, act)
                            .await?;
                    }
                    // A request with no session is opted in by the default
                    // auto-answer set of the user who created its task (q7).
                    None => {
                        super::enforce_default_set_consent(&state, &tenant_ctx, caller, &task_id)
                            .await?;
                    }
                }
            }
        }
        // Boxed: answering delivers to the session, and that future is large
        // in an unoptimized build. Held inline it was laid out in this frame,
        // in `sent`'s and in axum's handler frame, about 500 KB of a 2 MiB
        // test-thread or worker stack, which overflowed once every request
        // names a session (measured in gdb at the overflow;
        // issues/2026-11-17-session-lifecycle-feed-and-dormant-feedback-tests-overflow-their-test-thread-stack.org).
        let send = Box::pin(feedback::respond_to_feedback(
            Extension(tenant_ctx),
            Extension(principal),
            Extension(authenticated),
            State(state.clone()),
            Path((task_id, feedback_id)),
            Json(request),
        ));
        // A request that names a session is an answer to it: the user's
        // wins over a Manager composing one.
        match session_id {
            Some(session_id) => sent(&state, &headers, caller, &session_id, send).await,
            None => send.await,
        }
    }

    /// `POST /api/v1/tasks/{id}/feedback`: a Manager caller's request is
    /// raised as its own session ([`manager_feedback_session`]); every other
    /// caller's is the ordinary create.
    pub async fn create_feedback_for_task(
        Extension(tenant_ctx): Extension<TenantContext>,
        manager: Option<Extension<ManagerCaller>>,
        State(state): State<AppState>,
        Path(task_id): Path<String>,
        Json(mut request): Json<CreateFeedbackRequest>,
    ) -> ServerResult<Json<CreateFeedbackResponse>> {
        let caller = manager.as_ref().map(|Extension(caller)| caller);
        if let Some(session) =
            manager_feedback_session(&state, &tenant_ctx, caller, &task_id, &request).await?
        {
            request.session_id = Some(session);
        }
        Box::pin(feedback::create_feedback_for_task(
            Extension(tenant_ctx),
            State(state),
            Path(task_id),
            Json(request),
        ))
        .await
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use axum::http::HeaderValue;

        fn presenting(authorization: Option<&'static str>) -> HeaderMap {
            let mut headers = HeaderMap::new();
            if let Some(value) = authorization {
                headers.insert(
                    axum::http::header::AUTHORIZATION,
                    HeaderValue::from_static(value),
                );
            }
            headers
        }

        /// FM25 S7 (B35): only the user's send wins over a composing
        /// Manager, and only the user stops one (the stop route asks the
        /// same question). A person's UI credential, or none (a local
        /// caller), is the user's; an agent's credential (a session
        /// capability token, an SDK token) and a Manager's token naming its
        /// session are not (review of FM25 S7: the integration harness
        /// refuses these credentials on the prompt and stop routes before
        /// their handlers, so only this pins the rule).
        #[test]
        fn only_the_users_send_is_the_users() {
            let manager = ManagerCaller(Some("manager-session".to_string()));
            let nobody = ManagerCaller(None);
            assert!(users(&presenting(None), None));
            assert!(users(&presenting(Some("AhUiToken ui")), Some(&nobody)));
            assert!(!users(&presenting(Some("AhSessionToken t")), None));
            assert!(!users(&presenting(Some("AhSdkToken t")), Some(&nobody)));
            assert!(!users(&presenting(Some("Bearer jwt")), Some(&manager)));
            assert!(!users(&presenting(None), Some(&manager)));
        }
    }
}
