// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recording-upload credential of an enrolled executor
//! (Self-Hosted-Fleet.md §3.5, "The executor's recording credential").
//!
//! A session placed on a daemon-enrolled executor records on that executor and
//! uploads the recording to the hub (`POST /api/v1/sessions/{id}/recording/append`
//! and `/finalize`). The executor holds no REST credential of the user's — no
//! API key, no session — and must not: what it does hold is its enrollment, an
//! SVID that its fleet connection to the hub is authenticated with. This module
//! turns that enrollment into the narrowest credential the upload needs:
//!
//! 1. Over its SVID-authenticated fleet connection, the executor asks the
//!    gateway for a token for one session
//!    (`ControlMessage::IssueRecordingUploadToken`). The gateway takes the
//!    executor id and organization from the connection's verified certificate,
//!    never from the message, and issues ([`issue_recording_upload_token`]) only
//!    when the hub's durable placement row (`hosted_executor_assignments`)
//!    places that session on that executor.
//! 2. The executor presents it as `Authorization: AhRecordingToken <token>`.
//!    The tenant middleware accepts the scheme only on the two recording routes
//!    of the session the token names ([`recording_upload_route`]); the
//!    handlers then re-check, at use time, that the session is still placed on
//!    the executor the token was issued to ([`authorize_recording_upload`]).
//!
//! So the credential can append to and finalize the recording of a session
//! placed on that executor, and nothing else: no other route, no other session,
//! no session that has been re-placed elsewhere. It expires after
//! [`RECORDING_UPLOAD_TOKEN_TTL`]; the executor asks for a new one over the same
//! connection when the hub refuses an expired one, so a long session, or one
//! that outlives a hub restart, keeps uploading without any long-lived secret.
//!
//! # The `session_import` scope
//!
//! The same token carries a second scope, `session_import`
//! (Fleet-Session-Archive.md §3, "Authentication"): an executor that imports
//! its machine's native agent sessions asks for it with
//! `ControlMessage::IssueSessionImportToken` ([`issue_session_import_token`]).
//! It names no session. Its claims carry the executor id and organization of
//! the SVID, as for `recording_upload`, plus the SVID's `owner_user_id`, the
//! user the imported sessions belong to. The tenant middleware accepts it, in
//! both deployment modes, on `POST /api/v1/sessions/import` and the read-only
//! `POST /api/v1/sessions/import/held` ([`session_import_route`]) and on the
//! recording routes; the recording
//! handlers then admit it only for a session that executor imported
//! ([`authorize_recording_upload`]).
//!
//! # The `chat_history_import` scope
//!
//! A third scope of the same token, `chat_history_import`
//! (`specs/Hub-Synced-Session-Search.md` § "The ingestion route", Decision
//! 2; HSS6), admits the hub's chat-history ingestion route,
//! `POST /api/v1/chat-history/import` ([`chat_history_import_route`]), and no
//! other. It names no session; its claims are those of a `session_import`
//! token ([`RecordingUploadTokens::mint_chat_history_import`]). The tenant
//! middleware accepts it on a single-user server only, where the route is
//! served; a multi-tenant server does not serve the route (`501`). An
//! executor asks for it with `ControlMessage::IssueChatHistoryImportToken`
//! ([`issue_chat_history_import_token`]), which a multi-tenant server's
//! gateway refuses (`specs/Hub-Synced-Session-Search.md` § "How a device
//! obtains the import token").
//!
//! The token is an HS256 JWT signed with a key derived (HMAC-SHA256,
//! domain-separated) from the hub's session signing secret (`AH_JWT_SECRET`,
//! or the one derived from `--server-token-key`), so it never validates as a
//! user's access token or refresh token. A hub without a session secret signs
//! with a per-process random key instead, shared by its in-process gateway and
//! REST stack ([`RecordingUploadTokens::for_hub`]); its tokens stop validating
//! at a restart and the executor asks again.

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, HostedExecutorAssignmentStore, TenantContext, TenantId};
use axum::http::Method;
use hmac::Mac as _;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};

use crate::error::ServerError;

/// How long one recording-upload token is valid. Short, because the executor
/// can always ask for another over its fleet connection.
pub const RECORDING_UPLOAD_TOKEN_TTL: Duration = Duration::from_secs(60 * 60);

/// The `scope` claim of a token for one placed session's recording.
const RECORDING_UPLOAD_SCOPE: &str = "recording_upload";

/// The `scope` claim of a token for importing an executor's native sessions.
const SESSION_IMPORT_SCOPE: &str = "session_import";

/// The `scope` claim of a token for sending a device's chats to its hub's
/// chat-history ingestion route (HSS6).
const CHAT_HISTORY_IMPORT_SCOPE: &str = "chat_history_import";

/// What a recording-upload token may do, from its `scope` claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingUploadScope {
    /// `recording_upload`: append to and finalize the recording of the one
    /// placed session the token names (single-user servers only).
    RecordingUpload,
    /// `session_import`: register the executor's imported sessions and upload
    /// their recordings (both deployment modes).
    SessionImport,
    /// `chat_history_import`: send the device's chats to the hub's
    /// chat-history ingestion route, and nothing else (single-user servers
    /// only).
    ChatHistoryImport,
}

/// Domain-separation tag for the signing-key derivation. Versioned so a future
/// change of the claim set cannot be confused with this one.
const SIGNING_KEY_TAG: &[u8] = b"ah-recording-upload-token-v1";

/// The claims of a recording-upload token.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordingUploadClaims {
    /// `executor:<executor_id>`, for audit lines.
    pub sub: String,
    pub exp: usize,
    pub iat: usize,
    pub scope: String,
    /// The one session whose recording the token may append to and finalize.
    /// Empty for a `session_import` token, which names no session.
    #[serde(default)]
    pub sid: String,
    /// The executor the token was issued to (from its SVID).
    pub executor_id: String,
    /// The organization of the executor's SVID.
    pub org_id: String,
    /// `session_import` only: the SVID's owner (`issued_svids.owner_user_id`),
    /// the user the imported sessions belong to. `None`: the deployment owner
    /// of a single-user server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
}

impl RecordingUploadClaims {
    /// The token's scope. [`RecordingUploadTokens::validate`] refuses a token
    /// whose scope is neither, so validated claims always have one.
    pub fn scope_kind(&self) -> Option<RecordingUploadScope> {
        match self.scope.as_str() {
            RECORDING_UPLOAD_SCOPE => Some(RecordingUploadScope::RecordingUpload),
            SESSION_IMPORT_SCOPE => Some(RecordingUploadScope::SessionImport),
            CHAT_HISTORY_IMPORT_SCOPE => Some(RecordingUploadScope::ChatHistoryImport),
            _ => None,
        }
    }
}

/// What one `session_import` or `chat_history_import` token is issued for.
#[derive(Debug, Clone, Copy)]
pub struct SessionImportGrant<'a> {
    pub executor_id: &'a str,
    pub org_id: &'a str,
    pub owner_user_id: Option<&'a str>,
}

/// What one token is issued for.
#[derive(Debug, Clone, Copy)]
pub struct RecordingUploadGrant<'a> {
    pub session_id: &'a str,
    pub executor_id: &'a str,
    pub org_id: &'a str,
}

/// Where a hub's recording-upload signing key came from
/// ([`RecordingUploadTokens::for_hub`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingUploadSignerOrigin {
    /// Derived from the session signing secret; survives restarts.
    SessionSecret,
    /// Random, for this process only.
    Ephemeral,
}

/// Signs and verifies recording-upload tokens.
#[derive(Clone)]
pub struct RecordingUploadTokens {
    key: Arc<[u8; 32]>,
}

// The key signs credentials; `Debug` never renders it.
impl std::fmt::Debug for RecordingUploadTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecordingUploadTokens([REDACTED])")
    }
}

impl RecordingUploadTokens {
    /// The signer for a hub whose session signing secret is `secret`.
    pub fn from_session_secret(secret: &str) -> Self {
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
            .expect("HMAC-SHA256 accepts any key length");
        mac.update(SIGNING_KEY_TAG);
        let mut key = [0u8; 32];
        key.copy_from_slice(&mac.finalize().into_bytes());
        Self { key: Arc::new(key) }
    }

    /// The signer for a configured, non-empty session secret; `None` when the
    /// hub has none, in which case no token can be issued or accepted.
    pub fn from_optional_secret(secret: Option<&str>) -> Option<Self> {
        secret.filter(|secret| !secret.is_empty()).map(Self::from_session_secret)
    }

    /// A signer with a fresh random key that lives only as long as this
    /// process. Tokens it signs stop validating when the hub restarts; the
    /// executor then asks for a new one over its reconnected fleet connection
    /// (the uploader's renewal on `401`), so nothing is lost but one round
    /// trip. Only meaningful when the gateway that issues the tokens and the
    /// REST stack that verifies them share this one value in one process.
    pub fn ephemeral() -> Self {
        use rand::RngCore as _;
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self { key: Arc::new(key) }
    }

    /// The signer a hub uses (Self-Hosted-Fleet.md §3.5, "A hub without a
    /// session secret").
    ///
    /// * With a session signing secret: the key derived from it, so tokens
    ///   survive a restart and every process holding the secret agrees.
    /// * Without one, when the REST stack runs in the same process as the
    ///   fleet gateway (`ah server start` with BYO executors): a per-process
    ///   [`Self::ephemeral`] key shared by both, so a placed session's
    ///   recording still reaches the hub instead of being refused.
    /// * Without one and without an in-process REST stack (a dedicated
    ///   gateway whose verifier lives elsewhere): `None`, because a key of its
    ///   own would sign tokens no REST replica could verify.
    pub fn for_hub(
        session_secret: Option<&str>,
        rest_in_process: bool,
    ) -> Option<(Self, RecordingUploadSignerOrigin)> {
        match Self::from_optional_secret(session_secret) {
            Some(tokens) => Some((tokens, RecordingUploadSignerOrigin::SessionSecret)),
            None if rest_in_process => {
                Some((Self::ephemeral(), RecordingUploadSignerOrigin::Ephemeral))
            }
            None => None,
        }
    }

    /// The verifier a REST server uses: the signer its embedding process
    /// handed it (`ServerConfig::recording_upload_tokens`, shared with the
    /// in-process gateway), else the one derived from its session secret.
    pub fn for_server(configured: Option<&Self>, jwt_secret: Option<&str>) -> Option<Self> {
        configured.cloned().or_else(|| Self::from_optional_secret(jwt_secret))
    }

    /// Mint a token for `grant`, valid for `ttl`.
    pub fn mint(
        &self,
        grant: RecordingUploadGrant<'_>,
        ttl: Duration,
    ) -> Result<String, ServerError> {
        let now = chrono::Utc::now().timestamp();
        let ttl = i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX / 2);
        let claims = RecordingUploadClaims {
            sub: format!("executor:{}", grant.executor_id),
            exp: usize::try_from(now.saturating_add(ttl)).unwrap_or(usize::MAX),
            iat: usize::try_from(now).unwrap_or_default(),
            scope: RECORDING_UPLOAD_SCOPE.to_string(),
            sid: grant.session_id.to_string(),
            executor_id: grant.executor_id.to_string(),
            org_id: grant.org_id.to_string(),
            owner_user_id: None,
        };
        self.sign(&claims)
    }

    /// Mint a `session_import` token for `grant`, valid for `ttl`.
    pub fn mint_session_import(
        &self,
        grant: SessionImportGrant<'_>,
        ttl: Duration,
    ) -> Result<String, ServerError> {
        self.mint_unbound(SESSION_IMPORT_SCOPE, grant, ttl)
    }

    /// Mint a `chat_history_import` token for `grant`, valid for `ttl`: the
    /// enrollment's credential for the hub's chat-history ingestion route
    /// (`specs/Hub-Synced-Session-Search.md` § "The ingestion route").
    pub fn mint_chat_history_import(
        &self,
        grant: SessionImportGrant<'_>,
        ttl: Duration,
    ) -> Result<String, ServerError> {
        self.mint_unbound(CHAT_HISTORY_IMPORT_SCOPE, grant, ttl)
    }

    /// Mint a token of `scope` that names no session, for `grant`.
    fn mint_unbound(
        &self,
        scope: &str,
        grant: SessionImportGrant<'_>,
        ttl: Duration,
    ) -> Result<String, ServerError> {
        let now = chrono::Utc::now().timestamp();
        let ttl = i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX / 2);
        let claims = RecordingUploadClaims {
            sub: format!("executor:{}", grant.executor_id),
            exp: usize::try_from(now.saturating_add(ttl)).unwrap_or(usize::MAX),
            iat: usize::try_from(now).unwrap_or_default(),
            scope: scope.to_string(),
            sid: String::new(),
            executor_id: grant.executor_id.to_string(),
            org_id: grant.org_id.to_string(),
            owner_user_id: grant.owner_user_id.map(str::to_string),
        };
        self.sign(&claims)
    }

    fn sign(&self, claims: &RecordingUploadClaims) -> Result<String, ServerError> {
        encode(
            &Header::new(Algorithm::HS256),
            claims,
            &EncodingKey::from_secret(self.key.as_slice()),
        )
        .map_err(|_| ServerError::Internal("failed to sign a recording-upload token".to_string()))
    }

    /// Validate a token's signature, expiry and scope. A `recording_upload`
    /// token must name a session; a `session_import` or
    /// `chat_history_import` token must not.
    pub fn validate(&self, token: &str) -> Result<RecordingUploadClaims, ServerError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;
        validation.validate_aud = false;
        validation.leeway = 30;
        validation.set_required_spec_claims(&["exp"]);
        let claims = decode::<RecordingUploadClaims>(
            token,
            &DecodingKey::from_secret(self.key.as_slice()),
            &validation,
        )
        .map_err(|_| ServerError::Auth("invalid or expired recording-upload token".to_string()))?
        .claims;
        let well_formed = !claims.executor_id.is_empty()
            && match claims.scope_kind() {
                Some(RecordingUploadScope::RecordingUpload) => !claims.sid.is_empty(),
                Some(
                    RecordingUploadScope::SessionImport | RecordingUploadScope::ChatHistoryImport,
                ) => claims.sid.is_empty() && !claims.org_id.is_empty(),
                None => false,
            };
        if !well_formed {
            return Err(ServerError::Auth(
                "the token is not a recording-upload token".to_string(),
            ));
        }
        Ok(claims)
    }
}

/// The session id of a recording-upload route
/// (`POST /api/v1/sessions/{id}/recording/{append|finalize}`), or `None` for
/// any other method or path. These two routes are the only ones a
/// recording-upload token is accepted on.
pub fn recording_upload_route<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    if method != Method::POST {
        return None;
    }
    let rest = path.strip_prefix("/api/v1/sessions/")?;
    let (session_id, action) = rest.split_once("/recording/")?;
    let valid_id = !session_id.is_empty() && !session_id.contains('/');
    (valid_id && matches!(action, "append" | "finalize")).then_some(session_id)
}

/// The session id of an AHR download (`GET /api/v1/sessions/{id}/recording`
/// whose query is exactly `format=ahr`), the one route besides a session's
/// recording upload routes that a `recording_upload` token is accepted on: an
/// executor resuming an archived session downloads the recording of the
/// session its continuation continues (Fleet-Session-Archive.md §5,
/// "Executor targeting"). The download handler then admits it only for that
/// one source ([`authorize_continuation_source_download`]).
pub fn continuation_source_download_route<'a>(
    method: &Method,
    path: &'a str,
    query: Option<&str>,
) -> Option<&'a str> {
    if method != Method::GET || query != Some("format=ahr") {
        return None;
    }
    let session_id = path.strip_prefix("/api/v1/sessions/")?.strip_suffix("/recording")?;
    (!session_id.is_empty() && !session_id.contains('/')).then_some(session_id)
}

/// Admit an executor's `recording_upload` token on the AHR download of
/// `source_session_id` only when the session the token names (`sid`, a
/// continuation the hub placed on that executor) continues it
/// (`continues_from`), is still placed on the executor the token was issued
/// to, and has not ended (its placement is `assigned` or `running`).
/// Everything else is refused, as `403`, before any byte of the source is
/// read, and audited.
pub async fn authorize_continuation_source_download(
    db: &Database,
    tenant: &TenantContext,
    authorization: &RecordingUploadAuthorization,
    source_session_id: &str,
) -> Result<(), ServerError> {
    let claims = &authorization.0;
    let refuse = |reason: &str| {
        tracing::warn!(
            target: "ah_audit",
            event = "continuation_source_download_refused",
            executor_id = %claims.executor_id,
            continuation = %claims.sid,
            source = %source_session_id,
            reason,
            "an executor's recording credential asked for a recording it may not read"
        );
        Err(ServerError::Forbidden(
            "an executor's recording credential downloads only the recording of the session its \
             continuation continues"
                .to_string(),
        ))
    };
    if claims.scope_kind() != Some(RecordingUploadScope::RecordingUpload) || claims.sid.is_empty() {
        return refuse("not a recording_upload token");
    }
    let continuation = ah_local_db::SessionStore::for_database(db, tenant).get(&claims.sid).await?;
    if continuation.and_then(|row| row.continues_from).as_deref() != Some(source_session_id) {
        return refuse("the token's session does not continue the requested one");
    }
    match live_placement_on(db, &claims.org_id, &claims.sid, &claims.executor_id).await? {
        LivePlacement::Live => {}
        LivePlacement::Elsewhere => {
            return refuse("the token's continuation is not placed on its executor");
        }
        // The executor reads the source before its run; a continuation that
        // has ended (or was cancelled) needs it no more, so a leaked or
        // replayed credential of a finished run reads nothing.
        LivePlacement::Ended => return refuse("the token's continuation has ended"),
    }
    Ok(())
}

/// Whether `method` + `path` is an import route: the registration
/// (`POST /api/v1/sessions/import`) or the held lookup of the caller's own
/// keys (`POST /api/v1/sessions/import/held`), the routes besides the
/// recording routes that a `session_import` token is accepted on.
pub fn session_import_route(method: &Method, path: &str) -> bool {
    method == Method::POST
        && (path == "/api/v1/sessions/import" || path == "/api/v1/sessions/import/held")
}

/// Whether `method` + `path` is the hub's chat-history ingestion route
/// (`POST /api/v1/chat-history/import`), the one route a
/// `chat_history_import` token is accepted on.
pub fn chat_history_import_route(method: &Method, path: &str) -> bool {
    method == Method::POST && path == crate::handlers::chat_history_import::CHAT_HISTORY_IMPORT_PATH
}

/// The validated claims a recording-upload request carried, inserted as a
/// request extension by the tenant middleware so the recording handlers can
/// re-check the placement ([`authorize_recording_upload`]).
#[derive(Debug, Clone)]
pub struct RecordingUploadAuthorization(pub RecordingUploadClaims);

/// Whether `session_id` is currently placed on `executor_id` (organization
/// `org_id`), according to the hub's durable placement row.
async fn placed_on(
    db: &Database,
    org_id: &str,
    session_id: &str,
    executor_id: &str,
) -> Result<bool, ServerError> {
    let org = TenantId::new(org_id.to_string())
        .map_err(|_| ServerError::Forbidden("the token's organization is invalid".to_string()))?;
    let tenant = TenantContext::new(org);
    let assignment =
        HostedExecutorAssignmentStore::for_database(db, &tenant).get(session_id).await?;
    Ok(assignment.is_some_and(|row| {
        row.executor_id == executor_id
            && (row.session_id == session_id || row.executor_session_id == session_id)
    }))
}

/// Where a session's placement stands for the executor a token was issued to
/// ([`live_placement_on`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LivePlacement {
    /// Placed on that executor and not ended (`assigned`, `running`).
    Live,
    /// Placed on that executor, and ended (`succeeded`, `failed`,
    /// `cancelled`, or anything else that is not live).
    Ended,
    /// Not placed, or placed on another executor.
    Elsewhere,
}

/// [`placed_on`], telling a live placement apart from one that has ended.
async fn live_placement_on(
    db: &Database,
    org_id: &str,
    session_id: &str,
    executor_id: &str,
) -> Result<LivePlacement, ServerError> {
    let org = TenantId::new(org_id.to_string())
        .map_err(|_| ServerError::Forbidden("the token's organization is invalid".to_string()))?;
    let tenant = TenantContext::new(org);
    let assignment =
        HostedExecutorAssignmentStore::for_database(db, &tenant).get(session_id).await?;
    Ok(match assignment {
        Some(row)
            if row.executor_id == executor_id
                && (row.session_id == session_id || row.executor_session_id == session_id) =>
        {
            if matches!(row.status.as_str(), "assigned" | "running") {
                LivePlacement::Live
            } else {
                LivePlacement::Ended
            }
        }
        _ => LivePlacement::Elsewhere,
    })
}

/// Re-check, when a recording route is called with a recording-upload token,
/// that the token may reach the session in the path. Requests authenticated
/// any other way (`authorization` is `None`) are not affected.
///
/// * `recording_upload`: the session is the token's and is still placed on
///   the executor the token was issued to.
/// * `session_import`: the session's recording is uploaded only by its
///   origin node, under recording generations, and the import registration
///   that put it there names the token's executor as that origin
///   (Fleet-Session-Archive.md §3, "Authentication" and "Session
///   properties"). A session whose recording the server ingests from the
///   running session, or one another executor imported, is refused.
pub async fn authorize_recording_upload(
    db: &Database,
    tenant: &TenantContext,
    authorization: Option<&RecordingUploadAuthorization>,
    session_id: &str,
) -> Result<(), ServerError> {
    let Some(RecordingUploadAuthorization(claims)) = authorization else {
        return Ok(());
    };
    match claims.scope_kind() {
        Some(RecordingUploadScope::RecordingUpload) => {}
        Some(RecordingUploadScope::SessionImport) => {
            return authorize_imported_session_upload(db, tenant, claims, session_id).await;
        }
        // A `chat_history_import` token reaches no recording route (the
        // tenant middleware admits it on the chat-history ingestion route
        // only); refused here too, so the reach never rests on one layer.
        Some(RecordingUploadScope::ChatHistoryImport) | None => {
            log_token_refused(session_id, "token_scope");
            return Err(ServerError::Forbidden(
                "the token is not a recording-upload token".to_string(),
            ));
        }
    }
    if claims.sid != session_id {
        log_token_refused(session_id, "token_session");
        return Err(ServerError::Forbidden(
            "the recording-upload token was issued for another session".to_string(),
        ));
    }
    if !placed_on(db, &claims.org_id, session_id, &claims.executor_id).await? {
        tracing::warn!(
            target: "ah_audit",
            event = "recording_upload_refused",
            executor_id = %claims.executor_id,
            session_id = %session_id,
            "a recording upload named a session not placed on its executor"
        );
        return Err(ServerError::Forbidden(
            "the session is not placed on the executor this token was issued to".to_string(),
        ));
    }
    Ok(())
}

/// Log an upload refused for its token as `recording_append_refused`
/// (Fleet-Observability.md § 3.3): `token_scope` for a token of another kind,
/// `token_session` for one issued for another session. The token itself is
/// never logged.
fn log_token_refused(session_id: &str, reason: &'static str) {
    tracing::warn!(
        target: "ah_audit",
        event = "recording_append_refused",
        session_id = %crate::handlers::direct_sessions::loggable_id(session_id),
        status = 403_u16,
        reason,
        "a recording upload was refused for its token"
    );
}

/// The `session_import` half of [`authorize_recording_upload`].
async fn authorize_imported_session_upload(
    db: &Database,
    tenant: &TenantContext,
    claims: &RecordingUploadClaims,
    session_id: &str,
) -> Result<(), ServerError> {
    let org_id = tenant.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    // The property admits the scope at all: only a recording its origin node
    // uploads under recording generations is uploaded by an executor's
    // import. The registration's key names which executor that origin is;
    // the scope is the import's own, so it reads the import's key.
    let generation =
        ah_local_db::RecordingGenerations::get(tx.as_mut(), org_id, session_id).await?;
    let registration = match generation {
        Some(_) => ah_local_db::ImportedSessions::get(tx.as_mut(), org_id, session_id).await?,
        None => None,
    };
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    if registration.is_some_and(|row| row.origin_node == claims.executor_id) {
        return Ok(());
    }
    tracing::warn!(
        target: "ah_audit",
        event = "session_import_upload_refused",
        executor_id = %claims.executor_id,
        session_id = %session_id,
        "a session-import upload named a session its executor did not import"
    );
    Err(ServerError::Forbidden(
        "the session is not one the executor this token was issued to imported".to_string(),
    ))
}

/// Why the gateway refused to issue a token. Logged, never sent to the peer
/// beyond a generic refusal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordingUploadRefusal {
    #[error("this hub has no session signing secret to sign recording-upload tokens with")]
    NoSigningKey,
    #[error("this gateway has no durable store to check the session's placement")]
    NoDatabase,
    #[error("the session is not placed on this executor")]
    NotPlacedHere,
    #[error("the session id is not valid")]
    InvalidSession,
    #[error(
        "the executor's SVID has no owner, and a multi-tenant server imports sessions only on \
         behalf of a user"
    )]
    NoOwner,
    #[error("a multi-tenant server does not serve the chat-history import")]
    ChatImportNotServed,
    #[error("{0}")]
    Internal(String),
}

/// Issue a recording-upload token for `session_id` to the executor of a fleet
/// connection. `executor_id` and `org_id` MUST be the connection's
/// SVID-proven identity. Returns the token and its lifetime in seconds.
///
/// The session must be placed on that executor. On hosted PostgreSQL the
/// placement must also be live (`assigned` or `running`): the gateway's
/// login reads it only through the session-placement predicate
/// ([`ah_local_db::HOSTED_GATEWAY_SESSION_PLACEMENT_FUNCTION`]), which answers
/// that question alone.
pub async fn issue_recording_upload_token(
    database: Option<&Database>,
    tokens: Option<&RecordingUploadTokens>,
    executor_id: &str,
    org_id: &str,
    session_id: &str,
) -> Result<(String, u64), RecordingUploadRefusal> {
    let tokens = tokens.ok_or(RecordingUploadRefusal::NoSigningKey)?;
    let database = database.ok_or(RecordingUploadRefusal::NoDatabase)?;
    let valid_id = !session_id.is_empty()
        && session_id.len() <= 256
        && !session_id.contains('/')
        && !session_id.chars().any(char::is_control);
    if !valid_id {
        return Err(RecordingUploadRefusal::InvalidSession);
    }
    // On hosted PostgreSQL the gateway runs on its own login, which holds no
    // grant on the placement rows; it asks the session-placement predicate,
    // which also requires the placement to be live. A SQLite gateway reads
    // the placement row directly.
    let placed = if database.backend() == ah_local_db::connection::DatabaseBackend::Postgres {
        ah_local_db::hosted_gateway_session_placement_is_live(
            database.pool(),
            org_id,
            executor_id,
            session_id,
        )
        .await
        .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?
    } else {
        placed_on(database, org_id, session_id, executor_id)
            .await
            .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?
    };
    if !placed {
        return Err(RecordingUploadRefusal::NotPlacedHere);
    }
    let token = tokens
        .mint(
            RecordingUploadGrant {
                session_id,
                executor_id,
                org_id,
            },
            RECORDING_UPLOAD_TOKEN_TTL,
        )
        .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?;
    Ok((token, RECORDING_UPLOAD_TOKEN_TTL.as_secs()))
}

/// Issue a `session_import` token to the executor of a fleet connection
/// (Fleet-Session-Archive.md §3, "Authentication"). `executor_id`, `org_id`
/// and `svid_serial_hex` MUST be the connection's SVID-proven identity: the
/// executor id and organization the gateway authenticated, and the serial of
/// the certificate it presented. Returns the token and its lifetime in
/// seconds.
///
/// The SVID's `issued_svids` row gives the owner the imported sessions belong
/// to (`owner_user_id`). A serial the store does not know (development and
/// test certificates, which a single-user hub accepts) has no owner. Without
/// an owner, a single-user server's deployment owner owns the sessions; a
/// multi-tenant server, recognised as the gateway recognises a hosted one
/// (a PostgreSQL store, `authoritative_executor_tenant` in the access point),
/// refuses, because there every session belongs to a user.
pub async fn issue_session_import_token(
    database: Option<&Database>,
    tokens: Option<&RecordingUploadTokens>,
    executor_id: &str,
    org_id: &str,
    svid_serial_hex: &str,
) -> Result<(String, u64), RecordingUploadRefusal> {
    let tokens = tokens.ok_or(RecordingUploadRefusal::NoSigningKey)?;
    let database = database.ok_or(RecordingUploadRefusal::NoDatabase)?;
    let svid = ah_local_db::IssuedSvidStore::new(database.pool())
        .get_by_serial(svid_serial_hex)
        .await
        .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?;
    let owner_user_id =
        svid.and_then(|row| row.owner_user_id).filter(|owner| !owner.trim().is_empty());
    let multi_tenant = database.backend() == ah_local_db::connection::DatabaseBackend::Postgres;
    if owner_user_id.is_none() && multi_tenant {
        return Err(RecordingUploadRefusal::NoOwner);
    }
    let token = tokens
        .mint_session_import(
            SessionImportGrant {
                executor_id,
                org_id,
                owner_user_id: owner_user_id.as_deref(),
            },
            RECORDING_UPLOAD_TOKEN_TTL,
        )
        .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?;
    Ok((token, RECORDING_UPLOAD_TOKEN_TTL.as_secs()))
}

/// Whether a gateway over `database` serves a multi-tenant server: a
/// PostgreSQL store that the hub did not open in the single-owner mode
/// (`Database::open_single_owner_postgres`). This is how the gateway
/// recognises a hosted server for `session_import` (a PostgreSQL store,
/// `authoritative_executor_tenant` in the access point), refined by the one
/// single-user hub that also runs on PostgreSQL: a single-owner hub shares
/// its own database with its gateway and serves the chat-history import.
fn gateway_serves_multi_tenant(
    backend: ah_local_db::connection::DatabaseBackend,
    single_owner_postgres: bool,
) -> bool {
    backend == ah_local_db::connection::DatabaseBackend::Postgres && !single_owner_postgres
}

/// Issue a `chat_history_import` token to the executor of a fleet connection
/// (`specs/Hub-Synced-Session-Search.md` § "How a device obtains the import
/// token"). `executor_id` and `org_id` MUST be the connection's SVID-proven
/// identity. Returns the token and its lifetime in seconds.
///
/// The token names no session and no owner: the chats it sends belong to the
/// single-user hub's one member, whatever owner the SVID names. A
/// multi-tenant server ([`gateway_serves_multi_tenant`]) refuses, because it
/// does not serve the chat-history ingestion route (`501`); so does a
/// gateway without a durable store, which cannot tell which server it is.
pub async fn issue_chat_history_import_token(
    database: Option<&Database>,
    tokens: Option<&RecordingUploadTokens>,
    executor_id: &str,
    org_id: &str,
) -> Result<(String, u64), RecordingUploadRefusal> {
    let tokens = tokens.ok_or(RecordingUploadRefusal::NoSigningKey)?;
    let database = database.ok_or(RecordingUploadRefusal::NoDatabase)?;
    if gateway_serves_multi_tenant(database.backend(), database.is_single_owner_postgres()) {
        return Err(RecordingUploadRefusal::ChatImportNotServed);
    }
    let token = tokens
        .mint_chat_history_import(
            SessionImportGrant {
                executor_id,
                org_id,
                owner_user_id: None,
            },
            RECORDING_UPLOAD_TOKEN_TTL,
        )
        .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?;
    Ok((token, RECORDING_UPLOAD_TOKEN_TTL.as_secs()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> RecordingUploadGrant<'static> {
        RecordingUploadGrant {
            session_id: "sess-1",
            executor_id: "exec-a",
            org_id: "org-1",
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_token_validates_only_under_its_own_derived_key() {
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let token = tokens.mint(grant(), RECORDING_UPLOAD_TOKEN_TTL).expect("mint");
        let claims = tokens.validate(&token).expect("valid");
        assert_eq!(claims.sid, "sess-1");
        assert_eq!(claims.executor_id, "exec-a");
        assert_eq!(claims.org_id, "org-1");

        // Another hub's secret does not validate it.
        let other = RecordingUploadTokens::from_session_secret("other-secret");
        assert!(other.validate(&token).is_err());

        // It is not an access token: the base session secret itself does not
        // verify it, so the REST auth layer's JWT check refuses it.
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_aud = false;
        assert!(
            decode::<serde_json::Value>(
                &token,
                &DecodingKey::from_secret(b"hub-secret"),
                &validation
            )
            .is_err(),
            "a recording-upload token must not verify under the session secret"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_expired_token_is_refused() {
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let now = chrono::Utc::now().timestamp() as usize;
        let claims = RecordingUploadClaims {
            sub: "executor:exec-a".to_string(),
            exp: now - 3600,
            iat: now - 7200,
            scope: RECORDING_UPLOAD_SCOPE.to_string(),
            sid: "sess-1".to_string(),
            executor_id: "exec-a".to_string(),
            org_id: "org-1".to_string(),
            owner_user_id: None,
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(tokens.key.as_slice()),
        )
        .unwrap();
        assert!(tokens.validate(&token).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_the_two_recording_routes_match() {
        assert_eq!(
            recording_upload_route(&Method::POST, "/api/v1/sessions/s-1/recording/append"),
            Some("s-1")
        );
        assert_eq!(
            recording_upload_route(&Method::POST, "/api/v1/sessions/s-1/recording/finalize"),
            Some("s-1")
        );
        for (method, path) in [
            (Method::GET, "/api/v1/sessions/s-1/recording/append"),
            (Method::POST, "/api/v1/sessions/s-1/recording/history"),
            (Method::POST, "/api/v1/sessions/s-1/prompt"),
            (Method::POST, "/api/v1/sessions//recording/append"),
            (Method::POST, "/api/v1/sessions/a/b/recording/append"),
            (Method::POST, "/api/v1/tasks"),
        ] {
            assert_eq!(
                recording_upload_route(&method, path),
                None,
                "{method} {path}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn debug_never_renders_the_key() {
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let rendered = format!("{tokens:?}");
        assert!(rendered.contains("REDACTED"), "{rendered}");
        assert!(!rendered.contains("hub-secret"));
    }

    /// A database holding `session` placed on `executor`.
    async fn placed(session: &str, executor: &str) -> Database {
        use ah_local_db::{NewHostedExecutorAssignment, SessionRecord, SessionStore};
        let db = Database::open_in_memory().await.expect("database");
        let tenant = TenantContext::default();
        SessionStore::new(db.pool(), &tenant)
            .insert(&SessionRecord {
                id: session.to_string(),
                task_id: None,
                role: None,
                project_id: None,
                repo_id: None,
                workspace_id: None,
                agent_id: None,
                runtime_id: None,
                multiplexer_kind: None,
                mux_session: None,
                mux_window: None,
                pane_left: None,
                pane_right: None,
                pid_agent: None,
                status: "running".to_string(),
                log_path: None,
                workspace_path: None,
                started_at: "2026-10-17T00:00:00Z".to_string(),
                ended_at: None,
                agent_config: None,
                runtime_config: None,
                parent_session_ids: None,
                continues_from: None,
                forked_from_session_id: None,
                forked_from_moment_id: None,
                forked_from_snapshot_id: None,
                agentharborfs_branch_id: None,
                base_snapshot_id: None,
                head_snapshot_id: None,
                starting_point_selection_kind: None,
                starting_point_artifact_identity: None,
                starting_point_fallback_reason: None,
                associated_account: None,
                associated_provider: None,
                account_lineage: Vec::new(),
                effective_allowed_providers: None,
                effective_allowed_accounts: None,
                history_exposed_repositories: Vec::new(),
                priority: Default::default(),
                origin_front_end: Default::default(),
                workspace_facts: None,
                governing_data_sources: Vec::new(),
            })
            .await
            .expect("session");
        HostedExecutorAssignmentStore::new(db.pool())
            .assign(NewHostedExecutorAssignment {
                session_id: session,
                org_id: tenant.org_id().as_ref(),
                team_id: None,
                executor_id: executor,
                executor_session_id: session,
                command_id: "command-1",
                request_payload: "{}",
            })
            .await
            .expect("assignment");
        db
    }

    /// The gateway issues a token only for a session placed on the asking
    /// executor, and the handlers' re-check accepts it only for that session
    /// while it stays placed there.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn tokens_are_issued_and_accepted_only_for_sessions_placed_on_the_executor() {
        let db = placed("sess-1", "exec-a").await;
        let org = TenantContext::default().org_id().as_str().to_string();
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");

        let (token, ttl) =
            issue_recording_upload_token(Some(&db), Some(&tokens), "exec-a", &org, "sess-1")
                .await
                .expect("issued for its own session");
        assert_eq!(ttl, RECORDING_UPLOAD_TOKEN_TTL.as_secs());
        let claims = tokens.validate(&token).expect("valid");
        let auth = RecordingUploadAuthorization(claims);
        authorize_recording_upload(&db, &TenantContext::default(), Some(&auth), "sess-1")
            .await
            .expect("accepted on its own session");
        assert!(
            authorize_recording_upload(&db, &TenantContext::default(), Some(&auth), "sess-2")
                .await
                .is_err(),
            "never on another session"
        );

        // Another executor, an unplaced session, a hub without a key or a
        // database: no token.
        for (executor, session) in [("exec-b", "sess-1"), ("exec-a", "sess-2")] {
            assert_eq!(
                issue_recording_upload_token(Some(&db), Some(&tokens), executor, &org, session)
                    .await
                    .expect_err("refused"),
                RecordingUploadRefusal::NotPlacedHere,
                "{executor} {session}"
            );
        }
        assert_eq!(
            issue_recording_upload_token(Some(&db), None, "exec-a", &org, "sess-1")
                .await
                .expect_err("no key"),
            RecordingUploadRefusal::NoSigningKey
        );
        assert_eq!(
            issue_recording_upload_token(None, Some(&tokens), "exec-a", &org, "sess-1")
                .await
                .expect_err("no database"),
            RecordingUploadRefusal::NoDatabase
        );
        assert_eq!(
            issue_recording_upload_token(Some(&db), Some(&tokens), "exec-a", &org, "a/b")
                .await
                .expect_err("not an id"),
            RecordingUploadRefusal::InvalidSession
        );

        // A token for a session since placed on another executor is refused at
        // use time: the claims alone are not enough.
        let foreign = RecordingUploadAuthorization(RecordingUploadClaims {
            executor_id: "exec-b".to_string(),
            ..tokens.validate(&token).expect("valid")
        });
        assert!(
            authorize_recording_upload(&db, &TenantContext::default(), Some(&foreign), "sess-1")
                .await
                .is_err()
        );

        // Requests authenticated another way are not affected.
        authorize_recording_upload(&db, &TenantContext::default(), None, "sess-2")
            .await
            .expect("no token, no check");
    }

    /// Self-Hosted-Fleet M5 review: a hub without a session secret still
    /// signs recording-upload tokens when its REST stack shares the process,
    /// with a key of its own that verifies only its own tokens; a dedicated
    /// gateway without a secret issues none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_hub_without_a_session_secret_signs_with_a_per_process_key() {
        let (derived, origin) =
            RecordingUploadTokens::for_hub(Some("hub-secret"), false).expect("derived signer");
        assert_eq!(origin, RecordingUploadSignerOrigin::SessionSecret);
        let token = derived.mint(grant(), RECORDING_UPLOAD_TOKEN_TTL).expect("mint");
        RecordingUploadTokens::from_session_secret("hub-secret")
            .validate(&token)
            .expect("the derived key is the same in every process holding the secret");

        let (ephemeral, origin) =
            RecordingUploadTokens::for_hub(None, true).expect("in-process signer");
        assert_eq!(origin, RecordingUploadSignerOrigin::Ephemeral);
        let token = ephemeral.mint(grant(), RECORDING_UPLOAD_TOKEN_TTL).expect("mint");
        assert_eq!(ephemeral.validate(&token).expect("own token").sid, "sess-1");
        assert!(
            ephemeral.clone().validate(&token).is_ok(),
            "clones share the key (gateway and REST stack)"
        );
        assert!(
            RecordingUploadTokens::ephemeral().validate(&token).is_err(),
            "another process's key does not verify it"
        );
        assert!(
            RecordingUploadTokens::for_hub(Some(""), true)
                .is_some_and(|(_, origin)| origin == RecordingUploadSignerOrigin::Ephemeral),
            "an empty secret is no secret"
        );
        assert!(RecordingUploadTokens::for_hub(None, false).is_none());
    }

    /// FSA4: a `session_import` token names no session, carries the owner,
    /// and is told apart from a `recording_upload` token by its scope; a
    /// token that mixes the two shapes is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn session_import_tokens_validate_with_their_own_shape() {
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let token = tokens
            .mint_session_import(
                SessionImportGrant {
                    executor_id: "exec-a",
                    org_id: "org-1",
                    owner_user_id: Some("alice"),
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint");
        let claims = tokens.validate(&token).expect("valid");
        assert_eq!(
            claims.scope_kind(),
            Some(RecordingUploadScope::SessionImport)
        );
        assert!(claims.sid.is_empty());
        assert_eq!(claims.owner_user_id.as_deref(), Some("alice"));

        // HSS6: a `chat_history_import` token has the same shape.
        let chat = tokens
            .mint_chat_history_import(
                SessionImportGrant {
                    executor_id: "exec-a",
                    org_id: "org-1",
                    owner_user_id: None,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint");
        let chat = tokens.validate(&chat).expect("valid");
        assert_eq!(
            chat.scope_kind(),
            Some(RecordingUploadScope::ChatHistoryImport)
        );
        assert!(chat.sid.is_empty());

        let upload = tokens.validate(&tokens.mint(grant(), RECORDING_UPLOAD_TOKEN_TTL).unwrap());
        assert_eq!(
            upload.expect("valid").scope_kind(),
            Some(RecordingUploadScope::RecordingUpload)
        );

        // Hand-signed claims with the wrong shape for their scope.
        let now = chrono::Utc::now().timestamp() as usize;
        let sign = |scope: &str, sid: &str| {
            let claims = RecordingUploadClaims {
                sub: "executor:exec-a".to_string(),
                exp: now + 600,
                iat: now,
                scope: scope.to_string(),
                sid: sid.to_string(),
                executor_id: "exec-a".to_string(),
                org_id: "org-1".to_string(),
                owner_user_id: None,
            };
            tokens.sign(&claims).expect("sign")
        };
        for (scope, sid) in [
            (SESSION_IMPORT_SCOPE, "sess-1"),
            (CHAT_HISTORY_IMPORT_SCOPE, "sess-1"),
            (RECORDING_UPLOAD_SCOPE, ""),
            ("admin", ""),
        ] {
            assert!(
                tokens.validate(&sign(scope, sid)).is_err(),
                "{scope} {sid:?}"
            );
        }
    }

    /// FSA4: the recording routes admit a `session_import` token only for a
    /// session its executor imported into the request's tenant, never for a
    /// live session or another executor's import.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_import_tokens_reach_only_their_executors_imported_sessions() {
        use ah_local_db::{
            ImportKey, ImportProvenanceFields, ImportedSessions, NativeFileState,
            NewImportedSession,
        };
        // `sess-1` is a placed (live) session; `imp-a` and `imp-b` are
        // imported by exec-a and exec-b.
        let db = placed("sess-1", "exec-a").await;
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        for (session, executor) in [("imp-a", "exec-a"), ("imp-b", "exec-b")] {
            ah_local_db::test_insert_minimal_session_row(db.pool(), session, &org)
                .await
                .expect("session");
            let mut tx = db.begin_tenant_tx(&org).await.expect("tx");
            assert!(
                ImportedSessions::insert(
                    tx.as_mut(),
                    &org,
                    &NewImportedSession {
                        session_id: session,
                        key: ImportKey {
                            origin_node: executor,
                            agent: "codex",
                            native_session_id: session,
                        },
                        state: NativeFileState {
                            converter_version: 1,
                            native_len: 0,
                            native_sha256: &"a".repeat(64),
                        },
                        provenance: ImportProvenanceFields::default(),
                        owner_user_id: None,
                    },
                )
                .await
                .expect("insert")
            );
            tx.commit().await.expect("commit");
        }
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let claims = tokens
            .validate(
                &tokens
                    .mint_session_import(
                        SessionImportGrant {
                            executor_id: "exec-a",
                            org_id: &org,
                            owner_user_id: None,
                        },
                        RECORDING_UPLOAD_TOKEN_TTL,
                    )
                    .expect("mint"),
            )
            .expect("valid");
        let auth = RecordingUploadAuthorization(claims);
        authorize_recording_upload(&db, &tenant, Some(&auth), "imp-a")
            .await
            .expect("its own import");
        for session in ["imp-b", "sess-1", "unknown"] {
            assert!(
                matches!(
                    authorize_recording_upload(&db, &tenant, Some(&auth), session).await,
                    Err(ServerError::Forbidden(_))
                ),
                "{session} must be refused"
            );
        }
        // Another tenant's view of the same session finds no import.
        let other = TenantContext::new(
            TenantId::new("99999999-9999-9999-9999-999999999999".to_string()).expect("org"),
        );
        assert!(authorize_recording_upload(&db, &other, Some(&auth), "imp-a").await.is_err());
    }

    /// FSA4: the gateway's `session_import` token carries the owner of the
    /// presented SVID; a serial the store does not know has none, which a
    /// single-user (SQLite) hub accepts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_import_tokens_carry_the_svid_owner() {
        let db = Database::open_in_memory().await.expect("database");
        let org = TenantContext::default().org_id().as_str().to_string();
        ah_local_db::IssuedSvidStore::new(db.pool())
            .record_issued(&ah_local_db::IssuedSvidRow {
                serial_hex: "0a0b".to_string(),
                tenant: org.clone(),
                team_id: None,
                owner_user_id: Some("alice".to_string()),
                project: None,
                vm_id: "exec-a".to_string(),
                spiffe_id: "spiffe://fleet/executor/exec-a".to_string(),
                issued_at: 1,
                expires_at: i64::MAX / 2,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("svid");
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let (token, ttl) =
            issue_session_import_token(Some(&db), Some(&tokens), "exec-a", &org, "0a0b")
                .await
                .expect("issued");
        assert_eq!(ttl, RECORDING_UPLOAD_TOKEN_TTL.as_secs());
        let claims = tokens.validate(&token).expect("valid");
        assert_eq!(
            claims.scope_kind(),
            Some(RecordingUploadScope::SessionImport)
        );
        assert_eq!(claims.owner_user_id.as_deref(), Some("alice"));
        assert_eq!(claims.executor_id, "exec-a");

        let (token, _) =
            issue_session_import_token(Some(&db), Some(&tokens), "exec-a", &org, "ffff")
                .await
                .expect("an unregistered serial on a single-user hub");
        assert_eq!(tokens.validate(&token).expect("valid").owner_user_id, None);

        assert_eq!(
            issue_session_import_token(Some(&db), None, "exec-a", &org, "0a0b")
                .await
                .expect_err("no key"),
            RecordingUploadRefusal::NoSigningKey
        );
        assert_eq!(
            issue_session_import_token(None, Some(&tokens), "exec-a", &org, "0a0b")
                .await
                .expect_err("no database"),
            RecordingUploadRefusal::NoDatabase
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_secret_means_no_signer() {
        assert!(RecordingUploadTokens::from_optional_secret(None).is_none());
        assert!(RecordingUploadTokens::from_optional_secret(Some("")).is_none());
        assert!(RecordingUploadTokens::from_optional_secret(Some("s")).is_some());
    }

    /// A token presented for another session is refused and logged as
    /// `recording_append_refused` with `reason=token_session`, without the
    /// token (Fleet-Observability.md § 3.3).
    #[tokio::test(flavor = "current_thread")]
    async fn a_token_for_another_session_is_logged_without_the_token() {
        #[derive(Clone, Default)]
        struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Captured {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("captured").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let captured = Captured::default();
        let sink = captured.clone();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(move || sink.clone())
                .with_ansi(false)
                .finish(),
        );

        let db = placed("sess-1", "exec-a").await;
        let org = TenantContext::default().org_id().as_str().to_string();
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let (token, _) =
            issue_recording_upload_token(Some(&db), Some(&tokens), "exec-a", &org, "sess-1")
                .await
                .expect("issued");
        let auth = RecordingUploadAuthorization(tokens.validate(&token).expect("valid"));
        assert!(
            authorize_recording_upload(&db, &TenantContext::default(), Some(&auth), "sess-2")
                .await
                .is_err()
        );

        let text = String::from_utf8_lossy(&captured.0.lock().expect("captured")).into_owned();
        let refused: Vec<&str> = text
            .lines()
            .filter(|line| line.contains("event=\"recording_append_refused\""))
            .collect();
        assert_eq!(refused.len(), 1, "{text}");
        for field in [
            " WARN ",
            "session_id=sess-2",
            "status=403",
            "reason=\"token_session\"",
        ] {
            assert!(
                refused[0].contains(field),
                "{field} missing: {}",
                refused[0]
            );
        }
        assert!(!text.contains(&token), "the token is never logged");
    }

    /// HSS6: the gateway refuses the chat-history import token on a
    /// multi-tenant server (a PostgreSQL store not opened single-owner) and
    /// issues it on a SQLite hub and on a single-owner PostgreSQL hub.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_multi_tenant_gateway_refuses_the_chat_history_import() {
        use ah_local_db::connection::DatabaseBackend;
        assert!(gateway_serves_multi_tenant(
            DatabaseBackend::Postgres,
            false
        ));
        assert!(!gateway_serves_multi_tenant(
            DatabaseBackend::Postgres,
            true
        ));
        assert!(!gateway_serves_multi_tenant(DatabaseBackend::Sqlite, false));
    }

    /// HSS6: on a SQLite hub the gateway issues a `chat_history_import` token
    /// for the SVID's executor and organization, naming no session and no
    /// owner; without a signer, or without a store, it refuses.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sqlite_hub_issues_a_chat_history_import_token() {
        let database = Database::open_in_memory().await.expect("database");
        let tokens = RecordingUploadTokens::from_session_secret("hub-secret");
        let (token, ttl) =
            issue_chat_history_import_token(Some(&database), Some(&tokens), "exec-a", "org-1")
                .await
                .expect("issued");
        assert_eq!(ttl, RECORDING_UPLOAD_TOKEN_TTL.as_secs());
        let claims = tokens.validate(&token).expect("valid");
        assert_eq!(
            claims.scope_kind(),
            Some(RecordingUploadScope::ChatHistoryImport)
        );
        assert_eq!(claims.executor_id, "exec-a");
        assert_eq!(claims.org_id, "org-1");
        assert!(claims.sid.is_empty());
        assert_eq!(claims.owner_user_id, None);

        assert!(matches!(
            issue_chat_history_import_token(Some(&database), None, "exec-a", "org-1").await,
            Err(RecordingUploadRefusal::NoSigningKey)
        ));
        assert!(matches!(
            issue_chat_history_import_token(None, Some(&tokens), "exec-a", "org-1").await,
            Err(RecordingUploadRefusal::NoDatabase)
        ));
    }
}
