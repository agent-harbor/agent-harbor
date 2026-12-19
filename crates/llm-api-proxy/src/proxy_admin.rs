// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The admin surface of `llm-api-proxy proxy` (`specs/Remote-LLM-Proxy.md`
//! § Observability: the admin surface): the inner-state document of `GET
//! /status` ([`ProxyStatus`]), its Prometheus exposition at `GET /metrics`
//! ([`render_metrics`]), the public liveness answer at `GET /health`, and the
//! layer that keeps an admin token away from the session endpoints
//! ([`refuse_admin_tokens`]).
//!
//! The routes are answered on the proxy's own port and, with
//! `--admin-listen`, on a separate one that serves nothing else
//! ([`admin_router`]). Who may read them is [`crate::admin::AdminAuth`]'s
//! decision; a session API key (`/prepare-session`) is never an admin
//! credential.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tokio::sync::RwLock;

use crate::admin::{
    AdminAuth, AdminRefusal, METRICS_PATH, MetricKind, PROMETHEUS_CONTENT_TYPE, PrometheusText,
    STATUS_PATH, WELL_KNOWN_HEALTH, WELL_KNOWN_METRICS, WELL_KNOWN_STATUS, flag,
};
use crate::metrics::MetricsSnapshot;
use crate::proxy::LlmApiProxy;
use crate::remote::observability::{TrafficStatus, render_traffic};

/// The proxy as the HTTP handlers share it.
pub type SharedProxy = Arc<RwLock<LlmApiProxy>>;

/// The most body bytes [`refuse_admin_tokens`] reads of a `/prepare-session`
/// request to look for an admin token in its `api_key`.
const MAX_PREPARE_SESSION_BODY: usize = 16 * 1024 * 1024;

/// The whole `proxy` status document.
#[derive(Debug, Clone, Serialize)]
pub struct ProxyStatus {
    /// Always `proxy`.
    pub service: &'static str,
    /// When the document was taken (Unix ms).
    pub generated_at_ms: i64,
    /// The request counters ([`MetricsSnapshot`]).
    pub metrics: MetricsSnapshot,
    /// The local inference backends (`--backends`).
    pub backends: Vec<BackendStatus>,
    /// Prepared sessions.
    pub sessions: ProxySessionsStatus,
}

/// One local inference backend.
#[derive(Debug, Clone, Serialize)]
pub struct BackendStatus {
    /// Its configured name.
    pub name: String,
    /// Its base URL, without user information or query.
    pub url: String,
    /// Whether its last health probe succeeded.
    pub healthy: bool,
    /// Healthy and its circuit breaker admits requests.
    pub available: bool,
    /// `closed`, `open` or `half_open`.
    pub circuit_state: String,
    /// Requests in flight to it.
    pub active_requests: usize,
    /// The models it serves.
    pub models: Vec<String>,
}

/// Prepared sessions.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ProxySessionsStatus {
    /// Sessions `/prepare-session` prepared and the proxy still holds.
    pub prepared: usize,
}

/// `url` without user information, query or fragment (a backend URL could
/// carry a credential in either).
fn redacted_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string().trim_end_matches('/').to_string()
        }
        Err(_) => "<unparsable>".to_string(),
    }
}

impl ProxyStatus {
    /// Take the document now.
    pub async fn collect(proxy: &LlmApiProxy) -> crate::Result<Self> {
        let metrics = proxy.metrics().snapshot().await?;
        let backends = proxy
            .local_backends()
            .iter()
            .map(|backend| BackendStatus {
                name: backend.name.clone(),
                url: redacted_url(&backend.url),
                healthy: backend.is_healthy(),
                available: backend.is_available(),
                circuit_state: backend.circuit_breaker().state().to_string(),
                active_requests: backend.active_requests(),
                models: backend.models(),
            })
            .collect();
        Ok(Self {
            service: "proxy",
            generated_at_ms: chrono::Utc::now().timestamp_millis(),
            metrics,
            backends,
            sessions: ProxySessionsStatus {
                prepared: proxy.prepared_session_count().await,
            },
        })
    }
}

/// The Prometheus exposition of `status`.
pub fn render_metrics(status: &ProxyStatus) -> String {
    let metrics = &status.metrics;
    let mut text = PrometheusText::new();
    render_traffic(
        &mut text,
        &TrafficStatus {
            requests_total: metrics.total_requests,
            requests_succeeded: metrics.successful_requests,
            requests_failed: metrics.failed_requests,
            active_requests: metrics.active_requests as u64,
            request_duration_ms_total: metrics.total_response_time_ms,
            credential_wait_ms_total: metrics.total_credential_wait_ms,
            rate_limit_wait_ms_total: metrics.total_rate_limit_wait_ms,
        },
    );
    text.single(
        "prompt_tokens_total",
        MetricKind::Counter,
        "Prompt tokens of the completed requests.",
        metrics.total_prompt_tokens as f64,
    );
    text.single(
        "completion_tokens_total",
        MetricKind::Counter,
        "Completion tokens of the completed requests.",
        metrics.total_completion_tokens as f64,
    );
    text.single(
        "prepared_sessions",
        MetricKind::Gauge,
        "Sessions prepared through /prepare-session and still held.",
        status.sessions.prepared as f64,
    );
    let backend = |name: &str| vec![("backend", name.to_string())];
    text.family(
        "backend_healthy",
        MetricKind::Gauge,
        "1 when the local backend's last health probe succeeded.",
        status.backends.iter().map(|b| (backend(&b.name), flag(b.healthy))),
    );
    text.family(
        "backend_circuit_open",
        MetricKind::Gauge,
        "1 while the local backend's circuit breaker is open (half-open counts as not open).",
        status
            .backends
            .iter()
            .map(|b| (backend(&b.name), flag(b.circuit_state == "open"))),
    );
    text.family(
        "backend_active_requests",
        MetricKind::Gauge,
        "Requests in flight to the local backend.",
        status.backends.iter().map(|b| (backend(&b.name), b.active_requests as f64)),
    );
    text.finish()
}

/// The JSON response of an admin refusal.
fn refusal_response(refusal: &AdminRefusal) -> Response {
    let mut response = (
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::FORBIDDEN),
        [(header::CONTENT_TYPE, "application/json")],
        refusal.body(),
    )
        .into_response();
    if let Some(challenge) = refusal
        .www_authenticate
        .as_deref()
        .and_then(|value| HeaderValue::from_str(value).ok())
    {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, challenge);
    }
    response
}

/// The `(name, value)` pairs of `headers` that are valid UTF-8.
fn header_pairs(headers: &HeaderMap) -> Vec<(&str, &str)> {
    headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str(), value)))
        .collect()
}

/// What the admin handlers share.
#[derive(Clone)]
struct AdminState {
    proxy: SharedProxy,
    auth: Arc<AdminAuth>,
}

/// Which admin document a handler answers.
#[derive(Debug, Clone, Copy)]
enum Document {
    Status,
    Metrics,
}

async fn admin_document(state: AdminState, headers: HeaderMap, document: Document) -> Response {
    let access = state.auth.check(header_pairs(&headers));
    if let Some(refusal) = access.refusal() {
        tracing::info!(code = refusal.code, ?document, "refused an admin request");
        return refusal_response(&refusal);
    }
    let status = {
        let proxy = state.proxy.read().await;
        ProxyStatus::collect(&proxy).await
    };
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            tracing::warn!(%error, "cannot take the admin status");
            return (StatusCode::INTERNAL_SERVER_ERROR, "status unavailable").into_response();
        }
    };
    match document {
        Document::Metrics => (
            [(header::CONTENT_TYPE, PROMETHEUS_CONTENT_TYPE)],
            render_metrics(&status),
        )
            .into_response(),
        Document::Status => axum::Json(status).into_response(),
    }
}

/// The public liveness answer, with the proxy's client authentication
/// (`"device-token"` or `"none"`, RLP-AREQ10) so a launcher knows whether to
/// present a device token.
async fn health(client_authentication: &'static str) -> Response {
    axum::Json(serde_json::json!({
        "status": "ok",
        "service": "proxy",
        "client_authentication": client_authentication,
    }))
    .into_response()
}

/// The admin routes: `/health` (public) and `/status` and `/metrics` (as
/// `auth` decides), each also under `/.well-known/agent-harbor/`. Merge it
/// into the proxy's router *after* [`refuse_admin_tokens`] was layered on
/// the session routes, or serve it alone on an `--admin-listen` socket.
/// `client_authentication` is what `/health` reports.
pub fn admin_router(
    proxy: SharedProxy,
    auth: Arc<AdminAuth>,
    client_authentication: &'static str,
) -> axum::Router {
    use axum::routing::get;
    let state = AdminState { proxy, auth };
    let document = |document: Document| {
        let state = state.clone();
        get(move |headers: HeaderMap| admin_document(state.clone(), headers, document))
    };
    axum::Router::new()
        .route(
            crate::admin::HEALTH_PATH,
            get(move || health(client_authentication)),
        )
        .route(
            WELL_KNOWN_HEALTH,
            get(move || health(client_authentication)),
        )
        .route(STATUS_PATH, document(Document::Status))
        .route(WELL_KNOWN_STATUS, document(Document::Status))
        .route(METRICS_PATH, document(Document::Metrics))
        .route(WELL_KNOWN_METRICS, document(Document::Metrics))
}

/// Layer over the session routes: a request whose credential headers
/// (`Authorization`, `Proxy-Authorization`, `x-api-key`) carry an admin
/// token, or a `/prepare-session` whose `api_key` is one, is refused `403`
/// before any handler (an admin token never prepares or carries a session).
pub async fn refuse_admin_tokens(
    State(auth): State<Arc<AdminAuth>>,
    request: Request,
    next: Next,
) -> Response {
    let refused = || {
        tracing::warn!("refused an admin token presented to a session endpoint");
        refusal_response(&AdminRefusal::admin_token_on_session_endpoint())
    };
    if auth.headers_carry_admin_token(header_pairs(request.headers())) {
        return refused();
    }
    if !auth.is_enabled() || request.uri().path() != "/prepare-session" {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_PREPARE_SESSION_BODY).await {
        Ok(bytes) => bytes,
        Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response(),
    };
    let api_key = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|body| body.get("api_key").and_then(|key| key.as_str().map(str::to_string)));
    if api_key.is_some_and(|key| auth.is_admin_token(&key)) {
        return refused();
    }
    next.run(Request::from_parts(parts, Body::from(bytes))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_urls_lose_their_credentials() {
        assert_eq!(
            redacted_url("http://user:secret@gpu-1:8000/v1?key=k#frag"),
            "http://gpu-1:8000/v1"
        );
        assert_eq!(redacted_url("not a url"), "<unparsable>");
    }

    #[test]
    fn the_exposition_carries_the_request_and_backend_families() {
        let status = ProxyStatus {
            service: "proxy",
            generated_at_ms: 0,
            metrics: MetricsSnapshot {
                // Two more started than completed (in flight).
                total_requests: 7,
                successful_requests: 4,
                failed_requests: 1,
                average_response_time_ms: 10.0,
                total_response_time_ms: 50,
                total_prompt_tokens: 7,
                total_completion_tokens: 8,
                active_requests: 2,
                total_credential_wait_ms: 3,
                total_rate_limit_wait_ms: 4,
            },
            backends: vec![BackendStatus {
                name: "gpu-1".to_string(),
                url: "http://gpu-1:8000".to_string(),
                healthy: true,
                available: false,
                circuit_state: "open".to_string(),
                active_requests: 6,
                models: vec!["m".to_string()],
            }],
            sessions: ProxySessionsStatus { prepared: 9 },
        };
        let text = render_metrics(&status);
        for line in [
            "ah_llm_proxy_requests_total{outcome=\"success\"} 4",
            "ah_llm_proxy_requests_total{outcome=\"failure\"} 1",
            "ah_llm_proxy_active_requests 2",
            // The sum is in seconds; the count is the completed requests
            // (successes and failures), not the started ones.
            "ah_llm_proxy_request_duration_seconds_sum 0.05",
            "ah_llm_proxy_request_duration_seconds_count 5",
            "ah_llm_proxy_credential_wait_seconds_total 0.003",
            "ah_llm_proxy_rate_limit_wait_seconds_total 0.004",
            "ah_llm_proxy_prepared_sessions 9",
            "ah_llm_proxy_backend_healthy{backend=\"gpu-1\"} 1",
            "ah_llm_proxy_backend_circuit_open{backend=\"gpu-1\"} 1",
            "ah_llm_proxy_backend_active_requests{backend=\"gpu-1\"} 6",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "missing {line:?} in\n{text}"
            );
        }
    }
}
