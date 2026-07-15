// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Default REST-backed [`LoginRequestGateway`] (Interactive-Login-Requests M1).
//!
//! Raises a durable `LoginRequest` against the local daemon's REST resource (the
//! M0 endpoints under `/api/v1/login-requests`) and blocks durably on it by
//! long-polling the request status until it reaches a terminal state. This is
//! the task-less `ah ask` durable wait — the direct analog of the former
//! `awaitLogin` poll loop, but on a durable resource rather than a private
//! browser window's lifetime.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use serde_json::json;

use ah_rest_api_contract::{CreateLoginResponse, LoginRequest as LoginRequestRecord, LoginStatus};

use super::{LoginRequestGateway, LoginWaitOutcome, RaiseLoginRequest};

/// How long to sleep between status polls while blocking on a login request.
fn poll_interval() -> Duration {
    Duration::from_millis(
        std::env::var("AH_LOGIN_REQUEST_POLL_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2000),
    )
}

/// The REST-backed durable-login gateway. Talks to the local daemon's
/// login-request resource over HTTP (JSON), reusing the M0 endpoints.
pub struct RestLoginRequestGateway {
    base_url: String,
    client: reqwest::Client,
}

impl RestLoginRequestGateway {
    /// Build a gateway against `base_url` (e.g. the discovered local daemon REST
    /// base URL), which must be an absolute `http(s)://host:port` prefix.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl LoginRequestGateway for RestLoginRequestGateway {
    async fn raise(&self, request: RaiseLoginRequest) -> Result<String> {
        let url = format!("{}/api/v1/login-requests", self.base_url);
        let body = json!({
            "provider": request.service.to_string(),
            "taskId": request.task_id,
            "sessionId": request.session_id,
            "profilePath": request.profile_path.to_string_lossy(),
        });
        let response = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("POST {url} to raise login request"))?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            bail!("raising login request failed ({status}): {text}");
        }
        let created: CreateLoginResponse =
            response.json().await.context("decoding login-request create response")?;
        Ok(created.id)
    }

    async fn wait_for_completion(&self, request_id: &str) -> Result<LoginWaitOutcome> {
        let url = format!("{}/api/v1/login-requests/{request_id}", self.base_url);
        let interval = poll_interval();
        loop {
            let response = self
                .client
                .get(&url)
                .send()
                .await
                .with_context(|| format!("GET {url} to poll login request status"))?;
            if !response.status().is_success() {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                bail!("polling login request {request_id} failed ({status}): {text}");
            }
            let record: LoginRequestRecord =
                response.json().await.context("decoding login-request status response")?;
            match record.status {
                LoginStatus::Pending => {
                    tokio::time::sleep(interval).await;
                }
                LoginStatus::Completed => return Ok(LoginWaitOutcome::Completed),
                LoginStatus::Withdrawn => return Ok(LoginWaitOutcome::Withdrawn),
                LoginStatus::Expired => return Ok(LoginWaitOutcome::Expired),
            }
        }
    }
}

/// Discover the local daemon REST base URL and build a [`RestLoginRequestGateway`]
/// against it. Returns an error when no local daemon endpoint is discoverable.
pub fn discover_rest_login_gateway() -> Result<RestLoginRequestGateway> {
    let base_url = crate::rest_cli::discover_local_daemon_rest_base_url()
        .map_err(|e| anyhow!("could not discover local daemon REST endpoint for login: {e}"))?;
    Ok(RestLoginRequestGateway::new(base_url))
}
