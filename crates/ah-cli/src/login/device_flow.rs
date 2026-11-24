// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OAuth 2.0 Device Authorization Grant (RFC 8628) **client** for `ah login`.
//!
//! This is the headless / SSH-safe acquisition mode and the default for
//! `ah login` (design §"Device flow (default) — headless/SSH safe"). It drives
//! the platform endpoints added in M2 Pass A:
//!
//! - `POST /api/v1/auth/device/code`  — request a `device_code` + `user_code`.
//! - `POST /api/v1/auth/device/token` — poll until the user approves.
//!
//! ## Why this lives in `ah-cli` and not `ah-rest-client`
//!
//! `ah-rest-client` is deliberately a *minimal* transport crate meant to be
//! reusable by third parties without dragging in product concerns (see its
//! crate docs). The device-grant *loop* — printing the verification URL/user
//! code for a human, sleeping for the server-mandated `interval`, honouring
//! `slow_down`/`authorization_pending`/`expired_token`/`access_denied` — is CLI
//! orchestration, not generic transport. We therefore keep the loop here and
//! reuse `ah-rest-client`'s generic `post_json` for the raw HTTP, rather than
//! teaching the shared client about this one grant. The wire types below are
//! local mirrors of the platform's request/response shapes
//! (`device_auth_handlers.rs`).
//!
//! Reference: RFC 8628 <https://www.rfc-editor.org/rfc/rfc8628>.

use std::time::Duration;

use ah_rest_client::{AuthConfig, RestClient};
use anyhow::{Result, bail};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

/// Path of the device-code request endpoint.
pub const DEVICE_CODE_PATH: &str = "/api/v1/auth/device/code";
/// Path of the device-token polling endpoint.
pub const DEVICE_TOKEN_PATH: &str = "/api/v1/auth/device/token";

/// Request body for `POST /api/v1/auth/device/code` (camelCase; matches the
/// platform's `DeviceCodeRequest`).
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCodeRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

/// Response body for `POST /api/v1/auth/device/code` (RFC 8628 §3.2).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: i64,
    pub interval: i64,
}

/// Request body for `POST /api/v1/auth/device/token` (snake_case; matches the
/// platform's `DeviceTokenRequest`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct DeviceTokenRequest {
    pub device_code: String,
}

/// Success body for the token endpoint (the standard `ah-auth` token pair).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DeviceTokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    /// The user the login runs as (an OSS hub's user login,
    /// `specs/Hub-User-Login.md` HUL-AREQ3).
    #[serde(default)]
    pub user_id: Option<String>,
    /// The login's id on an OSS hub (HUL-AREQ3).
    #[serde(default)]
    pub login_id: Option<String>,
}

/// The RFC 8628 §3.5 error body returned with HTTP 400 while polling.
#[derive(Debug, Clone, Deserialize)]
struct DeviceTokenErrorBody {
    error: String,
    #[serde(default)]
    #[allow(dead_code)]
    error_description: Option<String>,
}

/// Outcome of a single poll of the token endpoint.
#[derive(Debug)]
enum PollOutcome {
    /// Tokens issued — flow complete.
    Tokens(DeviceTokenResponse),
    /// Keep waiting (RFC 8628 `authorization_pending`).
    Pending,
    /// Keep waiting but increase the polling interval (RFC 8628 `slow_down`).
    SlowDown,
}

/// A sink the device flow uses to surface progress to the user. The default
/// implementation prints to stdout; tests pass a no-op so output stays clean.
pub trait DeviceFlowReporter {
    /// Called once with the verification URL + user code the human must use.
    fn prompt(&self, resp: &DeviceCodeResponse);
}

/// Default reporter: print GitHub-style instructions to stdout.
pub struct StdoutReporter {
    /// When `true`, emit nothing (the caller will render JSON instead).
    pub quiet: bool,
}

impl DeviceFlowReporter for StdoutReporter {
    fn prompt(&self, resp: &DeviceCodeResponse) {
        if self.quiet {
            return;
        }
        // Logging-Guidelines exempt CLI commands whose purpose is stdout.
        #[allow(clippy::disallowed_methods)]
        {
            println!("To finish signing in, open this URL on any device:");
            println!("    {}", resp.verification_uri);
            println!("and enter the code: {}", resp.user_code);
            if let Some(complete) = &resp.verification_uri_complete {
                println!("(or open the pre-filled link: {complete})");
            }
            println!("Waiting for approval...");
        }
    }
}

/// Drive the device-authorization grant against `base_url` to completion.
///
/// Returns the issued [`DeviceTokenResponse`] once the user approves. The
/// `sleep` closure is injected so tests can poll without real wall-clock delays
/// while production uses `tokio::time::sleep`.
pub async fn run_device_flow<R, S, F>(
    base_url: &str,
    device_name: Option<String>,
    reporter: &R,
    sleep: S,
) -> Result<DeviceTokenResponse>
where
    R: DeviceFlowReporter,
    S: FnMut(Duration) -> F,
    F: std::future::Future<Output = ()>,
{
    // Unauthenticated client for the public device endpoints.
    run_device_flow_as(
        base_url,
        AuthConfig::default(),
        device_name,
        reporter,
        sleep,
    )
    .await
}

/// [`run_device_flow`] with the code requested under `auth`: an OSS hub
/// accepts `POST /api/v1/auth/device/code` only from a device credential, so
/// it can show the approver which enrolled machine asks
/// (`specs/Hub-User-Login.md` HUL-AREQ3). The token poll carries no
/// credential: the device code is it (RFC 8628 §3.4).
pub async fn run_device_flow_as<R, S, F>(
    base_url: &str,
    auth: AuthConfig,
    device_name: Option<String>,
    reporter: &R,
    mut sleep: S,
) -> Result<DeviceTokenResponse>
where
    R: DeviceFlowReporter,
    S: FnMut(Duration) -> F,
    F: std::future::Future<Output = ()>,
{
    let client = RestClient::from_url(base_url, auth)?;

    let code: DeviceCodeResponse =
        client.post_json(DEVICE_CODE_PATH, &DeviceCodeRequest { device_name }).await?;

    reporter.prompt(&code);

    // RFC 8628 §3.5: never poll faster than `interval`; bump on `slow_down`.
    let mut interval = Duration::from_secs(code.interval.max(1) as u64);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(code.expires_in.max(1) as u64);

    loop {
        if tokio::time::Instant::now() >= deadline {
            bail!("device authorization expired before approval (expired_token)");
        }
        sleep(interval).await;

        match poll_once(&client, &code.device_code).await? {
            PollOutcome::Tokens(tokens) => return Ok(tokens),
            PollOutcome::Pending => {}
            PollOutcome::SlowDown => {
                // RFC 8628 §3.5: add 5s to the interval on each slow_down.
                interval += Duration::from_secs(5);
            }
        }
    }
}

/// Issue a single token-endpoint poll and classify the result per RFC 8628.
async fn poll_once(client: &RestClient, device_code: &str) -> Result<PollOutcome> {
    // We need the status + raw body to distinguish the polling states, so we go
    // through the lower-level `post_json_raw` helper rather than the typed one.
    let (status, body) = post_json_raw(
        client,
        DEVICE_TOKEN_PATH,
        &DeviceTokenRequest {
            device_code: device_code.to_string(),
        },
    )
    .await?;

    if status.is_success() {
        let tokens: DeviceTokenResponse = serde_json::from_slice(&body).map_err(|e| {
            anyhow::anyhow!("device/token returned an undecodable success body: {e}")
        })?;
        return Ok(PollOutcome::Tokens(tokens));
    }

    // Non-2xx: RFC 8628 polling states arrive as HTTP 400 with `{ "error": .. }`.
    let parsed: Option<DeviceTokenErrorBody> = serde_json::from_slice(&body).ok();
    let error_code = parsed.as_ref().and_then(|b| super::safe_oauth_error_code(&b.error));
    match error_code {
        Some("authorization_pending") => Ok(PollOutcome::Pending),
        Some("slow_down") => Ok(PollOutcome::SlowDown),
        Some("access_denied") => {
            bail!("device authorization was denied by the user (access_denied)")
        }
        Some("expired_token") => {
            bail!("device authorization expired before approval (expired_token)")
        }
        Some("invalid_grant") => bail!("device authorization is no longer valid (invalid_grant)"),
        Some(other) => bail!("device/token error: {other}"),
        None => bail!(
            "device/token failed with HTTP {status}: {}",
            super::oauth_error_summary(&body)
        ),
    }
}

/// POST JSON and return the raw status + body bytes. `ah-rest-client`'s typed
/// helpers eat the status on error, but the device flow must inspect the
/// machine-readable `error` code, so we issue the request directly via reqwest
/// using the client's resolved base URL.
pub(crate) async fn post_json_raw<B: Serialize>(
    client: &RestClient,
    path: &str,
    body: &B,
) -> Result<(StatusCode, Vec<u8>)> {
    let url = client.base_url().join(path)?;
    // Trusts the CA the server's catalog entry names (`ca_cert_file`).
    let http = ah_rest_client::trust::client_builder(client.base_url().as_str()).build()?;
    let resp = http.post(url).json(body).send().await?;
    let status = resp.status();
    let bytes = resp.bytes().await?.to_vec();
    Ok((status, bytes))
}

/// Refresh request body for `POST /api/v1/auth/refresh` (camelCase).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshRequest {
    pub refresh_token: String,
}

/// Refresh response body for `POST /api/v1/auth/refresh` (camelCase).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshResponse {
    pub access_token: String,
    pub refresh_token: String,
}

/// Path of the token-refresh endpoint.
pub const REFRESH_PATH: &str = "/api/v1/auth/refresh";

/// Exchange a refresh token for a fresh access/refresh pair.
pub async fn refresh_tokens(base_url: &str, refresh_token: &str) -> Result<RefreshResponse> {
    let client = RestClient::from_url(base_url, AuthConfig::default())?;
    let resp: RefreshResponse = client
        .post_json(
            REFRESH_PATH,
            &RefreshRequest {
                refresh_token: refresh_token.to_string(),
            },
        )
        .await?;
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, response::IntoResponse, routing::post};
    use tokio::{net::TcpListener, task::JoinHandle};

    async fn start_bad_device_token_server() -> (String, JoinHandle<()>) {
        async fn bad_device_token() -> impl IntoResponse {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "device poll failed: device_code=dev-secret access_token=sk-device-leaked refresh_token=rt-device-leaked",
            )
        }

        let app = Router::new().route(DEVICE_TOKEN_PATH, post(bad_device_token));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base_url, handle)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn device_token_error_redacts_unparseable_response_body() {
        let (base_url, handle) = start_bad_device_token_server().await;
        let client = RestClient::from_url(&base_url, AuthConfig::default()).unwrap();

        let err = poll_once(&client, "dev-secret")
            .await
            .expect_err("device-token poll should fail");
        let rendered = err.to_string();

        handle.abort();
        let _ = handle.await;

        assert!(rendered.contains("device/token failed with HTTP 500 Internal Server Error"));
        assert!(!rendered.contains("dev-secret"));
        assert!(!rendered.contains("sk-device-leaked"));
        assert!(!rendered.contains("rt-device-leaked"));
    }
}
