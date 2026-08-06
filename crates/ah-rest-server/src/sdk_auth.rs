// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-scoped credentials for the manager-facing TaskOrchestrationSDK.
//!
//! SDK credentials use the raw HTTP scheme specified in
//! `specs/Public/Task-Orchestration-SDK.md`: `Authorization:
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
}

/// In-process signer/verifier for Manager SDK tokens.
#[derive(Clone)]
pub struct SdkTokenIssuer {
    secret: Arc<Vec<u8>>,
    ttl_secs: i64,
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
        }
    }

    /// Create an issuer with a deterministic secret. Intended for tests.
    pub fn with_secret(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: Arc::new(secret.into()),
            ttl_secs: DEFAULT_TOKEN_TTL_SECS,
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
        let exp = chrono::Utc::now().timestamp() + self.ttl_secs;
        let claims = SdkTokenClaims {
            sub: format!("manager:{task_id}"),
            exp: exp as usize,
            scope: SDK_SCOPE.to_string(),
            task_id: task_id.to_string(),
            org_id: org_id.map(str::to_string),
            active_team_id: active_team_id.map(str::to_string),
            role: "manager".to_string(),
        };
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

/// Resolve the SDK base URL to inject into manager/loop-driver processes.
pub fn sdk_base_url_for_state(state: &AppState) -> Option<String> {
    let port = state
        .server_port
        .or_else(|| std::env::var("AH_SERVER_PORT").ok().and_then(|s| s.parse().ok()))
        .or_else(|| {
            let port = state.config.bind_addr.port();
            (port != 0).then_some(port)
        })?;
    Some(format!("http://127.0.0.1:{port}/api/v1"))
}

/// Middleware that constrains `Authorization: AhSdkToken ...` requests.
pub async fn sdk_auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(auth) = req.headers().get(header::AUTHORIZATION).and_then(|value| value.to_str().ok())
    else {
        return next.run(req).await;
    };

    let Some(token) = auth.strip_prefix("AhSdkToken ") else {
        return next.run(req).await;
    };

    let claims = match state.sdk_tokens.validate(token.trim()) {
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

async fn ensure_task_not_terminal(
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

    if matches!(
        task.status.as_str(),
        "completed" | "failed" | "cancelled" | "stopped" | "merged"
    ) {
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

    if rest == "/sdk" {
        return allow_method(method, &[Method::GET]);
    }

    if rest == "/manager/notifications" {
        return allow_method(method, &[Method::POST]);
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

fn authorize_task_sdk_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    match tail {
        "" => allow_method(method, &[Method::GET]),
        "/sessions" => allow_method(method, &[Method::GET]),
        "/sub-sessions" => allow_method(method, &[Method::POST]),
        "/loop-state" => allow_method(method, &[Method::GET, Method::PUT]),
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

fn authorize_session_sdk_tail(method: &Method, tail: &str) -> Result<(), ServerError> {
    match tail {
        "/events" => allow_method(method, &[Method::GET]),
        "/pause" | "/resume" | "/stop" => allow_method(method, &[Method::POST]),
        "/branch" => allow_method(method, &[Method::POST]),
        "" => allow_method(method, &[Method::DELETE]),
        _ => Err(sdk_forbidden()),
    }
}

async fn session_belongs_to_task(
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
    fn task_path_parser_keeps_tail() {
        assert_eq!(
            parse_task_path("/tasks/t-1/memory/decisions.md"),
            Some(("t-1", "/memory/decisions.md"))
        );
        assert_eq!(parse_task_path("/tasks/t-1"), Some(("t-1", "")));
        assert_eq!(parse_task_path("/sessions/s-1"), None);
    }

    #[test]
    fn session_path_parser_keeps_tail() {
        assert_eq!(
            parse_session_path("/sessions/s-1/events"),
            Some(("s-1", "/events"))
        );
        assert_eq!(parse_session_path("/sessions/s-1"), Some(("s-1", "")));
        assert_eq!(parse_session_path("/tasks/t-1"), None);
    }

    #[test]
    fn wrong_method_is_forbidden() {
        assert!(authorize_task_sdk_tail(&Method::PUT, "/loop-state").is_ok());
        let err = authorize_task_sdk_tail(&Method::PATCH, "/loop-state").unwrap_err();
        assert_eq!(err.into_response().status(), StatusCode::FORBIDDEN);
    }

    // Regression: `SdkTokenIssuer` used to derive `Debug`, which formatted the
    // wrapped `Arc<Vec<u8>>` HMAC signing key as its raw bytes. Anyone who
    // reads the key can forge manager-scoped SDK tokens for any task, so a
    // `debug!("issuer={issuer:?}")` in the middleware, a panic backtrace, or
    // an error-chain rendering would compromise the whole SDK auth model.
    // The manual `Debug` impl must redact the key while keeping the
    // non-secret TTL visible.
    #[test]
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
