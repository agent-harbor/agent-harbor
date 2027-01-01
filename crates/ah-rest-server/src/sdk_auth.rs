// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-scoped credentials for the manager-facing TaskOrchestrationSDK.
//!
//! SDK credentials use the raw HTTP scheme specified in
//! `specs/Task-Orchestration-SDK.md`: `Authorization:
//! AhSdkToken <token>`. The token is intentionally accepted only by the
//! narrow SDK allowlist below. Normal REST callers keep using the existing
//! local/JWT/API-key paths; holding an SDK token never grants full REST access.

use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::{TaskId, TaskStore, TenantContext, TenantId};
use ah_rest_api_contract::FilterQuery;
use axum::{
    extract::{Request, State},
    http::{Method, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

const SDK_SCOPE: &str = "sdk";
const DEFAULT_TOKEN_TTL_SECS: i64 = 30 * 24 * 60 * 60;

/// The lifetime of a limit-ingest token that no control connection holds
/// (milestone AL2c, [`LimitIngestBinding::Detached`]): a launcher that `exec`s
/// into its sandbox (the macOS Seatbelt arm) cannot keep a connection open
/// for the session, so the token's own expiry bounds it instead. A day covers
/// a working session; a longer one stops recording limits then, and nothing
/// else about it changes.
pub const LIMIT_INGEST_DETACHED_TTL_SECS: i64 = 24 * 60 * 60;

/// The most connection-bound limit-ingest leases live at once. Each is one
/// running sandboxed launch, so this is never reached in use; it bounds what
/// a misbehaving local client can make the daemon hold.
pub const MAX_LIVE_LIMIT_INGEST_LEASES: usize = 4096;

/// Request extension inserted after an SDK token is validated and authorized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkAuthContext {
    pub task_id: String,
    pub org_id: Option<String>,
    /// Active-team selection carried by the SDK token (Org-Team OT2). A hint,
    /// not authority: it is only meaningful after re-verification against live
    /// `team_members` membership in the resolved org.
    pub active_team_id: Option<String>,
    pub subject: String,
    pub role: String,
    /// Who the server issued the token TO, when it was issued to one
    /// execution rather than to a task's Manager or a REST caller
    /// ([`SdkOrigin`]). Signed, so a caller can neither forge nor drop it.
    pub origin: Option<SdkOrigin>,
    /// The session whose launch the token was minted for
    /// ([`SdkTokenClaims::session_id`]), when it was. Signed, but a consumer
    /// still re-checks that the session belongs to [`Self::task_id`] in the
    /// request's tenant before acting on it.
    pub session_id: Option<String>,
}

/// The execution an SDK token was issued to.
///
/// Graph-Workflows GW4 (`specs/Graph-Workflows.md` §"Graph validation",
/// recursion limits): the runtime bounds a run's nested-workflow path,
/// including graphs started through commands and routers. A registered
/// workflow command or router runs as a `workflow` operation, and the token
/// its execution is given names that operation, so a run it starts is nested
/// within the path that operation recorded (for a run's node, under that
/// run), and an operation it creates records the same path — derived from
/// this signed claim, never from anything the request says
/// ([`crate::handlers::operations::caller_nesting`]). A token carrying an
/// origin is also narrower than its role ([`refuse_outside_execution_scope`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SdkOrigin {
    /// The execution of one operation of the token's task.
    Operation {
        #[serde(rename = "operationId")]
        operation_id: String,
    },
}

/// JWT claims for a Manager SDK token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdkTokenClaims {
    pub sub: String,
    pub exp: usize,
    pub scope: String,
    #[serde(rename = "taskId")]
    pub task_id: String,
    #[serde(rename = "tenantId", skip_serializing_if = "Option::is_none", default)]
    pub org_id: Option<String>,
    /// Optional active-team selection (Org-Team OT2). A signed hint that MUST be
    /// re-verified against live `team_members` membership before it scopes a
    /// request — see [`crate::auth::Claims::active_team_id`]. `default` keeps
    /// older tokens (no team claim) deserializing cleanly.
    #[serde(rename = "teamId", skip_serializing_if = "Option::is_none", default)]
    pub active_team_id: Option<String>,
    pub role: String,
    /// The execution the token was issued to ([`SdkOrigin`]); absent on a
    /// Manager's or a REST caller's token.
    #[serde(rename = "origin", skip_serializing_if = "Option::is_none", default)]
    pub origin: Option<SdkOrigin>,
    /// The session whose launch the token was minted for
    /// (`specs/Task-Orchestration-SDK.md` § "Authentication and scope", "The
    /// session claim"): present only on a token the server mints for one
    /// session's launch ([`SdkTokenIssuer::mint_session_launch_token`]),
    /// absent on every other (a REST caller's, an `ah exec` workflow's, an
    /// operation execution's). Covered by the token's HS256 signature like
    /// every claim, so a holder can neither add, change nor drop it. It
    /// grants nothing. It limits `submitResult` to that session's own result
    /// (`handlers::sdk::submit_result`), and `POST /api/v1/ask` reads it to
    /// attribute a completed deep-research brief to the session
    /// (`specs/Public-Telemetry-Badges.md` § "Deep research briefs"), after
    /// re-checking that the session belongs to this token's task and tenant.
    /// `default` keeps every token minted before the claim existed verifying.
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none", default)]
    pub session_id: Option<String>,
}

/// The environment variable that carries the deployment's SDK token signing
/// key: exactly 32 bytes, hex or standard base64. A hosted deployment requires
/// it on every REST replica and refuses to boot without it.
pub const SDK_TOKEN_HMAC_KEY_ENV: &str = "AH_SDK_TOKEN_HMAC_KEY";

/// The deployment-shared key that signs and verifies SDK tokens.
///
/// A token is a bearer the hosted API accepts through the front door, where
/// any replica may serve the request, and a placed manager harness keeps
/// using its token across a replica's restart. Before Batch S2 every process
/// signed with a key it generated at startup, so a token verified only on the
/// process that minted it
/// (issue `2026-10-14-an-sdk-token-verifies-only-on-the-server-process-that-minted-it`, fixed in `a086fb3a84`).
/// Like the organization-context key (`AH_ORG_CONTEXT_HMAC_KEY`) it is
/// configured once per deployment, required in a hosted deployment, held by
/// no database, and never rendered: `Debug` prints a redaction marker.
#[derive(Clone)]
pub struct SdkTokenKey(Arc<[u8; 32]>);

impl std::fmt::Debug for SdkTokenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SdkTokenKey([REDACTED])")
    }
}

impl SdkTokenKey {
    /// A key from exactly 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: [u8; 32] = bytes.try_into().ok()?;
        Some(Self(Arc::new(bytes)))
    }

    /// Decode an operator-supplied key in the encodings the deployment's other
    /// keys accept (exactly 32 bytes as hex or standard base64).
    pub fn decode(raw: &str) -> Option<Self> {
        Self::from_bytes(&ah_platform_api::hosted_boot::decode_kek(raw)?)
    }
}

/// In-process signer/verifier for Manager SDK tokens.
#[derive(Clone)]
pub struct SdkTokenIssuer {
    secret: Arc<Vec<u8>>,
    ttl_secs: i64,
    /// The live connection-bound limit-ingest leases (their `jti`s), shared
    /// by every clone and every [`Self::expiring_in`] derivative, so a lease
    /// released through one is dead for all.
    limit_ingest_leases: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

// Manual `Debug` impl: `secret` is the HMAC signing key for every SDK token
// the process ever mints, so anyone who reads it can forge manager-scoped
// tokens for any task. The derived `Debug` would print `secret: Arc<Vec<u8>>`
// as `[…numeric bytes…]`, leaking that key into any log, error rendering, or
// panic backtrace that formats an `SdkTokenIssuer`. Keep the (non-secret)
// TTL visible so operator diagnostics still work.
impl std::fmt::Debug for SdkTokenIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkTokenIssuer")
            .field("secret", &"[REDACTED]")
            .field("ttl_secs", &self.ttl_secs)
            .finish()
    }
}

impl SdkTokenIssuer {
    /// Create an issuer with an ephemeral random secret for this server process.
    pub fn new_ephemeral() -> Self {
        let mut secret = Vec::with_capacity(32);
        secret.extend_from_slice(Uuid::new_v4().as_bytes());
        secret.extend_from_slice(Uuid::new_v4().as_bytes());
        Self {
            secret: Arc::new(secret),
            ttl_secs: DEFAULT_TOKEN_TTL_SECS,
            limit_ingest_leases: Arc::default(),
        }
    }

    /// Create an issuer that signs with the deployment's shared key, so every
    /// process of the deployment verifies the tokens of every other one.
    pub fn from_key(key: &SdkTokenKey) -> Self {
        Self {
            secret: Arc::new(key.0.to_vec()),
            ttl_secs: DEFAULT_TOKEN_TTL_SECS,
            limit_ingest_leases: Arc::default(),
        }
    }

    /// The issuer a server process uses: the deployment's shared key when one
    /// is configured, otherwise a key of its own. A hosted deployment cannot
    /// reach the second branch (its boot refuses to start without the key);
    /// a local, single-user server is the one process that verifies its
    /// tokens.
    pub fn for_deployment(key: Option<&SdkTokenKey>) -> Self {
        key.map(Self::from_key).unwrap_or_else(Self::new_ephemeral)
    }

    /// Create an issuer with a deterministic secret. Intended for tests.
    pub fn with_secret(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: Arc::new(secret.into()),
            ttl_secs: DEFAULT_TOKEN_TTL_SECS,
            limit_ingest_leases: Arc::default(),
        }
    }

    /// The same issuer (same signing key), minting tokens that expire `ttl`
    /// after they are minted instead of the default 30 days. A token that is
    /// delivered through a durable row is bounded to the work it serves.
    pub fn expiring_in(&self, ttl: std::time::Duration) -> Self {
        Self {
            secret: Arc::clone(&self.secret),
            ttl_secs: i64::try_from(ttl.as_secs()).unwrap_or(DEFAULT_TOKEN_TTL_SECS),
            limit_ingest_leases: Arc::clone(&self.limit_ingest_leases),
        }
    }

    /// Mint a manager-scoped SDK token for one task.
    pub fn mint_manager_token(&self, task_id: &str) -> Result<String, ServerError> {
        self.mint_manager_token_for_tenant(task_id, None)
    }

    /// Mint a manager-scoped SDK token for one task and tenant.
    pub fn mint_manager_token_for_tenant(
        &self,
        task_id: &str,
        org_id: Option<&str>,
    ) -> Result<String, ServerError> {
        self.mint_manager_token_for_scope(task_id, org_id, None)
    }

    /// Mint a manager-scoped SDK token for one task, tenant, and active team
    /// (Org-Team OT2). The team is embedded only as a hint; the server
    /// re-verifies it against live `team_members` membership before scoping.
    pub fn mint_manager_token_for_scope(
        &self,
        task_id: &str,
        org_id: Option<&str>,
        active_team_id: Option<&str>,
    ) -> Result<String, ServerError> {
        self.mint_token_for_role(task_id, "manager", org_id, active_team_id)
    }

    /// Mint an SDK token carrying a role other than `manager`.
    ///
    /// Until M16 every token was minted `manager`, so `SdkAuthContext::role`
    /// existed but no handler could usefully read it and the role gate the spec
    /// describes could not be written OR tested. `putGraph` is the first
    /// capability that is genuinely role-bounded rather than scope-bounded, and
    /// a gate that only ever sees one role value is a gate nothing proves.
    ///
    /// The token is otherwise identical: same signature, same task scope, same
    /// expiry. A sub-session token is not weaker in what it can REACH — it is
    /// weaker in what it may REWRITE.
    pub fn mint_token_for_role(
        &self,
        task_id: &str,
        role: &str,
        org_id: Option<&str>,
        active_team_id: Option<&str>,
    ) -> Result<String, ServerError> {
        self.mint_claims(SdkTokenClaims {
            sub: format!("{role}:{task_id}"),
            exp: 0,
            scope: SDK_SCOPE.to_string(),
            task_id: task_id.to_string(),
            org_id: org_id.map(str::to_string),
            active_team_id: active_team_id.map(str::to_string),
            role: role.to_string(),
            origin: None,
            session_id: None,
        })
    }

    /// Mint the manager-scoped SDK token given to the launch of session
    /// `session_id` of `task_id`: a [`Self::mint_manager_token_for_tenant`]
    /// token that also carries the session claim
    /// ([`SdkTokenClaims::session_id`]), so a deep-research ask made with it
    /// is attributed to that session. Only a minter that launches one
    /// specific session calls this; every other keeps minting without the
    /// claim.
    pub fn mint_session_launch_token(
        &self,
        task_id: &str,
        org_id: Option<&str>,
        session_id: &str,
    ) -> Result<String, ServerError> {
        if session_id.trim().is_empty() {
            return Err(ServerError::Internal(
                "a session-launch SDK token needs a session id".to_string(),
            ));
        }
        self.mint_claims(SdkTokenClaims {
            sub: format!("manager:{task_id}"),
            exp: 0,
            scope: SDK_SCOPE.to_string(),
            task_id: task_id.to_string(),
            org_id: org_id.map(str::to_string),
            active_team_id: None,
            role: "manager".to_string(),
            origin: None,
            session_id: Some(session_id.to_string()),
        })
    }

    /// Mint the token the execution of operation `operation_id` of `task_id`
    /// is given (Graph-Workflows GW4): task-scoped like any SDK token, carrying
    /// `role` — the role the operation was created under, so the execution
    /// acts with its creator's authority and no more — and its ORIGIN, the
    /// operation, which the server reads to place any run the execution
    /// starts under the run whose node it executes ([`SdkOrigin`]).
    pub fn mint_operation_token(
        &self,
        task_id: &str,
        role: &str,
        org_id: Option<&str>,
        operation_id: &str,
    ) -> Result<String, ServerError> {
        self.mint_claims(SdkTokenClaims {
            sub: format!("operation:{operation_id}"),
            exp: 0,
            scope: SDK_SCOPE.to_string(),
            task_id: task_id.to_string(),
            org_id: org_id.map(str::to_string),
            active_team_id: None,
            role: role.to_string(),
            origin: Some(SdkOrigin::Operation {
                operation_id: operation_id.to_string(),
            }),
            session_id: None,
        })
    }

    /// Sign `claims`, expiring this issuer's TTL from now.
    fn mint_claims(&self, mut claims: SdkTokenClaims) -> Result<String, ServerError> {
        let exp = chrono::Utc::now().timestamp() + self.ttl_secs;
        claims.exp = exp as usize;
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|err| ServerError::Internal(format!("failed to mint SDK token: {err}")))
    }

    /// Validate and decode an SDK token.
    pub fn validate(&self, token: &str) -> Result<SdkTokenClaims, ServerError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;
        validation.validate_aud = false;
        validation.leeway = 60;
        validation.set_required_spec_claims(&["exp"]);

        let claims =
            decode::<SdkTokenClaims>(token, &DecodingKey::from_secret(&self.secret), &validation)
                .map_err(|err| ServerError::Auth(format!("Invalid SDK token: {err}")))?
                .claims;

        if claims.scope != SDK_SCOPE {
            return Err(ServerError::Forbidden(
                "SDK token does not carry sdk scope".to_string(),
            ));
        }
        if claims.task_id.trim().is_empty() {
            return Err(ServerError::Forbidden(
                "SDK token is missing task scope".to_string(),
            ));
        }

        Ok(claims)
    }
}

/// The JWT scope of a session capability token. Distinct from [`SDK_SCOPE`],
/// so an SDK token is never accepted as a session token or the reverse
/// (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as implemented").
pub const SESSION_CAPABILITY_SCOPE: &str = "session";

/// Claims of a session capability token: the credential the daemon gives every
/// session it launches (SDS-AREQ5), naming the session and the data sources
/// granted to it.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionCapabilityClaims {
    pub sub: String,
    pub exp: usize,
    pub scope: String,
    /// The session the token was minted for.
    pub sid: String,
    /// The data sources the session's launch grants (`llm-chat-history`,
    /// `session-history`, …). Empty until SDS7 adds the `data-sources` grant.
    pub sources: Vec<String>,
    /// The accounts (`<agent>:<name>`, or a bare registry name) whose limit
    /// observations the session's capture wrapper may post to the ingest
    /// route when the daemon holds no ledger row for the session
    /// (`specs/Account-Limits-Dashboard.md` § REST API, "Access control";
    /// milestone AL2c). Empty for every token the executor mints, whose
    /// session has a row and is checked against its ledger.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limit_accounts: Vec<String>,
    /// The lease of a connection-bound limit-ingest token
    /// ([`LimitIngestBinding::Connection`]): the token is valid only while
    /// the issuer holds this id, which the daemon releases when the
    /// launcher's control connection closes. `None` for every other token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
}

/// How long a limit-ingest token (milestone AL2c) stays valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitIngestBinding {
    /// While the issuer holds its lease. The daemon releases it when the
    /// launcher's control connection that minted it closes: when the launch
    /// ends (the launcher waits for its sandboxed agent) or the launcher
    /// dies.
    Connection,
    /// Until it expires, [`LIMIT_INGEST_DETACHED_TTL_SECS`] after minting:
    /// for a launcher that replaces itself with the sandbox and so cannot
    /// hold a connection for the session.
    Detached,
}

/// The lease of a connection-bound limit-ingest token; releasing it
/// ([`SdkTokenIssuer::release_limit_ingest_lease`]) ends the token. It is the
/// token's `jti`, not the token, so holding it grants nothing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LimitIngestLease(String);

/// A minted limit-ingest token and, for a connection-bound one, its lease.
pub struct LimitIngestGrant {
    /// The token. Never logged.
    pub token: String,
    /// `Some` exactly for [`LimitIngestBinding::Connection`].
    pub lease: Option<LimitIngestLease>,
}

// Manual `Debug`: the token is a credential.
impl std::fmt::Debug for LimitIngestGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LimitIngestGrant")
            .field("token", &"[REDACTED]")
            .field("lease", &self.lease)
            .finish()
    }
}

// Manual `Debug`: the claims carry nothing secret, but keeping the shape
// explicit documents that a token string is never part of them.
impl std::fmt::Debug for SessionCapabilityClaims {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCapabilityClaims")
            .field("sid", &self.sid)
            .field("sources", &self.sources)
            .field("limit_accounts", &self.limit_accounts)
            .field("leased", &self.jti.is_some())
            .field("exp", &self.exp)
            .finish()
    }
}

impl SdkTokenIssuer {
    /// How long a session capability token minted by this issuer lives
    /// ([`Self::mint_session_capability_token`]). A Manager session's
    /// credential ([`crate::manager_consent::ManagerCredentials`]) lives
    /// exactly as long, so the two end together.
    pub fn session_capability_ttl(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::try_from(self.ttl_secs).unwrap_or(0))
    }

    /// Mint the session capability token for `session_id`, listing `sources`.
    ///
    /// Signed with the same key as SDK tokens (one deployment key, verified by
    /// every replica) under [`SESSION_CAPABILITY_SCOPE`]. Its `exp` is the
    /// issuer's TTL; the data-endpoint check also refuses it once the session
    /// has ended, which is what "expires with the session" means.
    pub fn mint_session_capability_token(
        &self,
        session_id: &str,
        sources: &[String],
    ) -> Result<String, ServerError> {
        self.mint_session_capability(session_id, sources, &[], self.ttl_secs, None)
    }

    /// Mint the limit-ingest capability of `session_id`'s capture wrapper
    /// (milestone AL2c): a session capability token that grants **no** data
    /// source, so it reads nothing, and names the accounts whose limit
    /// observations the wrapper may post (`limit_accounts`). Minted only for
    /// a launcher the control socket attested as unsandboxed
    /// (`ah_server::rpc::server`). It lives as `binding` says: a
    /// [`LimitIngestBinding::Connection`] token until its lease is released,
    /// a [`LimitIngestBinding::Detached`] one for at most
    /// [`LIMIT_INGEST_DETACHED_TTL_SECS`].
    pub fn mint_limit_ingest_token(
        &self,
        session_id: &str,
        limit_accounts: &[String],
        binding: LimitIngestBinding,
    ) -> Result<LimitIngestGrant, ServerError> {
        if limit_accounts.iter().all(|account| account.trim().is_empty()) {
            return Err(ServerError::BadRequest(
                "a limit-ingest token needs at least one account".to_string(),
            ));
        }
        match binding {
            LimitIngestBinding::Detached => {
                let ttl_secs = self.ttl_secs.min(LIMIT_INGEST_DETACHED_TTL_SECS);
                let token =
                    self.mint_session_capability(session_id, &[], limit_accounts, ttl_secs, None)?;
                Ok(LimitIngestGrant { token, lease: None })
            }
            LimitIngestBinding::Connection => {
                let jti = Uuid::new_v4().to_string();
                {
                    let mut leases = self.lock_limit_ingest_leases()?;
                    if leases.len() >= MAX_LIVE_LIMIT_INGEST_LEASES {
                        return Err(ServerError::ServiceUnavailable(format!(
                            "{MAX_LIVE_LIMIT_INGEST_LEASES} limit-ingest tokens are already live"
                        )));
                    }
                    leases.insert(jti.clone());
                }
                let lease = LimitIngestLease(jti.clone());
                match self.mint_session_capability(
                    session_id,
                    &[],
                    limit_accounts,
                    self.ttl_secs,
                    Some(jti),
                ) {
                    Ok(token) => Ok(LimitIngestGrant {
                        token,
                        lease: Some(lease),
                    }),
                    Err(error) => {
                        self.release_limit_ingest_lease(&lease);
                        Err(error)
                    }
                }
            }
        }
    }

    /// End a connection-bound limit-ingest token: from now on it validates
    /// nowhere. Returns how many leases remain live. Releasing an unknown or
    /// already released lease changes nothing.
    pub fn release_limit_ingest_lease(&self, lease: &LimitIngestLease) -> usize {
        match self.limit_ingest_leases.lock() {
            Ok(mut leases) => {
                leases.remove(&lease.0);
                leases.len()
            }
            // A poisoned set validates no leased token again
            // (`lock_limit_ingest_leases` fails closed), so the lease is dead.
            Err(_) => 0,
        }
    }

    fn lock_limit_ingest_leases(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, std::collections::HashSet<String>>, ServerError> {
        self.limit_ingest_leases.lock().map_err(|_| {
            ServerError::Internal("the limit-ingest lease set is poisoned".to_string())
        })
    }

    fn mint_session_capability(
        &self,
        session_id: &str,
        sources: &[String],
        limit_accounts: &[String],
        ttl_secs: i64,
        jti: Option<String>,
    ) -> Result<String, ServerError> {
        if session_id.trim().is_empty() {
            return Err(ServerError::Internal(
                "a session capability token needs a session id".to_string(),
            ));
        }
        let exp = chrono::Utc::now().timestamp() + ttl_secs;
        let claims = SessionCapabilityClaims {
            sub: format!("session:{session_id}"),
            exp: exp as usize,
            scope: SESSION_CAPABILITY_SCOPE.to_string(),
            sid: session_id.to_string(),
            sources: sources.to_vec(),
            limit_accounts: limit_accounts
                .iter()
                .map(|account| account.trim().to_string())
                .filter(|account| !account.is_empty())
                .collect(),
            jti,
        };
        encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|err| {
            ServerError::Internal(format!("failed to mint session capability token: {err}"))
        })
    }

    /// Validate a session capability token's signature, expiry and scope.
    /// Whether its session is still live is checked by the caller, which holds
    /// the session store (`crate::data_auth`).
    pub fn validate_session_capability(
        &self,
        token: &str,
    ) -> Result<SessionCapabilityClaims, ServerError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;
        validation.validate_aud = false;
        validation.leeway = 60;
        validation.set_required_spec_claims(&["exp"]);
        let claims = decode::<SessionCapabilityClaims>(
            token,
            &DecodingKey::from_secret(&self.secret),
            &validation,
        )
        // The decoder's message names the failing check, never the token.
        .map_err(|err| ServerError::Auth(format!("invalid session capability token: {err}")))?
        .claims;
        if claims.scope != SESSION_CAPABILITY_SCOPE {
            return Err(ServerError::Auth(
                "the token is not a session capability token".to_string(),
            ));
        }
        if claims.sid.trim().is_empty() {
            return Err(ServerError::Auth(
                "the session capability token names no session".to_string(),
            ));
        }
        // A connection-bound limit-ingest token (AL2c) is valid only while
        // its lease is: once released, its launch has ended.
        if let Some(jti) = claims.jti.as_deref() {
            if !self.lock_limit_ingest_leases()?.contains(jti) {
                return Err(ServerError::Auth(
                    "the limit-ingest token's launch has ended".to_string(),
                ));
            }
        }
        Ok(claims)
    }
}

/// Build the only credential environment variables a manager launch needs.
pub fn manager_sdk_environment(
    issuer: &SdkTokenIssuer,
    task_id: &str,
    sdk_base_url: &str,
) -> Result<Vec<(String, String)>, ServerError> {
    manager_sdk_environment_for_tenant(issuer, task_id, None, sdk_base_url)
}

/// Build manager SDK environment variables scoped to a tenant.
pub fn manager_sdk_environment_for_tenant(
    issuer: &SdkTokenIssuer,
    task_id: &str,
    org_id: Option<&str>,
    sdk_base_url: &str,
) -> Result<Vec<(String, String)>, ServerError> {
    Ok(vec![
        (
            "AH_SDK_TOKEN".to_string(),
            issuer.mint_manager_token_for_tenant(task_id, org_id)?,
        ),
        ("AH_SDK_BASE_URL".to_string(), sdk_base_url.to_string()),
    ])
}

/// Build the manager SDK environment variables of the launch of session
/// `session_id`: as [`manager_sdk_environment_for_tenant`], with the token
/// carrying the session claim ([`SdkTokenIssuer::mint_session_launch_token`]).
pub fn manager_sdk_environment_for_session_launch(
    issuer: &SdkTokenIssuer,
    task_id: &str,
    org_id: Option<&str>,
    session_id: &str,
    sdk_base_url: &str,
) -> Result<Vec<(String, String)>, ServerError> {
    Ok(vec![
        (
            "AH_SDK_TOKEN".to_string(),
            issuer.mint_session_launch_token(task_id, org_id, session_id)?,
        ),
        ("AH_SDK_BASE_URL".to_string(), sdk_base_url.to_string()),
    ])
}

/// Resolve the SDK base URL to inject into manager/loop-driver processes.
pub fn sdk_base_url_for_state(state: &AppState) -> Option<String> {
    match state.server_port {
        Some(port) => Some(format!("http://127.0.0.1:{port}/api/v1")),
        None => sdk_base_url_for_config(&state.config),
    }
}

/// The SDK base URL of the server `config` describes, for processes it
/// launches on its own host: `AH_SERVER_PORT`, else the configured bind port.
/// `None` when neither names a port (a server bound to an ephemeral port).
pub fn sdk_base_url_for_config(config: &crate::config::ServerConfig) -> Option<String> {
    let port = std::env::var("AH_SERVER_PORT").ok().and_then(|s| s.parse().ok()).or_else(|| {
        let port = config.bind_addr.port();
        (port != 0).then_some(port)
    })?;
    Some(format!("http://127.0.0.1:{port}/api/v1"))
}

/// Middleware that constrains `Authorization: AhSdkToken ...` requests.
pub async fn sdk_auth_middleware(
    State(state): State<std::sync::Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(auth) = req.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok())
    else {
        return next.run(req).await;
    };

    if !auth.starts_with("AhSdkToken ") {
        return next.run(req).await;
    }

    let token = crate::auth::scheme_credential(auth, "AhSdkToken").unwrap_or_default();
    let claims = match state.sdk_tokens.validate(token) {
        Ok(claims) => claims,
        Err(err) => return err.into_response(),
    };
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        && claims.org_id.is_none()
    {
        return ServerError::Forbidden(
            "SDK token is missing tenant scope in multi-tenant mode".to_string(),
        )
        .into_response();
    }

    let tenant_ctx = sdk_tenant_context(&claims).map_err(|err| err.into_response());
    let tenant_ctx = match tenant_ctx {
        Ok(tenant_ctx) => tenant_ctx,
        Err(response) => return response,
    };

    if let Err(err) = ensure_task_not_terminal(&state, &tenant_ctx, &claims.task_id).await {
        return err.into_response();
    }

    if let Err(err) =
        authorize_sdk_request(&state, &tenant_ctx, &claims, req.method(), req.uri().path()).await
    {
        return err.into_response();
    }

    req.extensions_mut().insert(tenant_ctx);
    req.extensions_mut().insert(SdkAuthContext {
        task_id: claims.task_id,
        org_id: claims.org_id,
        active_team_id: claims.active_team_id,
        subject: claims.sub,
        role: claims.role,
        origin: claims.origin,
        session_id: claims.session_id,
    });
    next.run(req).await
}

fn sdk_tenant_context(claims: &SdkTokenClaims) -> Result<TenantContext, ServerError> {
    if let Some(org_id) = claims.org_id.as_deref() {
        let org_id = TenantId::new(org_id.to_string())
            .map_err(|err| ServerError::Forbidden(format!("SDK token tenant is invalid: {err}")))?;
        Ok(TenantContext::new(org_id))
    } else {
        Ok(TenantContext::default())
    }
}

/// Refuse an SDK token whose task has ended.
///
/// This is the *only* early revocation an SDK token has: the JWT's own `exp` is
/// [`DEFAULT_TOKEN_TTL_SECS`] — thirty days — away, so until the task reaches a
/// terminal status the credential is live regardless of whether the work it was
/// minted for finished seconds after it was issued. That makes
/// `POST /tasks/{id}/close` (see [`crate::handlers::tasks::close_task`]) the
/// counterpart of the mint route rather than a nicety: whoever opens a task must
/// end it, or the credential outlives the run by a month.
pub(crate) async fn ensure_task_not_terminal(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
) -> Result<(), ServerError> {
    let store = TaskStore::for_database(state.db.as_ref(), tenant_ctx);
    let Some(task) = store
        .get(&TaskId(task_id.to_string()))
        .await
        .map_err(|err| ServerError::Internal(format!("failed to look up SDK task: {err}")))?
    else {
        return Err(ServerError::Forbidden(
            "SDK token task scope does not exist".to_string(),
        ));
    };

    if crate::handlers::tasks::task_record_status_is_terminal(&task.status) {
        return Err(ServerError::Forbidden(
            "SDK token expired because task is terminal".to_string(),
        ));
    }

    Ok(())
}

async fn authorize_sdk_request(
    state: &AppState,
    tenant_ctx: &TenantContext,
    claims: &SdkTokenClaims,
    method: &Method,
    path: &str,
) -> Result<(), ServerError> {
    let Some(rest) = path.strip_prefix("/api/v1") else {
        return Err(sdk_forbidden());
    };

    if claims.origin.is_some() {
        refuse_outside_execution_scope(method, rest)?;
    }

    if let Some(verdict) = authorize_unscoped_sdk_path(method, rest) {
        return verdict;
    }

    if let Some((task_id, tail)) = parse_task_path(rest) {
        if task_id != claims.task_id {
            return Err(ServerError::Forbidden(
                "SDK token is scoped to a different task".to_string(),
            ));
        }
        return authorize_task_sdk_tail(method, tail);
    }

    if let Some((session_id, tail)) = parse_session_path(rest) {
        if !session_belongs_to_task(state, tenant_ctx, session_id, &claims.task_id).await? {
            return Err(ServerError::Forbidden(
                "SDK token cannot access a session from another task".to_string(),
            ));
        }
        return authorize_session_sdk_tail(method, tail);
    }

    Err(sdk_forbidden())
}

/// What a token issued to an operation's EXECUTION ([`SdkOrigin`]) may not do
/// that a token of the same role otherwise could (Graph-Workflows GW4,
/// `specs/Graph-Workflows.md` §"Workflow runs").
///
/// A registered workflow command or router acts within the run node it
/// executes. Its token reaches what that needs — reading the task, creating
/// and controlling operations, delivering wait events, starting and
/// cancelling workflow runs (each role-gated as for any token) — and every
/// operation or run it creates records its nested-workflow path
/// ([`crate::handlers::operations::caller_nesting`]). What it may NOT do is
/// put work into the task outside that path, or steer the work of others:
///
/// - spawn a sub-session (`POST /tasks/{id}/sub-sessions`) or branch one
///   (`POST /sessions/{id}/branch`) — a session it needs is a `session`
///   operation it creates (or a `session` node of a run it starts), which
///   records its path like any operation;
/// - replace the task graph (`PUT /tasks/{id}/graph`) or the loop state
///   (`PUT /tasks/{id}/loop-state`) — the Manager's plan, not a node's;
/// - change any session (`DELETE`, `pause`, `resume`, `stop`, `result`):
///   on a session it may only read.
///
/// Minting a token and creating a task are out of reach of every SDK token
/// already. Checked BEFORE the general allowlist, which never sees the
/// claims; everything this lets through is still held to that allowlist.
fn refuse_outside_execution_scope(method: &Method, rest: &str) -> Result<(), ServerError> {
    let refused = if let Some((_, tail)) = parse_task_path(rest) {
        matches!(
            (method, tail),
            (&Method::POST, "/sub-sessions") | (&Method::PUT, "/graph" | "/loop-state")
        )
    } else if parse_session_path(rest).is_some() {
        method != Method::GET
    } else {
        false
    };
    if refused {
        return Err(ServerError::Forbidden(format!(
            "a workflow command's execution token cannot {method} {rest}: it may create \
             operations and workflow runs, which inherit its nested-workflow path, but not \
             spawn, branch or change a session directly, or replace the task's graph or loop \
             state"
        )));
    }
    Ok(())
}

/// The SDK routes that carry no task id in their path, and the methods each
/// allows. `None` means `rest` is not one of them.
///
/// These three authorize on the token's validity alone — the middleware has
/// already checked the signature, the `sdk` scope, the tenant, and that the
/// token's task is not terminal. There is no path id to compare against,
/// because none of them read or write task state:
///
/// - `GET /sdk` reports capabilities.
/// - `POST /manager/notifications` reaches the operator's channels.
/// - `POST /ask` puts a question to a model. It is the one capability that
///   spends real money on the caller's behalf, which is why the absence of a
///   scope check here is written down rather than merely true; its exposure is
///   bounded per task by [`crate::ask_service::AskAccounting`] instead.
fn authorize_unscoped_sdk_path(method: &Method, rest: &str) -> Option<Result<(), ServerError>> {
    match rest {
        "/sdk" => Some(allow_method(method, &[Method::GET])),
        "/manager/notifications" => Some(allow_method(method, &[Method::POST])),
        "/ask" => Some(allow_method(method, &[Method::POST])),
        // An agent raises an approval request for an irreversible outward step
        // and waits on it (APR-AREQ1). The handlers scope an SDK caller to its
        // own task's requests.
        "/approval-requests" => Some(allow_method(method, &[Method::GET, Method::POST])),
        // An agent starts a first message from an agent mailbox to a new
        // address and reads or delivers its own (EML-AREQ2). The handlers scope
        // an SDK caller to its own task's requests. The organization's
        // suppression list is a person's and stays out of reach.
        "/email/outbound" => Some(allow_method(method, &[Method::POST])),
        // An agent lists the threads it owns and keeps their record: the
        // handlers show it only its own threads (EML-AREQ3).
        "/email/threads" => Some(allow_method(method, &[Method::GET])),
        _ => rest
            .strip_prefix("/approval-requests/")
            .map(|tail| authorize_approval_request_tail(method, tail))
            .or_else(|| {
                rest.strip_prefix("/email/outbound/")
                    .map(|tail| authorize_first_email_tail(method, tail))
            })
            .or_else(|| {
                rest.strip_prefix("/email/threads/")
                    .map(|tail| authorize_email_thread_tail(method, tail))
            }),
    }
}

/// The routes under `/email/threads/{id}` an SDK token reaches: reading the
/// thread and setting what was asked, its follow-up, recording a reply and
/// closing it. The id is one segment; the handlers show the agent only the
/// threads it owns.
fn authorize_email_thread_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    let mut segments = tail.split('/');
    let id = segments.next().unwrap_or_default();
    if id.is_empty() {
        return Err(sdk_forbidden());
    }
    match (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) {
        (None, ..) => allow_method(method, &[Method::GET, Method::PATCH]),
        (Some("follow-up"), None, ..) => allow_method(method, &[Method::PUT, Method::DELETE]),
        (Some("close"), None, ..) => allow_method(method, &[Method::POST]),
        (Some("replies"), Some(message), Some("record"), None) if !message.is_empty() => {
            allow_method(method, &[Method::POST])
        }
        _ => Err(sdk_forbidden()),
    }
}

/// The routes under `/email/outbound/{id}` an SDK token reaches: reading the
/// message and delivering it once approved. The id is one segment.
fn authorize_first_email_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    let (id, rest) = match tail.split_once('/') {
        Some((id, rest)) => (id, Some(rest)),
        None => (tail, None),
    };
    if id.is_empty() {
        return Err(sdk_forbidden());
    }
    match rest {
        None => allow_method(method, &[Method::GET]),
        Some("deliver") => allow_method(method, &[Method::POST]),
        Some(_) => Err(sdk_forbidden()),
    }
}

/// The routes under `/approval-requests/{id}` an SDK token reaches: reading and
/// withdrawing its own request, and `decision`, which no agent may use to
/// approve (APR-AREQ2). `decision` is reachable on purpose: the handler
/// refuses the agent's credential and audits the attempt on the request, which
/// a gateway refusal here could not.
fn authorize_approval_request_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    // Only `{id}`, `{id}/decision` and `{id}/withdraw`; the id is one segment.
    let (id, rest) = match tail.split_once('/') {
        Some((id, rest)) => (id, Some(rest)),
        None => (tail, None),
    };
    if id.is_empty() {
        return Err(sdk_forbidden());
    }
    match rest {
        None => allow_method(method, &[Method::GET]),
        Some("decision" | "withdraw") => allow_method(method, &[Method::POST]),
        // The agent's guarded actions on the request's prepared surface and the
        // verification of a confirmation page (APR-AREQ3). The surface's handle
        // and heartbeat (`surface`, `surface/heartbeat`) are a person's: the
        // handle is full control of the page, payment fields included.
        Some("surface/actions" | "surface/verify") => allow_method(method, &[Method::POST]),
        Some(_) => Err(sdk_forbidden()),
    }
}

fn authorize_task_sdk_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    match tail {
        "" => allow_method(method, &[Method::GET]),
        "/sessions" => allow_method(method, &[Method::GET]),
        // `POST /tasks/:id/sdk-token` MINTS an SDK token. It is the one task
        // route that must never be reachable with one.
        //
        // The path-id check above only proves the token names the same task the
        // path does; it says nothing about what the route then does. Minting is
        // different in kind: a credential handed back to the caller outlives the
        // request. If the allowlist ever grew an `/sdk-token` arm — even one
        // scoped to the token's own task — a compromised loop could refresh its
        // credential indefinitely past the point an operator revoked the task,
        // and any future relaxation of the path check (a wildcard, a
        // `starts_with`, an admin escape hatch) would turn directly into
        // task-to-task escalation. Only a caller holding real REST auth mints.
        //
        // Spelled out with its own refusal rather than left to the `_`
        // fallthrough so this is a reason a future author has to delete, not an
        // omission they can fill in.
        "/sdk-token" => Err(ServerError::Forbidden(
            "an SDK token cannot mint SDK tokens; minting requires REST authentication".to_string(),
        )),
        "/sub-sessions" => allow_method(method, &[Method::POST]),
        "/loop-state" => allow_method(method, &[Method::GET, Method::PUT]),
        // Both methods are allowed HERE; the `{manager, supervisor}` role gate
        // on `PUT` lives in `handlers::sdk::put_graph`, because this function
        // is given a method and a path tail and never sees the claims. Reading
        // the plan is deliberately open to any session in the task — a reviewer
        // learns what it is reviewing that way.
        "/graph" => allow_method(method, &[Method::GET, Method::PUT]),
        // READ ONLY, and this is the enforcement of "the ceiling is set at task
        // creation and there is NO SDK route that raises it"
        // (`Task-Orchestration-SDK.md` §"Spend budget", M17). Spend is an
        // infrastructure decision like the fleet or the model: a Manager that
        // wants more asks the user through `feedback.ask`, and the user issues
        // the increase outside the SDK.
        //
        // Spelled out with `GET` alone rather than left to the absence of a
        // write handler, because an absent route is a thing a later author adds
        // without noticing what it means; a method allowlist is a thing they
        // have to widen deliberately, and a test goes red when they do.
        "/budget" => allow_method(method, &[Method::GET]),
        // Durable operations (Graph-Workflows GW1). Methods are allowlisted
        // here; the `{manager, supervisor}` gate on create/cancel/resume lives
        // in `handlers::operations`, which sees the claims this function does
        // not. Reading, listing, waiting and events stay open to every session
        // of the task, as `readGraph` is.
        "/operations" => allow_method(method, &[Method::GET, Method::POST]),
        tail if tail.starts_with("/operations/") => authorize_operation_tail(method, tail),
        // GW2: the wait-event buffer. Delivery is role-gated in
        // `handlers::operations`; listing is open to every session of the task.
        "/wait-events" => allow_method(method, &[Method::GET, Method::POST]),
        // GW4: workflow-graph runs. Starting and cancelling are role-gated in
        // `handlers::workflow_runs`; reading, listing and waiting are open to
        // every session of the task.
        "/workflow-runs" => allow_method(method, &[Method::GET, Method::POST]),
        tail if tail.starts_with("/workflow-runs/") => authorize_workflow_run_tail(method, tail),
        "/milestones" => allow_method(method, &[Method::GET]),
        "/milestones/append" => allow_method(method, &[Method::POST]),
        tail if tail == "/context-files" || tail.starts_with("/context-files/") => allow_method(
            method,
            &[Method::GET, Method::PUT, Method::POST, Method::DELETE],
        ),
        tail if tail == "/feedback" || tail.starts_with("/feedback/") => allow_method(
            method,
            &[Method::GET, Method::POST, Method::PUT, Method::DELETE],
        ),
        "/memory/search" => allow_method(method, &[Method::POST]),
        tail if tail.starts_with("/memory/") => {
            allow_method(method, &[Method::GET, Method::PUT, Method::POST])
        }
        _ => Err(sdk_forbidden()),
    }
}

/// `/operations/{operationId}[/action]`. The id itself is validated by the
/// handler (an id that is not one `operation_id` could produce is a `404`, and
/// is never used to build a storage path); here only the shape and the method
/// are checked, so `/operations/x/y/z` cannot reach anything.
fn authorize_operation_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    let rest = tail.strip_prefix("/operations/").unwrap_or_default();
    let (id, action) = split_first_segment(rest);
    if id.is_empty() {
        return Err(sdk_forbidden());
    }
    match action {
        "" | "/wait" | "/events" => allow_method(method, &[Method::GET]),
        "/cancel" | "/resume" | "/reconcile" => allow_method(method, &[Method::POST]),
        _ => Err(sdk_forbidden()),
    }
}

/// `/workflow-runs/{runId}[/action]`, checked like
/// [`authorize_operation_tail`]: the shape and the method here, the id by the
/// handler (an id `workflow_run_id` could not produce is a `404`).
fn authorize_workflow_run_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    let rest = tail.strip_prefix("/workflow-runs/").unwrap_or_default();
    let (id, action) = split_first_segment(rest);
    if id.is_empty() {
        return Err(sdk_forbidden());
    }
    match action {
        "" | "/wait" => allow_method(method, &[Method::GET]),
        "/cancel" => allow_method(method, &[Method::POST]),
        _ => Err(sdk_forbidden()),
    }
}

fn authorize_session_sdk_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    match tail {
        // `readSession` is the durable counterpart to `subscribeEvents`.
        // Keep it task-scoped through `session_belongs_to_task` above.
        "" => allow_method(method, &[Method::GET, Method::DELETE]),
        "/events" => allow_method(method, &[Method::GET]),
        // `submitResult` is NOT role-gated: it writes only the calling session's
        // own record. What bounds it here is the check above — the session must
        // belong to the token's task; the handler also refuses a token whose
        // session claim names another session. See `handlers::sdk::submit_result`.
        "/result" => allow_method(method, &[Method::POST]),
        "/pause" | "/resume" | "/stop" => allow_method(method, &[Method::POST]),
        "/branch" => allow_method(method, &[Method::POST]),
        // The session's own effective capability policy (APR-AREQ11), for
        // the agent and the Connector Tool Gateway acting for it; the handler
        // also refuses a token minted for another session of the task.
        "/capability-policy" => allow_method(method, &[Method::GET]),
        _ => Err(sdk_forbidden()),
    }
}

/// Whether `session_id` is a session of `task_id` in `tenant_ctx`'s tenant:
/// the list is read through the tenant, so a session another tenant owns is
/// never found.
pub(crate) async fn session_belongs_to_task(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    task_id: &str,
) -> Result<bool, ServerError> {
    let sessions = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery {
                status: None,
                agent: None,
                project_id: None,
                org_id: None,
                task_id: Some(task_id.to_string()),
                ..FilterQuery::default()
            },
            tenant_ctx.org_id().as_ref(),
            false,
        )
        .await
        .map_err(|err| ServerError::Internal(format!("failed to list SDK task sessions: {err}")))?;
    Ok(sessions.iter().any(|session| session.id == session_id))
}

fn allow_method(method: &Method, allowed: &[Method]) -> Result<(), ServerError> {
    if allowed.iter().any(|candidate| candidate == method) {
        Ok(())
    } else {
        Err(sdk_forbidden())
    }
}

fn sdk_forbidden() -> ServerError {
    ServerError::Forbidden("SDK token is not authorized for this REST endpoint".to_string())
}

fn parse_task_path(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.strip_prefix("/tasks/")?;
    let (task_id, tail) = split_first_segment(rest);
    Some((task_id, tail))
}

fn parse_session_path(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.strip_prefix("/sessions/")?;
    let (session_id, tail) = split_first_segment(rest);
    Some((session_id, tail))
}

fn split_first_segment(value: &str) -> (&str, &str) {
    match value.find('/') {
        Some(idx) => (&value[..idx], &value[idx..]),
        None => (value, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    #[serial_test::parallel(env)]
    fn manager_sdk_environment_only_injects_sdk_vars() {
        let issuer = SdkTokenIssuer::with_secret(b"test-secret-for-sdk".to_vec());
        let env =
            manager_sdk_environment(&issuer, "task-1", "http://127.0.0.1:1/api/v1").expect("env");

        let keys = env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>();
        assert_eq!(keys, vec!["AH_SDK_TOKEN", "AH_SDK_BASE_URL"]);
        assert_eq!(env[1].1, "http://127.0.0.1:1/api/v1");

        let claims = issuer.validate(&env[0].1).expect("valid token");
        assert_eq!(claims.scope, "sdk");
        assert_eq!(claims.task_id, "task-1");
        assert_eq!(claims.role, "manager");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_path_parser_keeps_tail() {
        assert_eq!(
            parse_task_path("/tasks/t-1/memory/decisions.md"),
            Some(("t-1", "/memory/decisions.md"))
        );
        assert_eq!(parse_task_path("/tasks/t-1"), Some(("t-1", "")));
        assert_eq!(parse_task_path("/sessions/s-1"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_path_parser_keeps_tail() {
        assert_eq!(
            parse_session_path("/sessions/s-1/events"),
            Some(("s-1", "/events"))
        );
        assert_eq!(parse_session_path("/sessions/s-1"), Some(("s-1", "")));
        assert_eq!(parse_session_path("/tasks/t-1"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_resource_read_is_allowed_without_widening_session_mutations() {
        assert!(authorize_session_sdk_tail(&Method::GET, "").is_ok());
        assert!(authorize_session_sdk_tail(&Method::DELETE, "").is_ok());
        for method in [Method::POST, Method::PUT, Method::PATCH] {
            assert!(
                authorize_session_sdk_tail(&method, "").is_err(),
                "unexpected mutation method allowed for session resource: {method}"
            );
        }
    }

    /// Task-Completion-Criteria.md TCC-AREQ9: the routes that accept
    /// completion criteria, `POST /api/v1/tasks` and `POST /api/v1/sessions`,
    /// are not reachable from inside a sandbox. There the server is reached
    /// only through the session listener, which admits a session token on
    /// none of them and an SDK token only on its allow-list, which names
    /// neither.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tcc_no_token_from_inside_a_sandbox_reaches_task_or_session_creation() {
        for rest in ["/tasks", "/sessions", "/tasks/", "/sessions/"] {
            assert!(
                authorize_unscoped_sdk_path(&Method::POST, rest).is_none(),
                "{rest}"
            );
            assert!(
                parse_task_path(rest).is_none_or(|(id, _)| id.is_empty()),
                "{rest} is not a task's own path"
            );
            assert!(
                parse_session_path(rest).is_none_or(|(id, _)| id.is_empty()),
                "{rest} is not a session's own path"
            );
            let path = format!("/api/v1{rest}");
            assert!(
                !crate::data_auth::session_token_route(&Method::POST, &path),
                "a session token is admitted on POST {path}"
            );
        }
    }

    // `/ask` is the third unscoped SDK route. It must be reachable with POST
    // and nothing else, and it must NOT be mistaken for a task or session
    // path — a token scoped to task A may ask a question just as a token
    // scoped to task B may, because an ask touches neither one's state.
    #[test]
    #[serial_test::parallel(env)]
    fn unscoped_ask_route_allows_post_only() {
        assert!(authorize_unscoped_sdk_path(&Method::POST, "/ask").expect("known route").is_ok());
        for denied in [Method::GET, Method::PUT, Method::DELETE, Method::PATCH] {
            let err = authorize_unscoped_sdk_path(&denied, "/ask")
                .expect("known route")
                .expect_err("only POST may ask");
            assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
        }

        // The other two unscoped routes keep their own single method.
        assert!(authorize_unscoped_sdk_path(&Method::GET, "/sdk").expect("known").is_ok());
        assert!(authorize_unscoped_sdk_path(&Method::POST, "/sdk").expect("known").is_err());

        // An unknown path falls through to the scoped matchers rather than
        // being silently allowed by this table.
        assert!(authorize_unscoped_sdk_path(&Method::POST, "/asking").is_none());
        assert!(authorize_unscoped_sdk_path(&Method::POST, "/tasks/t-1/sub-sessions").is_none());
        assert!(parse_task_path("/ask").is_none());
        assert!(parse_session_path("/ask").is_none());
    }

    // An agent starts a first email, reads it and delivers it once approved
    // (EML-AREQ2); the suppression list is a person's.
    #[test]
    #[serial_test::parallel(env)]
    fn first_email_routes_are_the_agents_but_not_the_suppression_list() {
        let allowed = |method: Method, rest: &str| {
            authorize_unscoped_sdk_path(&method, rest).is_some_and(|result| result.is_ok())
        };
        assert!(allowed(Method::POST, "/email/outbound"));
        assert!(!allowed(Method::GET, "/email/outbound"));
        assert!(allowed(Method::GET, "/email/outbound/7"));
        assert!(!allowed(Method::DELETE, "/email/outbound/7"));
        assert!(allowed(Method::POST, "/email/outbound/7/deliver"));
        assert!(!allowed(Method::GET, "/email/outbound/7/deliver"));
        assert!(!allowed(Method::POST, "/email/outbound/"));
        // The thread record: an agent reads and keeps its own threads.
        assert!(allowed(Method::GET, "/email/threads"));
        assert!(!allowed(Method::POST, "/email/threads"));
        assert!(allowed(Method::GET, "/email/threads/t1@acme.test"));
        assert!(allowed(Method::PATCH, "/email/threads/t1@acme.test"));
        assert!(!allowed(Method::DELETE, "/email/threads/t1@acme.test"));
        assert!(allowed(Method::PUT, "/email/threads/t1/follow-up"));
        assert!(allowed(Method::DELETE, "/email/threads/t1/follow-up"));
        assert!(!allowed(Method::GET, "/email/threads/t1/follow-up"));
        assert!(allowed(Method::POST, "/email/threads/t1/close"));
        assert!(allowed(
            Method::POST,
            "/email/threads/t1/replies/m1@x.test/record"
        ));
        assert!(!allowed(Method::POST, "/email/threads/t1/replies//record"));
        assert!(!allowed(
            Method::POST,
            "/email/threads/t1/replies/m1/record/x"
        ));
        assert!(!allowed(Method::GET, "/email/threads/"));
        assert!(!allowed(Method::POST, "/email/threads/t1/other"));
        assert!(!allowed(Method::POST, "/email/outbound/7/other"));
        assert!(!allowed(Method::GET, "/email/suppressions"));
        assert!(!allowed(
            Method::DELETE,
            "/email/suppressions/dealer@example.test"
        ));
    }

    // An agent raises an approval request, reads its own and withdraws it
    // (APR-AREQ1). It reaches `decision` too, but only so that the handler can
    // refuse the attempt and audit it (APR-AREQ2); capabilities are a
    // person's to grant and stay out of reach.
    #[test]
    #[serial_test::parallel(env)]
    fn approval_request_routes_are_the_agents_to_raise_and_read() {
        let allowed = |method: Method, rest: &str| {
            authorize_unscoped_sdk_path(&method, rest).expect("known route").is_ok()
        };
        assert!(allowed(Method::POST, "/approval-requests"));
        assert!(allowed(Method::GET, "/approval-requests"));
        assert!(!allowed(Method::DELETE, "/approval-requests"));
        assert!(allowed(Method::GET, "/approval-requests/7"));
        assert!(!allowed(Method::POST, "/approval-requests/7"));
        assert!(allowed(Method::POST, "/approval-requests/7/withdraw"));
        assert!(!allowed(Method::GET, "/approval-requests/7/withdraw"));
        assert!(allowed(Method::POST, "/approval-requests/7/decision"));
        assert!(!allowed(Method::PUT, "/approval-requests/7/decision"));
        assert!(!allowed(Method::POST, "/approval-requests/"));
        assert!(!allowed(Method::POST, "/approval-requests/7/other"));
        // The agent's guarded surface actions, but never the person's handle.
        assert!(allowed(
            Method::POST,
            "/approval-requests/7/surface/actions"
        ));
        assert!(allowed(Method::POST, "/approval-requests/7/surface/verify"));
        assert!(!allowed(
            Method::GET,
            "/approval-requests/7/surface/actions"
        ));
        assert!(!allowed(Method::GET, "/approval-requests/7/surface"));
        assert!(!allowed(Method::POST, "/approval-requests/7/surface"));
        assert!(!allowed(
            Method::POST,
            "/approval-requests/7/surface/heartbeat"
        ));
        // Capability policy and grants are a person's.
        for path in [
            "/capability-policy",
            "/capability-policy/workspace",
            "/capability-grants",
            "/capability-grants/7/revoke",
        ] {
            assert!(
                authorize_unscoped_sdk_path(&Method::POST, path).is_none(),
                "{path}"
            );
        }
    }

    // The mint route is the credential factory. An SDK token reaching it — even
    // one naming the very task in the path — could refresh itself past a
    // revocation, and any future loosening of the path-id comparison would
    // become task-to-task privilege escalation. It must be refused for every
    // method, and the refusal must not depend on the `_` fallthrough.
    #[test]
    #[serial_test::parallel(env)]
    fn an_sdk_token_can_never_reach_the_mint_route() {
        for method in [
            Method::POST,
            Method::GET,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
        ] {
            let err = authorize_task_sdk_tail(&method, "/sdk-token")
                .expect_err("an SDK token must never mint an SDK token");
            assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
        }

        // And it is not an unscoped route either: no path shape lets a token
        // skip the task comparison on the way to minting.
        assert!(authorize_unscoped_sdk_path(&Method::POST, "/tasks/t-1/sdk-token").is_none());
        assert_eq!(
            parse_task_path("/tasks/t-1/sdk-token"),
            Some(("t-1", "/sdk-token"))
        );
    }

    // `POST /tasks/{id}/close` ends a task, and ending a task is what revokes
    // every SDK token scoped to it. A loop holding such a token must not be able
    // to reach it: a prompt-injected implementer could otherwise close the task
    // it was launched to work on, cutting off the supervisor's own credential
    // and abandoning the work while the run still reports success. Only the
    // process that owns the run — which holds real REST auth — closes.
    #[test]
    #[serial_test::parallel(env)]
    fn an_sdk_token_can_never_close_its_own_task() {
        for method in [
            Method::POST,
            Method::GET,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
        ] {
            let err = authorize_task_sdk_tail(&method, "/close")
                .expect_err("an SDK token must never close its task");
            assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
        }
        // Nor by any path shape that would skip the task-id comparison.
        assert!(authorize_unscoped_sdk_path(&Method::POST, "/tasks/t-1/close").is_none());
    }

    // M17: the budget is readable and NOT writable. A Manager that could raise
    // its own ceiling has no ceiling — "ask the user for more" is the whole
    // mechanism, and it only exists while every write verb is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn the_spend_ceiling_is_readable_and_never_writable() {
        assert!(authorize_task_sdk_tail(&Method::GET, "/budget").is_ok());
        for denied in [
            Method::PUT,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::HEAD,
        ] {
            let err = authorize_task_sdk_tail(&denied, "/budget")
                .expect_err("no SDK method may raise the spend ceiling");
            assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
        }
        // Nor by a path shape that would skip the task-id comparison.
        assert!(authorize_unscoped_sdk_path(&Method::PUT, "/tasks/t-1/budget").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn operation_routes_allow_exactly_their_methods() {
        let id = "/operations/op_0123456789abcdef0123456789abcdef";
        assert!(authorize_task_sdk_tail(&Method::POST, "/operations").is_ok());
        assert!(authorize_task_sdk_tail(&Method::GET, "/operations").is_ok());
        assert!(authorize_task_sdk_tail(&Method::DELETE, "/operations").is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, id).is_ok());
        assert!(authorize_task_sdk_tail(&Method::PUT, id).is_err());
        for action in ["/wait", "/events"] {
            assert!(authorize_task_sdk_tail(&Method::GET, &format!("{id}{action}")).is_ok());
            assert!(authorize_task_sdk_tail(&Method::POST, &format!("{id}{action}")).is_err());
        }
        for action in ["/cancel", "/resume", "/reconcile"] {
            assert!(authorize_task_sdk_tail(&Method::POST, &format!("{id}{action}")).is_ok());
            assert!(authorize_task_sdk_tail(&Method::GET, &format!("{id}{action}")).is_err());
        }
        assert!(authorize_task_sdk_tail(&Method::POST, "/wait-events").is_ok());
        assert!(authorize_task_sdk_tail(&Method::GET, "/wait-events").is_ok());
        assert!(authorize_task_sdk_tail(&Method::DELETE, "/wait-events").is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, "/wait-events/evt-1").is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, &format!("{id}/wait/more")).is_err());
        assert!(authorize_task_sdk_tail(&Method::POST, &format!("{id}/delete")).is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, "/operations/").is_err());
        // GW4 workflow runs: the collection, one run, its wait and cancel;
        // nothing else.
        let run = "/workflow-runs/run_0123456789abcdef0123456789abcdef";
        assert!(authorize_task_sdk_tail(&Method::POST, "/workflow-runs").is_ok());
        assert!(authorize_task_sdk_tail(&Method::GET, "/workflow-runs").is_ok());
        assert!(authorize_task_sdk_tail(&Method::DELETE, "/workflow-runs").is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, run).is_ok());
        assert!(authorize_task_sdk_tail(&Method::POST, run).is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, &format!("{run}/wait")).is_ok());
        assert!(authorize_task_sdk_tail(&Method::POST, &format!("{run}/cancel")).is_ok());
        assert!(authorize_task_sdk_tail(&Method::GET, &format!("{run}/cancel")).is_err());
        assert!(authorize_task_sdk_tail(&Method::POST, &format!("{run}/resume")).is_err());
        assert!(authorize_task_sdk_tail(&Method::GET, "/workflow-runs/").is_err());
    }

    /// Graph-Workflows GW4: an execution's token creates operations and runs
    /// (which inherit its nested-workflow path) and reads everything a token
    /// of its role reads, but creates, changes or replaces no session, graph
    /// or loop state — so nothing it starts escapes its path.
    #[test]
    #[serial_test::parallel(env)]
    fn an_execution_token_creates_only_what_inherits_its_path() {
        let run = "/tasks/t-1/workflow-runs/run_0123456789abcdef0123456789abcdef";
        let operation = "/tasks/t-1/operations/op_0123456789abcdef0123456789abcdef";
        for (method, rest) in [
            (Method::POST, "/tasks/t-1/operations".to_string()),
            (Method::GET, "/tasks/t-1/operations".to_string()),
            (Method::POST, format!("{operation}/cancel")),
            (Method::POST, format!("{operation}/resume")),
            (Method::POST, "/tasks/t-1/wait-events".to_string()),
            (Method::POST, "/tasks/t-1/workflow-runs".to_string()),
            (Method::POST, format!("{run}/cancel")),
            (Method::GET, run.to_string()),
            (Method::GET, "/tasks/t-1".to_string()),
            (Method::GET, "/tasks/t-1/sessions".to_string()),
            (Method::GET, "/tasks/t-1/graph".to_string()),
            (Method::GET, "/tasks/t-1/loop-state".to_string()),
            (Method::GET, "/sessions/s-1".to_string()),
            (Method::GET, "/sessions/s-1/events".to_string()),
            (Method::GET, "/sdk".to_string()),
        ] {
            assert!(
                refuse_outside_execution_scope(&method, &rest).is_ok(),
                "{method} {rest}"
            );
        }
        for (method, rest) in [
            (Method::POST, "/tasks/t-1/sub-sessions"),
            (Method::PUT, "/tasks/t-1/graph"),
            (Method::PUT, "/tasks/t-1/loop-state"),
            (Method::POST, "/sessions/s-1/branch"),
            (Method::POST, "/sessions/s-1/result"),
            (Method::POST, "/sessions/s-1/pause"),
            (Method::POST, "/sessions/s-1/resume"),
            (Method::POST, "/sessions/s-1/stop"),
            (Method::DELETE, "/sessions/s-1"),
        ] {
            let err = refuse_outside_execution_scope(&method, rest)
                .expect_err(&format!("{method} {rest} is refused to an execution token"));
            assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wrong_method_is_forbidden() {
        assert!(authorize_task_sdk_tail(&Method::PUT, "/loop-state").is_ok());
        let err = authorize_task_sdk_tail(&Method::PATCH, "/loop-state").unwrap_err();
        assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
    }

    /// A token minted by one process of a deployment verifies on every other
    /// process of it, and after a restart, when they share the configured key;
    /// a process with a key of its own verifies only its own tokens. The key
    /// never renders.
    #[test]
    #[serial_test::parallel(env)]
    fn a_shared_key_verifies_tokens_across_processes() {
        let key = SdkTokenKey::decode(&"5a".repeat(32)).expect("a 32-byte hex key decodes");
        let minting = SdkTokenIssuer::for_deployment(Some(&key));
        let token = minting.mint_manager_token_for_tenant("task-1", Some("org-1")).expect("mint");
        // Another replica, or the same one after a restart: a fresh issuer
        // from the same configuration.
        let other_replica = SdkTokenIssuer::for_deployment(Some(&key));
        let claims = other_replica.validate(&token).expect("another replica verifies");
        assert_eq!(claims.task_id, "task-1");
        assert_eq!(claims.org_id.as_deref(), Some("org-1"));
        // The same key, expiring sooner, still verifies.
        assert!(minting.expiring_in(std::time::Duration::from_secs(60)).validate(&token).is_ok());

        let unshared = SdkTokenIssuer::for_deployment(None);
        assert!(
            unshared.validate(&token).is_err(),
            "a process without the deployment key must not verify its tokens"
        );
        let other_key = SdkTokenKey::from_bytes(&[1u8; 32]).expect("key");
        assert!(SdkTokenIssuer::from_key(&other_key).validate(&token).is_err());

        assert!(SdkTokenKey::decode(&"5a".repeat(31)).is_none());
        assert!(SdkTokenKey::from_bytes(&[0u8; 31]).is_none());
        assert_eq!(format!("{key:?}"), "SdkTokenKey([REDACTED])");
    }

    // Regression: `SdkTokenIssuer` used to derive `Debug`, which formatted the
    // wrapped `Arc<Vec<u8>>` HMAC signing key as its raw bytes. Anyone who
    // reads the key can forge manager-scoped SDK tokens for any task, so a
    // `debug!("issuer={issuer:?}")` in the middleware, a panic backtrace, or
    // an error-chain rendering would compromise the whole SDK auth model.
    // The manual `Debug` impl must redact the key while keeping the
    // non-secret TTL visible.
    #[test]
    #[serial_test::parallel(env)]
    fn debug_redacts_hmac_signing_secret() {
        let secret: Vec<u8> = b"attack-hmac-signing-key-should-not-leak".to_vec();
        let secret_needle = std::str::from_utf8(&secret).expect("attack secret is ascii");
        // Also assert the raw-byte-array shape (`[97, 116, ...]`) that
        // `Vec<u8>` Debug would produce is absent, catching a future author
        // who reintroduces `#[derive(Debug)]` on the struct.
        let byte_needle = format!("{}", secret[0] as i32);

        let issuer = SdkTokenIssuer::with_secret(secret.clone());

        for rendering in [format!("{issuer:?}"), format!("{issuer:#?}")] {
            assert!(
                !rendering.contains(secret_needle),
                "SdkTokenIssuer Debug leaked HMAC secret (ascii form): {rendering}"
            );
            // The first byte of `secret` is ASCII 'a' == 97 decimal. If the
            // derived Debug were reintroduced, the vector would render as
            // `[97, ...]`, so the presence of that leading token proves a
            // raw-bytes leak. We accept the marker only inside `ttl_secs`
            // rendering by looking for the byte-array `[` prefix directly.
            assert!(
                !rendering.contains(&format!("[{byte_needle}")),
                "SdkTokenIssuer Debug leaked HMAC secret (byte form): {rendering}"
            );
            assert!(
                rendering.contains("[REDACTED]"),
                "SdkTokenIssuer Debug must carry a redaction marker: {rendering}"
            );
            assert!(
                rendering.contains("ttl_secs"),
                "ttl_secs must stay visible for diagnostics: {rendering}"
            );
        }

        // The issuer must still mint and validate tokens after redaction —
        // i.e. the manual Debug did not alter behaviour, only representation.
        let token = issuer.mint_manager_token("task-debug").expect("mint token");
        let claims = issuer.validate(&token).expect("validate token");
        assert_eq!(claims.task_id, "task-debug");
    }
}
