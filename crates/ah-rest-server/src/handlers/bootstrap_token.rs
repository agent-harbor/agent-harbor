// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/auth/bootstrap-token/redeem`: the first-boot owner claim of a
//! self-hosted OSS hub (`specs/One-Click-Cloud-Launchers.md` § "CLI & WebUI
//! Redemption").
//!
//! The caller presents the single-use bootstrap token that `ah server
//! bootstrap-token` printed on the appliance. In one transaction
//! ([`crate::bootstrap_token::BootstrapState::redeem`]) the hub mints the
//! owner's durable API key, persists only its SHA-256 verifier, and destroys
//! the token. The response is the only time the key exists in plaintext
//! outside the caller: it carries the key, an HS256 session for it (the same
//! pair `POST /api/v1/auth/api-key/session` mints), and the fleet gateway
//! address the workstation enrolls against.
//!
//! The route authenticates its own caller (the token) and is tenant-exempt, so
//! it is the one request an unclaimed hub accepts without a credential. Status
//! codes: `200` success, `401` wrong or malformed token, `404` the hub has no
//! bootstrap state (not a bootstrap-token hub, or `--init` never ran), `410`
//! already redeemed, `503` no session signing key.
//!
//! The session is minted *before* the token is consumed. A hub that cannot
//! sign sessions therefore answers 503 and leaves the token redeemable,
//! instead of burning the operator's one chance and returning a key the
//! client cannot exchange.

use axum::{
    Json,
    extract::State,
    http::{HeaderValue, StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::bootstrap_token::RedeemError;
use crate::handlers::api_key_session::{SessionTokenResponse, error, mint_session, signing_secret};
use crate::state::AppState;

/// Route of the redemption (also the tenant-exempt path).
pub const REDEEM_PATH: &str = "/api/v1/auth/bootstrap-token/redeem";

/// Request body of the redemption.
#[derive(Debug, Clone, Deserialize)]
pub struct RedeemRequest {
    /// The full token as printed, including an optional `_fp_<sha256>` pin.
    pub bootstrap_token: String,
    /// Human-readable name of the workstation redeeming (audit metadata only).
    #[serde(default)]
    pub device_name: Option<String>,
}

/// Success body: the session of `POST /api/v1/auth/api-key/session`, plus the
/// durable key and the fleet gateway.
#[derive(Debug, Serialize)]
pub struct RedeemResponse {
    /// The owner's durable API key (`ahk_...`). Shown exactly once.
    pub api_key: String,
    #[serde(flatten)]
    pub session: SessionTokenResponse,
    /// The QUIC fleet gateway executors dial, when the hub advertises one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fleet_url: Option<String>,
}

/// `POST /api/v1/auth/bootstrap-token/redeem`.
pub async fn redeem(State(state): State<AppState>, Json(request): Json<RedeemRequest>) -> Response {
    let Some(bootstrap) = state.config.bootstrap_state.clone() else {
        return error(
            StatusCode::NOT_FOUND,
            "bootstrap_token_unavailable",
            "this server does not use a bootstrap token",
        );
    };

    let jwt_secret = match signing_secret(&state) {
        Ok(secret) => secret,
        Err(response) => return *response,
    };
    // The deployment owner: the principal single-user self-enrollment anchors
    // ownership to, so the session and the executors it enrolls agree.
    let subject = crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID;
    let session = match mint_session(&state, &jwt_secret, subject, None) {
        Ok(session) => session,
        Err(response) => return *response,
    };

    // The state does file I/O and fsyncs; keep it off the async workers.
    let token = request.bootstrap_token;
    let outcome = tokio::task::spawn_blocking(move || bootstrap.redeem(&token)).await;
    let key = match outcome {
        Ok(Ok(key)) => key,
        Ok(Err(RedeemError::Invalid)) => {
            return error(
                StatusCode::UNAUTHORIZED,
                "invalid_bootstrap_token",
                "the bootstrap token was not recognized",
            );
        }
        Ok(Err(RedeemError::Gone)) => {
            return error(
                StatusCode::GONE,
                "bootstrap_token_redeemed",
                "the bootstrap token has already been redeemed; sign in with the owner's API key",
            );
        }
        Ok(Err(RedeemError::NotInitialized)) => {
            return error(
                StatusCode::NOT_FOUND,
                "bootstrap_token_unavailable",
                "this server has no pending bootstrap token",
            );
        }
        Ok(Err(RedeemError::Storage(storage))) => {
            // The operator needs the cause; the caller only needs to know it
            // can retry (the token is still redeemable after a storage error).
            tracing::error!(error = %storage, "bootstrap token redemption failed to persist");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "bootstrap_storage_failed",
                "the server could not record the redemption; the token was not consumed",
            );
        }
        Err(join_error) => {
            tracing::error!(error = %join_error, "bootstrap token redemption task failed");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "bootstrap_storage_failed",
                "the server could not record the redemption",
            );
        }
    };

    tracing::info!(
        target: "ah_audit",
        event = "bootstrap_token_redeemed",
        device_name = request.device_name.as_deref().unwrap_or("<unset>"),
        "the hub's bootstrap token was redeemed and the owner API key minted"
    );

    let body = RedeemResponse {
        api_key: key.expose().to_string(),
        session,
        fleet_url: state.config.platform.executor_gateway_url.clone(),
    };
    let mut response = (StatusCode::OK, Json(body)).into_response();
    // The body carries a credential; no intermediary may keep it.
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
