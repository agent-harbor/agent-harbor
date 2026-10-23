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

/// The `scope` claim of every recording-upload token.
const RECORDING_UPLOAD_SCOPE: &str = "recording_upload";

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
    pub sid: String,
    /// The executor the token was issued to (from its SVID).
    pub executor_id: String,
    /// The organization of the executor's SVID.
    pub org_id: String,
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
        };
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(self.key.as_slice()),
        )
        .map_err(|_| ServerError::Internal("failed to sign a recording-upload token".to_string()))
    }

    /// Validate a token's signature, expiry and scope.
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
        if claims.scope != RECORDING_UPLOAD_SCOPE
            || claims.sid.is_empty()
            || claims.executor_id.is_empty()
        {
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

/// Re-check, when a recording route is called with a recording-upload token,
/// that the session in the path is the token's and is still placed on the
/// executor the token was issued to. Requests authenticated any other way
/// (`authorization` is `None`) are not affected.
pub async fn authorize_recording_upload(
    db: &Database,
    authorization: Option<&RecordingUploadAuthorization>,
    session_id: &str,
) -> Result<(), ServerError> {
    let Some(RecordingUploadAuthorization(claims)) = authorization else {
        return Ok(());
    };
    if claims.sid != session_id {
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
    #[error("{0}")]
    Internal(String),
}

/// Issue a recording-upload token for `session_id` to the executor of a fleet
/// connection. `executor_id` and `org_id` MUST be the connection's
/// SVID-proven identity. Returns the token and its lifetime in seconds.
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
    let placed = placed_on(database, org_id, session_id, executor_id)
        .await
        .map_err(|err| RecordingUploadRefusal::Internal(err.to_string()))?;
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
        authorize_recording_upload(&db, Some(&auth), "sess-1")
            .await
            .expect("accepted on its own session");
        assert!(
            authorize_recording_upload(&db, Some(&auth), "sess-2").await.is_err(),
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
        assert!(authorize_recording_upload(&db, Some(&foreign), "sess-1").await.is_err());

        // Requests authenticated another way are not affected.
        authorize_recording_upload(&db, None, "sess-2")
            .await
            .expect("no token, no check");
    }

    /// Self-Hosted-Fleet M5 review: a hub without a session secret still
    /// signs recording-upload tokens when its REST stack shares the process,
    /// with a key of its own that verifies only its own tokens; a dedicated
    /// gateway without a secret issues none.
    #[test]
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

    #[test]
    fn no_secret_means_no_signer() {
        assert!(RecordingUploadTokens::from_optional_secret(None).is_none());
        assert!(RecordingUploadTokens::from_optional_secret(Some("")).is_none());
        assert!(RecordingUploadTokens::from_optional_secret(Some("s")).is_some());
    }
}
