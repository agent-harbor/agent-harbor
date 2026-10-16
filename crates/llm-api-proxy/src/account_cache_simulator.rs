// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A deterministic multi-tenant provider simulator for prompt-cache account
//! affinity (RAR1).
//!
//! It answers OpenAI Responses-shaped requests (`POST …/responses`) the way
//! the provider-documented cache boundaries say a real provider would, so the
//! MITM probe pipeline (`scripts/probe_account_cache_affinity.py`, the
//! `test_mitm_two_account_cache_isolation_probe_end_to_end` test) can be
//! exercised hermetically:
//!
//! - **Per-credential cache partitions.** Each configured credential names
//!   the partition its cache lives in. Two API keys of one organization share
//!   one ("Caches are not shared across organizations",
//!   <https://developers.openai.com/api/docs/guides/prompt-caching>); two
//!   subscription accounts do not.
//! - **Account-header consistency.** A request whose `chatgpt-account-id` or
//!   `OpenAI-Organization` does not belong to its bearer — or a subscription
//!   credential sent without `chatgpt-account-id` — is refused with
//!   `403 AccountMismatch`, which is what a credential switch that rewrites
//!   only `Authorization` runs into.
//! - **TTL expiry** on a virtual clock that the caller can advance
//!   (`POST /__sim/advance-clock`), so a 5-minute lifetime is tested without
//!   waiting five minutes. A read refreshes the entry's lifetime (Anthropic:
//!   "refreshed for no additional cost each time the cached content is used";
//!   OpenAI: lifetime counts from the last reuse).
//! - **Scripted faults**: `x-ah-sim-fault: rate_limit` answers `429` with a
//!   `Retry-After`, and `x-ah-sim-hold-seconds: N` delivers an answered
//!   response `N` virtual seconds late, sleeping `N * time_scale` real seconds
//!   (scenario F8: does the client survive the hold, and is the cache still
//!   warm for the turn after it?).
//!
//! The cacheable prefix is the FIRST input item; tokens are whitespace-
//! separated words. That makes the expected counts exact (a 4,096-word first
//! item reads or writes exactly 4,096 tokens). It is a model of the documented
//! boundaries, not a measurement of any provider: simulator results validate
//! the probe and its telemetry, never a provider's behaviour.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Request header that scripts a fault.
pub const FAULT_HEADER: &str = "x-ah-sim-fault";
/// Request header carrying the reset delay of a scripted `rate_limit` fault.
pub const RESET_SECONDS_HEADER: &str = "x-ah-sim-reset-seconds";
/// Request header that holds the response for N virtual seconds.
pub const HOLD_SECONDS_HEADER: &str = "x-ah-sim-hold-seconds";

/// One credential the simulated provider accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatedCredential {
    /// Bearer token or API key (`Authorization: Bearer …` or `x-api-key`).
    pub token: String,
    /// The account the token belongs to; a `chatgpt-account-id` must match it.
    pub account_id: String,
    /// The organization the token belongs to; an `OpenAI-Organization` must
    /// match it when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    /// The cache partition requests with this token read and write.
    pub cache_partition: String,
    /// A subscription credential: refused without `chatgpt-account-id`.
    #[serde(default)]
    pub require_account_header: bool,
}

/// Simulator configuration (the JSON `--config` of the CLI subcommand).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulatorConfig {
    /// Cache-entry lifetime in virtual seconds, refreshed on every read.
    #[serde(default = "default_ttl_seconds")]
    pub ttl_seconds: u64,
    /// Below this many prefix tokens nothing is cached (OpenAI: 1,024).
    #[serde(default = "default_min_cacheable_tokens")]
    pub min_cacheable_tokens: u64,
    /// Real seconds slept per virtual second of a scripted hold.
    #[serde(default = "default_time_scale")]
    pub time_scale: f64,
    pub credentials: Vec<SimulatedCredential>,
}

fn default_ttl_seconds() -> u64 {
    300
}
fn default_min_cacheable_tokens() -> u64 {
    1024
}
fn default_time_scale() -> f64 {
    1.0
}

impl SimulatorConfig {
    pub fn from_json_file(path: &std::path::Path) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("read simulator config {}", path.display()))?;
        let config: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse simulator config {}", path.display()))?;
        if !(config.time_scale.is_finite() && config.time_scale >= 0.0) {
            anyhow::bail!("simulator time_scale must be finite and non-negative");
        }
        Ok(config)
    }
}

/// What the simulator did with one request, as `GET /__sim/requests` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulatedExchange {
    pub seq: u64,
    pub path: String,
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_partition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Virtual clock (seconds) when the request was answered.
    pub virtual_time_secs: u64,
}

#[derive(Debug)]
struct SimState {
    config: SimulatorConfig,
    started: tokio::time::Instant,
    /// Virtual milliseconds added on top of real elapsed time.
    clock_offset_ms: AtomicU64,
    /// `(partition, prefix digest)` -> virtual second of last write or read.
    cache: Mutex<HashMap<(String, String), u64>>,
    exchanges: Mutex<Vec<SimulatedExchange>>,
}

impl SimState {
    fn now_secs(&self) -> u64 {
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX / 2);
        (elapsed_ms + self.clock_offset_ms.load(Ordering::SeqCst)) / 1000
    }

    fn advance(&self, seconds: u64) {
        self.clock_offset_ms.fetch_add(seconds.saturating_mul(1000), Ordering::SeqCst);
    }

    /// Record an answered exchange; returns its sequence number.
    fn push(&self, mut exchange: SimulatedExchange) -> u64 {
        let Ok(mut exchanges) = self.exchanges.lock() else {
            return 0;
        };
        exchange.seq = exchanges.len() as u64 + 1;
        exchange.virtual_time_secs = self.now_secs();
        let seq = exchange.seq;
        exchanges.push(exchange);
        seq
    }
}

/// A running simulator.
#[derive(Debug)]
pub struct RunningSimulator {
    addr: SocketAddr,
    state: Arc<SimState>,
    task: tokio::task::JoinHandle<()>,
}

impl RunningSimulator {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Advance the virtual clock (same as `POST /__sim/advance-clock`).
    pub fn advance_clock(&self, seconds: u64) {
        self.state.advance(seconds);
    }

    /// Every exchange answered so far.
    pub fn exchanges(&self) -> Vec<SimulatedExchange> {
        self.state
            .exchanges
            .lock()
            .map(|exchanges| exchanges.clone())
            .unwrap_or_default()
    }

    /// Serve until the task is aborted or the listener fails.
    pub async fn wait(mut self) -> Result<()> {
        (&mut self.task).await.context("simulator task")
    }
}

impl Drop for RunningSimulator {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Bind `listen` and serve the simulator in a background task.
pub async fn spawn(config: SimulatorConfig, listen: SocketAddr) -> Result<RunningSimulator> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("bind account cache simulator {listen}"))?;
    let addr = listener.local_addr()?;
    let state = Arc::new(SimState {
        config,
        started: tokio::time::Instant::now(),
        clock_offset_ms: AtomicU64::new(0),
        cache: Mutex::new(HashMap::new()),
        exchanges: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/__sim/advance-clock", post(advance_clock))
        .route("/__sim/requests", get(list_exchanges))
        .fallback(handle_inference)
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::warn!(%error, "account cache simulator stopped");
        }
    });
    Ok(RunningSimulator { addr, state, task })
}

#[derive(Debug, Deserialize)]
struct AdvanceClock {
    seconds: u64,
}

async fn advance_clock(
    State(state): State<Arc<SimState>>,
    Json(body): Json<AdvanceClock>,
) -> Json<Value> {
    state.advance(body.seconds);
    Json(json!({"virtual_time_secs": state.now_secs()}))
}

async fn list_exchanges(State(state): State<Arc<SimState>>) -> Json<Vec<SimulatedExchange>> {
    Json(state.exchanges.lock().map(|exchanges| exchanges.clone()).unwrap_or_default())
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(str::trim)
}

fn error_response(status: StatusCode, kind: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"type": kind, "code": kind, "message": message}})),
    )
        .into_response()
}

/// Text of one Responses input item (string content or content parts).
fn item_text(item: &Value) -> String {
    match item.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => item.as_str().map(ToOwned::to_owned).unwrap_or_default(),
    }
}

fn word_tokens(text: &str) -> u64 {
    text.split_whitespace().count() as u64
}

async fn handle_inference(
    State(state): State<Arc<SimState>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    let mut exchange = SimulatedExchange {
        seq: 0,
        path: path.clone(),
        status: 200,
        account_id: None,
        cache_partition: None,
        error: None,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        virtual_time_secs: 0,
    };
    let refuse = |state: &SimState,
                  mut exchange: SimulatedExchange,
                  status: StatusCode,
                  kind: &str,
                  message: &str| {
        exchange.status = status.as_u16();
        exchange.error = Some(kind.to_string());
        state.push(exchange);
        error_response(status, kind, message)
    };
    if method != axum::http::Method::POST || !path.ends_with("/responses") {
        return refuse(
            &state,
            exchange,
            StatusCode::NOT_FOUND,
            "not_found",
            "the simulator serves POST …/responses only",
        );
    }

    // 1. Authenticate: the bearer or API key names exactly one credential.
    let presented = header_str(&headers, header::AUTHORIZATION.as_str())
        .and_then(|value| value.strip_prefix("Bearer "))
        .or_else(|| header_str(&headers, "x-api-key"))
        .map(str::trim);
    let Some(credential) = presented.and_then(|token| {
        state.config.credentials.iter().find(|credential| credential.token == token)
    }) else {
        return refuse(
            &state,
            exchange,
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "unknown or missing credential",
        );
    };
    exchange.account_id = Some(credential.account_id.clone());

    // 2. Account-bound headers must belong to the credential.
    let account_header = header_str(&headers, "chatgpt-account-id");
    let account_mismatch = match account_header {
        Some(account) => account != credential.account_id,
        None => credential.require_account_header,
    };
    let organization_mismatch = match (
        header_str(&headers, "openai-organization"),
        credential.organization.as_deref(),
    ) {
        (Some(presented), Some(owned)) => presented != owned,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if account_mismatch || organization_mismatch {
        return refuse(
            &state,
            exchange,
            StatusCode::FORBIDDEN,
            "AccountMismatch",
            "account-bound headers do not belong to the presented credential",
        );
    }
    exchange.cache_partition = Some(credential.cache_partition.clone());

    // 3. Scripted faults, after authentication like a real provider.
    if header_str(&headers, FAULT_HEADER) == Some("rate_limit") {
        let reset = header_str(&headers, RESET_SECONDS_HEADER).unwrap_or("60").to_string();
        let mut response = refuse(
            &state,
            exchange,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_exceeded",
            "scripted rate limit",
        );
        if let Ok(value) = header::HeaderValue::from_str(&reset) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }

    // 4. The prompt: first input item is the cacheable prefix.
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return refuse(
            &state,
            exchange,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "body is not JSON",
        );
    };
    let model = request.get("model").and_then(Value::as_str).unwrap_or("sim-model").to_string();
    let items: Vec<Value> = match request.get("input") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) => vec![json!({"content": text})],
        _ => Vec::new(),
    };
    let Some((prefix_item, rest)) = items.split_first() else {
        return refuse(
            &state,
            exchange,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "input is empty",
        );
    };
    let prefix = item_text(prefix_item);
    let prefix_tokens = word_tokens(&prefix);
    let rest_tokens: u64 = rest.iter().map(|item| word_tokens(&item_text(item))).sum();

    // 5. Cache lookup in the credential's partition.
    let (read, write) = if prefix_tokens >= state.config.min_cacheable_tokens {
        let digest = hex::encode(Sha256::digest(format!("{model}\u{0}{prefix}").as_bytes()));
        let key = (credential.cache_partition.clone(), digest);
        let now = state.now_secs();
        let ttl = state.config.ttl_seconds;
        match state.cache.lock() {
            Ok(mut cache) => {
                let warm = cache.get(&key).is_some_and(|last| now.saturating_sub(*last) <= ttl);
                cache.insert(key, now);
                if warm {
                    (prefix_tokens, 0)
                } else {
                    (0, prefix_tokens)
                }
            }
            Err(_) => (0, 0),
        }
    } else {
        (0, 0)
    };
    exchange.cache_read_tokens = read;
    exchange.cache_write_tokens = write;
    let seq = state.push(exchange);

    // 6. A scripted hold: the answer exists, and is delivered N virtual
    // seconds later (the in-flight hold of a wait-out). The virtual clock moves
    // first, so a request that follows a client which gave up mid-hold
    // already sees the later time; the real sleep is the scaled remainder.
    if let Some(hold) =
        header_str(&headers, HOLD_SECONDS_HEADER).and_then(|v| v.parse::<u64>().ok())
    {
        let real = Duration::from_secs_f64(hold as f64 * state.config.time_scale);
        let real_ms = u64::try_from(real.as_millis()).unwrap_or(u64::MAX / 2);
        state.clock_offset_ms.fetch_add(
            hold.saturating_mul(1000).saturating_sub(real_ms),
            Ordering::SeqCst,
        );
        tokio::time::sleep(real).await;
    }

    let input_tokens = prefix_tokens + rest_tokens;
    Json(json!({
        "id": format!("resp_sim_{seq}"),
        "object": "response",
        "status": "completed",
        "model": model,
        "output": [{
            "type": "message",
            "id": format!("msg_sim_{seq}"),
            "status": "completed",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "ok", "annotations": []}]
        }],
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": {"cached_tokens": read, "cache_write_tokens": write},
            "output_tokens": 1,
            "output_tokens_details": {"reasoning_tokens": 0},
            "total_tokens": input_tokens + 1
        }
    }))
    .into_response()
}
