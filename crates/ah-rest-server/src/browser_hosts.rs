// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's browser, run by the daemon outside the session's sandbox
//! (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox").
//!
//! Inside an agent session `ah browser` does not start Electron: Chromium's
//! own sandbox cannot start inside a Seatbelt-confined process, and a host
//! inside the session's sandbox would serve a remote view the session
//! controls. It sends its script here instead, over the token-only session
//! listener with the session's capability token, and the daemon runs it in a
//! browser host it starts itself, an unsandboxed `ah browser` that owns the
//! profile, enforces its site modes and the script sandbox, and raises the
//! script's handoffs with the real remote view.
//!
//! | Route                                   | What                                                      |
//! | --------------------------------------- | --------------------------------------------------------- |
//! | `POST /browser-runs`                    | Run a script on the session's instance of a profile (NDJSON stream) |
//! | `POST /browser-instances`               | Start the session's durable instance of a profile         |
//! | `GET /browser-instances`                | The session's instances                                   |
//! | `DELETE /browser-instances/{profile}`   | Stop the session's instance of a profile                  |
//!
//! **Which profiles a session may drive.** A browser profile is a data
//! source, `browser-profile:<name>`
//! (`ah_config_types::data_sources::BROWSER_PROFILE_KIND`), governed exactly
//! as the other sources of `specs/Sensitive-Data-Sources.md` § "Session
//! availability": the user's or organization's configuration must offer it
//! to agents (`[data-sources."browser-profile:<name>"] agent-access =
//! "granted"`) and the session's launch must grant it (its `data-sources`,
//! `--data-source browser-profile:<name>`), which puts it in the session's
//! capability token. Every route that names a profile checks both, at the
//! time of the call ([`may_drive`]); a refusal is `403` and audited
//! (`browser_profile_refused`). Nothing is offered or granted by default.
//!
//! The implementation lives in the embedding daemon
//! ([`SessionBrowserHosts`], installed as `AppState::browser_hosts`); these
//! handlers authenticate, authorize and stream.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::browser_handoffs::session_of;
use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_config_types::data_sources::{BROWSER_PROFILE_KIND, DataSourceName};
use ah_local_db::TenantContext;

/// The largest run request (the script and its options) the route accepts.
pub const MAX_RUN_REQUEST_BYTES: usize = 4 * 1024 * 1024;
/// The longest run a session may ask for: the person's turn of a handoff is
/// inside it, so it is long, but bounded.
pub const MAX_RUN_TIMEOUT_MS: u64 = 24 * 60 * 60 * 1000;
/// How often a run's stream says it is still running, so neither side's
/// idle timeouts end a run that waits for a person.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);

/// The session a call is made for, from its capability token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserHostCaller {
    pub session_id: String,
    pub org_id: String,
}

/// A viewport, `WxH` in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserViewportSize {
    pub width: u32,
    pub height: u32,
}

/// Body of `POST /api/v1/browser-runs`: what the session's `ah browser`
/// would have run on its own instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRunRequest {
    /// The profile to drive; the session must be granted it.
    pub profile: String,
    /// The prepared script (the convenience commands' scripts are built by
    /// the caller, as outside a session).
    pub script: String,
    /// The run's bound, the person's turn included.
    pub timeout_ms: u64,
    /// `--new`: start a durable instance for this run and keep it.
    #[serde(default)]
    pub keep: bool,
    /// Show the window on the daemon's desktop (decided at creation).
    #[serde(default)]
    pub headed: bool,
    #[serde(default)]
    pub viewport: Option<BrowserViewportSize>,
    /// `network --include-body`.
    #[serde(default)]
    pub include_body: bool,
    /// The command has no `--url`: it acts on the kept page, which only a
    /// durable instance has.
    #[serde(default)]
    pub acts_on_current_page: bool,
}

/// Body of `POST /api/v1/browser-instances`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserInstanceRequest {
    pub profile: String,
    #[serde(default)]
    pub headed: bool,
    #[serde(default)]
    pub viewport: Option<BrowserViewportSize>,
    /// `0` disables idle reaping; absent: the default.
    #[serde(default)]
    pub idle_timeout_secs: Option<u64>,
}

/// Why the daemon's browser host refused or failed a call.
#[derive(Debug, Clone, thiserror::Error)]
pub enum BrowserHostError {
    /// The request is malformed (`400`).
    #[error("{0}")]
    Invalid(String),
    /// Nothing of this session matches (`404`).
    #[error("{0}")]
    NotFound(String),
    /// The profile is in use by another instance (`409`).
    #[error("{0}")]
    Conflict(String),
    /// The session already has as many browser calls running as the daemon
    /// allows it (`429`).
    #[error("{0}")]
    Busy(String),
    /// The host could not be started (`503`).
    #[error("{0}")]
    Unavailable(String),
    /// Anything else (`500`).
    #[error("{0}")]
    Failed(String),
}

impl From<BrowserHostError> for ServerError {
    fn from(error: BrowserHostError) -> Self {
        match error {
            BrowserHostError::Invalid(message) => ServerError::BadRequest(message),
            BrowserHostError::NotFound(message) => ServerError::NotFound(message),
            BrowserHostError::Conflict(message) => ServerError::Conflict(message),
            BrowserHostError::Busy(message) => ServerError::TooManyRequests(message),
            BrowserHostError::Unavailable(message) => ServerError::ServiceUnavailable(message),
            BrowserHostError::Failed(message) => ServerError::Internal(message),
        }
    }
}

impl BrowserHostError {
    /// The code a run's stream reports it under.
    fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "INVALID_ARGUMENT",
            Self::NotFound(_) => "PROFILE_NOT_READY",
            Self::Conflict(_) => "PROFILE_BUSY",
            Self::Busy(_) => "TOO_MANY_RUNS",
            Self::Unavailable(_) => "HOST_UNAVAILABLE",
            Self::Failed(_) => "INTERNAL",
        }
    }
}

/// The daemon's browser hosts for agent sessions. Every call is already
/// authenticated and authorized for `caller` and the profile it names; the
/// implementation keeps one session's instances apart from every other's.
#[async_trait]
pub trait SessionBrowserHosts: Send + Sync {
    /// Run `request.script` on the session's instance of `request.profile`,
    /// creating it when needed, and answer what `ah browser`'s own run
    /// produced (`{ instance_id, instance_created, warnings, execution }`).
    /// `cancel` fires when the session's connection goes away: the run is
    /// then stopped, and an open handoff withdrawn.
    async fn run(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserRunRequest,
        cancel: CancellationToken,
    ) -> Result<Value, BrowserHostError>;

    /// Start the session's durable instance of `request.profile` and answer
    /// its record.
    async fn create_instance(
        &self,
        caller: &BrowserHostCaller,
        request: BrowserInstanceRequest,
    ) -> Result<Value, BrowserHostError>;

    /// The session's instances.
    async fn list_instances(&self, caller: &BrowserHostCaller) -> Result<Value, BrowserHostError>;

    /// Stop the session's instance of `profile`.
    async fn kill_instance(
        &self,
        caller: &BrowserHostCaller,
        profile: &str,
    ) -> Result<Value, BrowserHostError>;
}

/// The data source that grants driving `profile`.
pub fn profile_source(profile: &str) -> String {
    format!("{BROWSER_PROFILE_KIND}:{profile}")
}

/// Whether a session whose token lists `sources` may drive `profile` now:
/// the name is a profile name, the configuration offers the profile to
/// agents, and the session's launch granted it (module docs).
pub fn may_drive(state: &AppState, sources: &[String], profile: &str) -> bool {
    let source = profile_source(profile);
    DataSourceName::parse(&source).is_ok_and(|name| name.is_browser_profile())
        && sources.contains(&source)
        && state.data_access.policy().offers_to_agents(&source)
}

/// The caller of a session browser route, after checking that it may drive
/// `profile` (when one is named). A refusal is audited.
fn authorize(
    state: &AppState,
    tenant: &TenantContext,
    principal: Option<axum::Extension<DataPrincipal>>,
    profile: Option<&str>,
) -> Result<(BrowserHostCaller, Arc<dyn SessionBrowserHosts>), ServerError> {
    let (session_id, sources) = session_of(principal)?;
    if let Some(profile) = profile {
        if !may_drive(state, &sources, profile) {
            tracing::warn!(
                target: "ah_audit",
                event = "browser_profile_refused",
                session_id = %session_id,
                profile = %profile,
                "refused a session a browser profile it is not granted"
            );
            return Err(ServerError::Forbidden(format!(
                "this session may not drive browser profile {profile:?}: the configuration must \
                 offer `{source}` to agents and the session's launch must grant it \
                 (--data-source {source})",
                source = profile_source(profile)
            )));
        }
    }
    let hosts = state.browser_hosts.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "this daemon runs no browser hosts for sessions".to_string(),
        )
    })?;
    Ok((
        BrowserHostCaller {
            session_id,
            org_id: tenant.org_id().as_str().to_string(),
        },
        hosts,
    ))
}

/// Cancels the run when the response stream is dropped (the session's
/// connection closed), and lets the run end the stream when it is done.
struct RunStream {
    lines: tokio::sync::mpsc::Receiver<Vec<u8>>,
    _cancel_on_drop: tokio_util::sync::DropGuard,
}

impl futures::Stream for RunStream {
    type Item = Result<Vec<u8>, std::io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.lines.poll_recv(cx).map(|line| line.map(Ok))
    }
}

fn ndjson_line(value: &Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    line.push(b'\n');
    line
}

/// `POST /api/v1/browser-runs`: an NDJSON stream of `{"keepalive":true}`
/// lines while the run lasts, then one `{"result": …}` or
/// `{"error": {"code", "message"}}` line.
pub async fn run(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Json(request): Json<BrowserRunRequest>,
) -> Result<Response, ServerError> {
    let (caller, hosts) = authorize(&state, &tenant, principal, Some(&request.profile))?;
    if request.timeout_ms == 0 || request.timeout_ms > MAX_RUN_TIMEOUT_MS {
        return Err(ServerError::BadRequest(format!(
            "timeout_ms must be from 1 to {MAX_RUN_TIMEOUT_MS}"
        )));
    }
    let cancel = CancellationToken::new();
    let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    let run_cancel = cancel.clone();
    tokio::spawn(async move {
        let mut work = Box::pin(hosts.run(&caller, request, run_cancel.clone()));
        let mut keepalive = tokio::time::interval(KEEPALIVE_INTERVAL);
        keepalive.tick().await;
        let outcome = loop {
            tokio::select! {
                outcome = &mut work => break outcome,
                _ = keepalive.tick() => {
                    if tx.send(ndjson_line(&json!({ "keepalive": true }))).await.is_err() {
                        // The session went away; `run_cancel` already fired
                        // through the dropped stream. Let the run wind down.
                        break work.await;
                    }
                }
            }
        };
        let line = match outcome {
            Ok(result) => json!({ "result": result }),
            Err(error) => {
                json!({ "error": { "code": error.code(), "message": error.to_string() } })
            }
        };
        let _ = tx.send(ndjson_line(&line)).await;
    });
    let stream = RunStream {
        lines: rx,
        _cancel_on_drop: cancel.drop_guard(),
    };
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

/// `POST /api/v1/browser-instances`.
pub async fn create_instance(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Json(request): Json<BrowserInstanceRequest>,
) -> Result<Response, ServerError> {
    let (caller, hosts) = authorize(&state, &tenant, principal, Some(&request.profile))?;
    let created = hosts.create_instance(&caller, request).await?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

/// `GET /api/v1/browser-instances`.
pub async fn list_instances(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
) -> Result<Json<Value>, ServerError> {
    let (caller, hosts) = authorize(&state, &tenant, principal, None)?;
    Ok(Json(hosts.list_instances(&caller).await?))
}

/// `DELETE /api/v1/browser-instances/{profile}`.
pub async fn kill_instance(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Path(profile): Path<String>,
) -> Result<Json<Value>, ServerError> {
    let (caller, hosts) = authorize(&state, &tenant, principal, Some(&profile))?;
    Ok(Json(hosts.kill_instance(&caller, &profile).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_source_is_a_browser_profile_data_source() {
        assert_eq!(profile_source("acme"), "browser-profile:acme");
        assert!(
            DataSourceName::parse(&profile_source("acme")).is_ok_and(|n| n.is_browser_profile())
        );
        assert!(DataSourceName::parse(&profile_source("../etc")).is_err());
    }

    #[test]
    fn run_requests_refuse_unknown_fields() {
        let parsed: Result<BrowserRunRequest, _> = serde_json::from_value(json!({
            "profile": "acme", "script": "return 1", "timeout_ms": 1000,
            "visual_handoff_url": "http://127.0.0.1:1/handoff/x"
        }));
        assert!(parsed.is_err(), "a run names no view URL of its own");
    }
}
