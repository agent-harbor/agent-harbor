// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Metrics collection and OpenTelemetry LLM generation spans.
//!
//! Two things live here:
//!
//! - [`MetricsCollector`], the proxy's in-memory request counters (token
//!   totals, latency, the Session-Analytics proxy-wait totals) behind the
//!   Prometheus surface;
//! - the OpenTelemetry export of every LLM exchange
//!   (`specs/OpenTelemetry-Observability-Export.md` § "LLM Generation Spans"):
//!   [`export_llm_span`] completes the `gen_ai.*` span both capture paths
//!   start ([`crate::otel::ProxyTelemetry::start_llm_span`]) with the
//!   provider's answer — response identity, the `ah_llm_cost` token breakdown,
//!   the price-table cost, the cache classification and the model/proxy wait
//!   split — and emits one `ah.proxy.credential_wait` /
//!   `ah.proxy.rate_limit_wait` child span per wait the proxy absorbed.
//!   [`MetricsCollector::export`] is that export on the explicit base-URL
//!   path (`proxy.rs`); the transparent MITM (`mitm.rs`) has no collector and
//!   calls [`export_llm_span`] directly.
//!
//! Attribute names follow the OpenTelemetry Generative AI semantic
//! conventions (<https://opentelemetry.io/docs/specs/semconv/gen-ai/>,
//! spans: <https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-spans/>)
//! where one exists, and Agent Harbor's `ah.*` namespace otherwise. Every span
//! goes through [`crate::otel::ProxyTelemetry::emit`], i.e. the M1
//! [`ah_otel::TelemetryEmitter`], so it is scrubbed before it is queued, and
//! queueing never waits on the collector: nothing here blocks the request or
//! response stream.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use ah_llm_cost::{
    CacheClassifier, CacheOutcome, MissReason, ObservationEncoder, PriceTable, UsageBreakdown,
    UsageDialect,
};
use ah_otel::{SpanKind, SpanRecord, TraceContext};

/// Metrics collector for the LLM API proxy
#[derive(Debug)]
pub struct MetricsCollector {
    // Basic in-memory metrics (will be replaced with Helicone telemetry)
    total_requests: AtomicU64,
    successful_requests: AtomicU64,
    failed_requests: AtomicU64,
    total_response_time_ms: AtomicU64,
    total_prompt_tokens: AtomicU64,
    total_completion_tokens: AtomicU64,
    active_requests: AtomicUsize,
    // Session-Analytics M0 agent-wait-time capture: the proxy-attributable wait
    // durations the proxy absorbs transparently (credential rotation + capacity
    // throttle). Previously discarded to `warn!` logs; kept here as structured
    // data so model-wait vs proxy-wait is derivable.
    total_credential_wait_ms: AtomicU64,
    total_rate_limit_wait_ms: AtomicU64,
}

impl MetricsCollector {
    /// Create a new metrics collector
    pub async fn new() -> Result<Self, crate::Error> {
        // TODO: Initialize Helicone metrics collector
        // let helicone_metrics = HeliconeMetrics::new().await?;

        Ok(Self {
            total_requests: AtomicU64::new(0),
            successful_requests: AtomicU64::new(0),
            failed_requests: AtomicU64::new(0),
            total_response_time_ms: AtomicU64::new(0),
            total_prompt_tokens: AtomicU64::new(0),
            total_completion_tokens: AtomicU64::new(0),
            active_requests: AtomicUsize::new(0),
            total_credential_wait_ms: AtomicU64::new(0),
            total_rate_limit_wait_ms: AtomicU64::new(0),
        })
    }

    /// Record the proxy-attributable wait (credential rotation + capacity
    /// throttle) a request incurred while the proxy recovered transparently.
    ///
    /// Session-Analytics M0: this is the structured surfacing of the proxy's
    /// already-measured wait durations (previously only `warn!`-logged), so a
    /// consumer can decompose agent wait time into model-wait vs proxy-wait.
    pub async fn record_request_wait(
        &self,
        request: &crate::proxy::ProxyRequest,
        timing: &crate::proxy::RequestWaitTiming,
    ) {
        if timing.credential_wait_ms == 0 && timing.rate_limit_wait_ms == 0 {
            return;
        }
        self.total_credential_wait_ms
            .fetch_add(timing.credential_wait_ms, Ordering::Relaxed);
        self.total_rate_limit_wait_ms
            .fetch_add(timing.rate_limit_wait_ms, Ordering::Relaxed);
        tracing::debug!(
            request_id = %request.request_id,
            credential_wait_ms = timing.credential_wait_ms,
            rate_limit_wait_ms = timing.rate_limit_wait_ms,
            "Captured structured proxy-wait for request"
        );
    }

    /// Record the start of a request
    pub async fn record_request_start(&self, request: &crate::proxy::ProxyRequest) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        self.active_requests.fetch_add(1, Ordering::Relaxed);
        tracing::debug!("Request started: {}", request.request_id);
    }

    /// Record a successful request completion
    pub async fn record_request_success(
        &self,
        request: &crate::proxy::ProxyRequest,
        response: &crate::proxy::ProxyResponse,
        duration: Duration,
    ) {
        self.successful_requests.fetch_add(1, Ordering::Relaxed);
        self.active_requests.fetch_sub(1, Ordering::Relaxed);
        self.total_response_time_ms
            .fetch_add(duration.as_millis() as u64, Ordering::Relaxed);

        // Try to extract token counts from response
        self.extract_and_record_tokens(response);

        tracing::debug!(
            "Request completed successfully: {} ({}ms)",
            request.request_id,
            duration.as_millis()
        );
    }

    /// Record a request error
    pub async fn record_request_error(
        &self,
        request: &crate::proxy::ProxyRequest,
        error: &crate::Error,
        duration: Duration,
    ) {
        self.failed_requests.fetch_add(1, Ordering::Relaxed);
        self.active_requests.fetch_sub(1, Ordering::Relaxed);
        self.total_response_time_ms
            .fetch_add(duration.as_millis() as u64, Ordering::Relaxed);

        tracing::debug!(
            "Request failed: {} ({}ms) - {:?}",
            request.request_id,
            duration.as_millis(),
            error
        );
    }

    /// Extract and record token counts from response
    fn extract_and_record_tokens(&self, response: &crate::proxy::ProxyResponse) {
        // Try to extract token usage from OpenAI-style responses (including OpenRouter)
        if let Ok(openai_resp) = serde_json::from_value::<
            async_openai::types::CreateChatCompletionResponse,
        >(response.payload.clone())
        {
            if let Some(usage) = openai_resp.usage {
                self.total_prompt_tokens
                    .fetch_add(usage.prompt_tokens as u64, Ordering::Relaxed);
                self.total_completion_tokens
                    .fetch_add(usage.completion_tokens as u64, Ordering::Relaxed);
            }
        }

        // TODO: Handle Anthropic response format token extraction when implemented
        // TODO: Add specific OpenRouter response format handling if different from OpenAI
    }

    /// Get current metrics snapshot
    pub async fn snapshot(&self) -> Result<MetricsSnapshot, crate::Error> {
        let total_requests = self.total_requests.load(Ordering::Relaxed);
        let successful_requests = self.successful_requests.load(Ordering::Relaxed);
        let total_response_time_ms = self.total_response_time_ms.load(Ordering::Relaxed);

        let average_response_time_ms = if total_requests > 0 {
            total_response_time_ms as f64 / total_requests as f64
        } else {
            0.0
        };

        Ok(MetricsSnapshot {
            total_requests,
            successful_requests,
            failed_requests: self.failed_requests.load(Ordering::Relaxed),
            average_response_time_ms,
            total_response_time_ms,
            total_prompt_tokens: self.total_prompt_tokens.load(Ordering::Relaxed),
            total_completion_tokens: self.total_completion_tokens.load(Ordering::Relaxed),
            active_requests: self.active_requests.load(Ordering::Relaxed),
            total_credential_wait_ms: self.total_credential_wait_ms.load(Ordering::Relaxed),
            total_rate_limit_wait_ms: self.total_rate_limit_wait_ms.load(Ordering::Relaxed),
        })
    }

    /// Export one completed base-URL exchange as its OpenTelemetry LLM
    /// generation span (and wait child spans): [`export_llm_span`] on the
    /// `proxy.rs` path. Never blocks: the span is scrubbed and queued, and the
    /// exporter thread ships it.
    pub fn export(
        &self,
        telemetry: &crate::otel::ProxyTelemetry,
        span: SpanRecord,
        exchange: &LlmExchange<'_>,
    ) -> TraceContext {
        export_llm_span(telemetry, span, exchange)
    }
}

/// Snapshot of current metrics
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MetricsSnapshot {
    /// Total number of requests processed
    pub total_requests: u64,
    /// Number of successful requests
    pub successful_requests: u64,
    /// Number of failed requests
    pub failed_requests: u64,
    /// Average response time in milliseconds
    pub average_response_time_ms: f64,
    /// Summed response time of every completed request, in milliseconds
    /// (the Prometheus `ah_llm_proxy_request_duration_seconds_sum`, in
    /// seconds).
    #[serde(default)]
    pub total_response_time_ms: u64,
    /// Total prompt tokens used across all requests
    pub total_prompt_tokens: u64,
    /// Total completion tokens generated across all requests
    pub total_completion_tokens: u64,
    /// Number of currently active requests
    pub active_requests: usize,
    /// Total proxy-attributable credential-rotation wait across all requests, ms
    /// (Session-Analytics M0 agent-wait-time capture).
    pub total_credential_wait_ms: u64,
    /// Total proxy-attributable rate-limit-absorb wait across all requests, ms.
    pub total_rate_limit_wait_ms: u64,
}

/// Request metrics
#[derive(Debug, Clone)]
pub struct RequestMetrics {
    /// Request ID
    pub request_id: String,
    /// Provider used
    pub provider: String,
    /// Model used
    pub model: String,
    /// Request start time
    pub start_time: std::time::Instant,
    /// Request tokens (prompt)
    pub prompt_tokens: Option<u32>,
    /// Response tokens (completion)
    pub completion_tokens: Option<u32>,
    /// Total tokens
    pub total_tokens: Option<u32>,
    /// Response time
    pub response_time: Option<Duration>,
    /// Success flag
    pub success: bool,
    /// Error message if failed
    pub error_message: Option<String>,
}

// ---------------------------------------------------------------------------
// OpenTelemetry LLM generation spans
// ---------------------------------------------------------------------------

/// Which proxy-attributable wait a [`WaitInterval`] was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitPhase {
    /// Credential rotation or refresh (a 401/403/quota fault moved the
    /// request to another credential, or re-read the account's own).
    Credential,
    /// Rate-limit / capacity-throttle absorption (a 429/529/overload held
    /// open and retried, or an account limit waited out).
    RateLimit,
}

impl WaitPhase {
    /// The child span's name (spec § "Architecture & Distributed Trace
    /// Hierarchy").
    pub fn span_name(self) -> &'static str {
        match self {
            WaitPhase::Credential => "ah.proxy.credential_wait",
            WaitPhase::RateLimit => "ah.proxy.rate_limit_wait",
        }
    }

    /// The `ah.wait_phase` value (spec § "OpenTelemetry Metrics",
    /// `gen_ai.client.operation.duration`).
    pub fn as_str(self) -> &'static str {
        match self {
            WaitPhase::Credential => "proxy_credential",
            WaitPhase::RateLimit => "proxy_rate_limit",
        }
    }
}

/// One wall-clock interval of proxy-attributable wait inside one request,
/// in Unix-epoch nanoseconds (the OTLP timestamp unit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitInterval {
    /// What the proxy was waiting for.
    pub phase: WaitPhase,
    /// Start of the wait.
    pub start_unix_nanos: u64,
    /// End of the wait.
    pub end_unix_nanos: u64,
}

impl WaitInterval {
    /// A wait of `duration` that ended now (the credential paths measure the
    /// switch after it happened).
    pub fn ended_now(phase: WaitPhase, duration: Duration) -> Self {
        let end = ah_otel::span::now_unix_nanos();
        Self {
            phase,
            start_unix_nanos: end.saturating_sub(duration_nanos(duration)),
            end_unix_nanos: end,
        }
    }

    /// A wait of `duration` that starts now (the throttle paths record the
    /// hold and then sleep for exactly that long).
    pub fn starting_now(phase: WaitPhase, duration: Duration) -> Self {
        let start = ah_otel::span::now_unix_nanos();
        Self {
            phase,
            start_unix_nanos: start,
            end_unix_nanos: start.saturating_add(duration_nanos(duration)),
        }
    }

    /// The wait's length in whole milliseconds.
    pub fn duration_ms(&self) -> u64 {
        self.end_unix_nanos.saturating_sub(self.start_unix_nanos) / 1_000_000
    }
}

fn duration_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// One completed LLM exchange as either capture path observed it — the input
/// of [`export_llm_span`].
#[derive(Debug, Clone, Copy)]
pub struct LlmExchange<'a> {
    /// The wire dialect of the request and of `response_body` (the request
    /// path on the MITM; the agent's API format on the base-URL path, whose
    /// response is converted back to it).
    pub dialect: UsageDialect,
    /// The provider host the agent addressed (MITM), when known; refines
    /// `gen_ai.system` beyond what the dialect says (xAI, Copilot, …).
    pub provider_host: Option<&'a str>,
    /// The request body as sent upstream (shielded), parsed. Feeds the
    /// prompt-cache observation; `None` when it was not JSON.
    pub request: Option<&'a serde_json::Value>,
    /// The model the request named (`gen_ai.request.model`).
    pub request_model: Option<&'a str>,
    /// The provider's response body: one JSON document or an SSE stream
    /// (the MITM passes its bounded head-and-tail summary).
    pub response_body: &'a [u8],
    /// The whole request's wall-clock latency, waits included.
    pub latency: Duration,
    /// Every proxy-attributable wait inside `latency`.
    pub waits: &'a [WaitInterval],
    /// The credentials account that served the request, when the path knows
    /// it (`ah.proxy.credential_account`).
    pub credential_account: Option<&'a str>,
    /// The prompt-cache stream the request belongs to: one agent session's
    /// request sequence ([`GenAiAccounting`] keys its classifier by it).
    pub cache_stream: &'a str,
}

/// Session-scoped cost state behind the LLM spans: the price table and one
/// prompt-cache classifier per request stream.
///
/// [`CacheClassifier`] replays a session's requests **in order**, predicting
/// from the prefixes earlier requests wrote; the proxy feeds it each exchange
/// as the exchange completes, encoding the request's
/// [`ah_llm_cost::CacheObservation`] and classifying it under one lock so the
/// encoder and the classifier's decoder always see the same sequence.
#[derive(Debug)]
pub struct GenAiAccounting {
    prices: Option<PriceTable>,
    streams: Mutex<HashMap<String, CacheStream>>,
}

#[derive(Debug)]
struct CacheStream {
    encoder: ObservationEncoder,
    classifier: CacheClassifier,
}

/// Request streams a proxy process keeps classifier state for. A base-URL
/// proxy serves one stream per session key; past this many, the stream that
/// is evicted restarts as a cold start (its next miss reads `cold_start`
/// rather than a wrong reason).
const MAX_CACHE_STREAMS: usize = 256;

impl Default for GenAiAccounting {
    fn default() -> Self {
        Self::new()
    }
}

impl GenAiAccounting {
    /// Accounting over the price table compiled into this build. A table that
    /// fails to load prices nothing (every span omits `ah.cost.usd`) rather
    /// than failing the proxy.
    pub fn new() -> Self {
        let prices = match PriceTable::builtin() {
            Ok(table) => Some(table),
            Err(error) => {
                tracing::error!(%error, "the built-in LLM price table does not load; LLM spans carry no cost");
                None
            }
        };
        Self::with_prices(prices)
    }

    /// Accounting over an explicit price table (`None`: nothing is priced).
    pub fn with_prices(prices: Option<PriceTable>) -> Self {
        Self {
            prices,
            streams: Mutex::new(HashMap::new()),
        }
    }

    /// Classify one exchange's cache use within its stream.
    fn classify(
        &self,
        exchange: &LlmExchange<'_>,
        model: &str,
        tokens: &UsageBreakdown,
    ) -> ah_llm_cost::RequestCacheClass {
        let mut streams = self.streams.lock().unwrap_or_else(|p| p.into_inner());
        if !streams.contains_key(exchange.cache_stream) && streams.len() >= MAX_CACHE_STREAMS {
            if let Some(evict) = streams.keys().next().cloned() {
                streams.remove(&evict);
            }
        }
        let stream =
            streams.entry(exchange.cache_stream.to_string()).or_insert_with(|| CacheStream {
                encoder: ObservationEncoder::new(uuid::Uuid::new_v4().to_string()),
                classifier: CacheClassifier::new(),
            });
        let observation = exchange
            .request
            .and_then(|request| stream.encoder.observe(exchange.dialect, model, request));
        stream.classifier.observe(chrono::Utc::now(), observation.as_ref(), tokens)
    }

    /// The cost of `tokens` on `model` today, `None` when the model (or this
    /// prompt length) is not priced.
    fn cost_usd(&self, model: &str, tokens: &UsageBreakdown) -> Option<f64> {
        let today = chrono::Utc::now().date_naive();
        let (_, cost) = self.prices.as_ref()?.cost(model, tokens, Some(today))?;
        let total = cost.total();
        total.is_finite().then_some(total)
    }
}

/// `usd` as integer microdollars, `round(usd × 1,000,000)` — the spend
/// ledger's exact unit (`specs/Spend-Circuit-Breakers.md` § "Precision and
/// Accounting Rules").
pub fn usd_to_microdollars(usd: f64) -> i64 {
    // `as` saturates on overflow and maps NaN to 0; callers pass finite,
    // non-negative costs.
    (usd * 1_000_000.0).round() as i64
}

/// The `ah.cost.cache_outcome` value of a classification.
pub fn cache_outcome_attribute(outcome: CacheOutcome) -> &'static str {
    match outcome {
        CacheOutcome::Hit => "hit",
        CacheOutcome::Partial => "partial",
        CacheOutcome::Miss => "miss",
        CacheOutcome::Uncached => "uncached",
    }
}

/// The `ah.cost.miss_reason` value of a miss.
pub fn miss_reason_attribute(reason: &MissReason) -> &'static str {
    match reason {
        MissReason::ColdStart => "cold_start",
        MissReason::PrefixChanged { .. } => "prefix_changed",
        MissReason::Expired { .. } => "expired",
        MissReason::LookbackOverflow { .. } => "lookback_overflow",
        MissReason::Unexplained => "unexplained",
        MissReason::Unknown => "unknown",
    }
}

/// `gen_ai.system` for an exchange: the provider the agent addressed when
/// the host names one, else the provider that bills the dialect. Values per
/// the spec's attribute table (`anthropic`, `openai`, `gemini`, `xai`,
/// `github_copilot`, `cursor`, `openrouter`).
pub fn gen_ai_system(dialect: UsageDialect, provider_host: Option<&str>) -> Option<&'static str> {
    // The host and dialect mappings are shared with the analytics bridge's
    // `gen_ai.*` metrics (`ah_otel::semconv`), so both name a provider alike.
    provider_host.and_then(ah_otel::semconv::gen_ai_system_for_host).or_else(|| {
        dialect
            .provider()
            .and_then(ah_otel::semconv::gen_ai_system_for_billing_provider)
    })
}

/// Response identity read from a provider body: `gen_ai.response.id`,
/// `gen_ai.response.model` and `gen_ai.response.finish_reasons`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponseIdentity {
    /// Provider response id (`msg_…`, `chatcmpl-…`, `resp_…`, Gemini
    /// `responseId`).
    pub id: Option<String>,
    /// The model that actually served the request.
    pub model: Option<String>,
    /// Finish reasons, in order, without repeats.
    pub finish_reasons: Vec<String>,
}

impl ResponseIdentity {
    /// Read the identity from a JSON document or an SSE stream. The first id
    /// and model seen win (they repeat on every streamed chunk); finish
    /// reasons are collected from every event:
    ///
    /// - Anthropic Messages: `id`/`model` (or `message_start.message.*`),
    ///   `stop_reason` (or `message_delta.delta.stop_reason`);
    /// - OpenAI Chat Completions: `id`/`model`, `choices[].finish_reason`;
    /// - OpenAI Responses: `response.id`/`response.model`, and the terminal
    ///   `response.status` (`completed`, `incomplete`, `failed`), or
    ///   `incomplete_details.reason` when there is one;
    /// - Gemini: `responseId`/`modelVersion`, `candidates[].finishReason`
    ///   (also inside the Cloud Code `response` wrapper).
    pub fn from_body(body: &[u8]) -> Self {
        let mut identity = Self::default();
        if let Ok(document) = serde_json::from_slice::<serde_json::Value>(body) {
            match document.as_array() {
                Some(items) => items.iter().for_each(|item| identity.absorb(item)),
                None => identity.absorb(&document),
            }
            return identity;
        }
        let text = String::from_utf8_lossy(body);
        for data in text
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("data:"))
            .map(str::trim)
            .filter(|data| !data.is_empty() && *data != "[DONE]")
        {
            if let Ok(event) = serde_json::from_str::<serde_json::Value>(data) {
                identity.absorb(&event);
            }
        }
        identity
    }

    fn absorb(&mut self, event: &serde_json::Value) {
        let text = |value: Option<&serde_json::Value>| {
            value.and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string)
        };
        // Where the identity sits: top level (Chat, Anthropic JSON), the
        // `message` of `message_start`, the `response` of a Responses event or
        // of a Cloud Code wrapper.
        let holders =
            [Some(event), event.get("message"), event.get("response")].into_iter().flatten();
        for holder in holders {
            if self.id.is_none() {
                self.id = text(holder.get("id")).or_else(|| text(holder.get("responseId")));
            }
            if self.model.is_none() {
                self.model = text(holder.get("model")).or_else(|| text(holder.get("modelVersion")));
            }
            let mut reasons = Vec::new();
            reasons.extend(text(holder.get("stop_reason")));
            reasons.extend(text(holder.get("delta").and_then(|d| d.get("stop_reason"))));
            for key in ["choices", "candidates"] {
                for choice in holder.get(key).and_then(|c| c.as_array()).into_iter().flatten() {
                    reasons.extend(text(choice.get("finish_reason")));
                    reasons.extend(text(choice.get("finishReason")));
                }
            }
            // A Responses object: the terminal status is its finish reason.
            if holder.get("object").and_then(|o| o.as_str()) == Some("response") {
                let detail = holder.get("incomplete_details").and_then(|d| d.get("reason"));
                match (text(detail), text(holder.get("status"))) {
                    (Some(reason), _) => reasons.push(reason),
                    (None, Some(status)) if status != "in_progress" && status != "queued" => {
                        reasons.push(status)
                    }
                    _ => {}
                }
            }
            for reason in reasons {
                if !self.finish_reasons.contains(&reason) {
                    self.finish_reasons.push(reason);
                }
            }
        }
    }
}

/// The exported form of a credentials account name: the alias itself, or —
/// with `hash_account_names` — `sha256:` and the first 16 hex digits of its
/// SHA-256, stable across sessions so a dashboard can still group by it.
pub fn credential_account_attribute(account: &str, hash: bool) -> String {
    if !hash {
        return account.to_string();
    }
    use sha2::Digest;
    let digest = sha2::Sha256::digest(account.as_bytes());
    format!("sha256:{}", &hex::encode(digest)[..16])
}

/// Complete `span` — the LLM generation span a capture path started with
/// [`crate::otel::ProxyTelemetry::start_llm_span`] — from the finished
/// `exchange`, and emit it together with one child span per absorbed wait.
/// Returns the generation span's context, the parent of any further child
/// (e.g. an Active Proxy item transaction).
///
/// Attributes (spec § "LLM Generation Spans"; the token and cost ones only
/// when the response reported usage):
///
/// - `gen_ai.system`, `gen_ai.response.{id,model,finish_reasons}`;
/// - the `ah_llm_cost::UsageBreakdown` of the normalised usage:
///   `gen_ai.usage.input_tokens` (every input token: uncached + cache read +
///   cache write), `gen_ai.usage.output_tokens` (reasoning included),
///   `gen_ai.usage.cache_read.input_tokens`,
///   `gen_ai.usage.cache_creation.input_tokens`, and the
///   `ah.llm.usage.{uncached_input,cache_write_5m,cache_write_1h}_tokens`
///   split;
/// - `ah.cost.usd` and `ah.cost.microdollars` from the built-in
///   `PriceTable`, priced on the served model (the requested one when the
///   response names none). An unpriced model **omits** both: a `0.0` would
///   read as a free request;
/// - `ah.cost.cache_outcome` and, for a miss, `ah.cost.miss_reason`, from the
///   stream's `CacheClassifier`;
/// - `ah.proxy.wait_ms` (every absorbed wait) and `ah.proxy.model_wait_ms`
///   (the rest of the latency: the provider's share);
/// - `ah.proxy.credential_account`, hashed when the session configured
///   `hash_account_names`.
pub fn export_llm_span(
    telemetry: &crate::otel::ProxyTelemetry,
    mut span: SpanRecord,
    exchange: &LlmExchange<'_>,
) -> TraceContext {
    let accounting = telemetry.accounting();
    if let Some(system) = gen_ai_system(exchange.dialect, exchange.provider_host) {
        span.set_attribute("gen_ai.system", system);
    }
    let identity = ResponseIdentity::from_body(exchange.response_body);
    if let Some(id) = &identity.id {
        span.set_attribute("gen_ai.response.id", id.clone());
    }
    if let Some(model) = &identity.model {
        span.set_attribute("gen_ai.response.model", model.clone());
    }
    if !identity.finish_reasons.is_empty() {
        span.set_attribute(
            "gen_ai.response.finish_reasons",
            identity.finish_reasons.clone(),
        );
    }

    if let Some(usage) = ah_llm_cost::response_usage(exchange.response_body) {
        let typed = ah_llm_cost::normalize_usage(
            exchange.dialect,
            &usage,
            ah_domain_types::TokenUsageSource::ProxyResponse,
        );
        let tokens = UsageBreakdown::from_usage(&typed);
        span.set_attribute("gen_ai.usage.input_tokens", tokens.prompt());
        span.set_attribute("gen_ai.usage.output_tokens", tokens.output);
        span.set_attribute("gen_ai.usage.cache_read.input_tokens", tokens.cache_read);
        span.set_attribute(
            "gen_ai.usage.cache_creation.input_tokens",
            tokens.cache_write(),
        );
        span.set_attribute("ah.llm.usage.uncached_input_tokens", tokens.uncached_input);
        span.set_attribute("ah.llm.usage.cache_write_5m_tokens", tokens.cache_write_5m);
        span.set_attribute("ah.llm.usage.cache_write_1h_tokens", tokens.cache_write_1h);

        let model = identity.model.as_deref().or(exchange.request_model).unwrap_or_default();
        let class = accounting.classify(exchange, model, &tokens);
        span.set_attribute(
            "ah.cost.cache_outcome",
            cache_outcome_attribute(class.outcome),
        );
        if let Some(reason) = &class.miss_reason {
            span.set_attribute("ah.cost.miss_reason", miss_reason_attribute(reason));
        }
        if let Some(usd) = accounting.cost_usd(model, &tokens) {
            span.set_attribute("ah.cost.usd", usd);
            span.set_attribute("ah.cost.microdollars", usd_to_microdollars(usd));
        }
    }

    let latency_ms = u64::try_from(exchange.latency.as_millis()).unwrap_or(u64::MAX);
    let proxy_wait_ms: u64 = exchange.waits.iter().map(WaitInterval::duration_ms).sum();
    span.set_attribute("ah.proxy.wait_ms", proxy_wait_ms);
    span.set_attribute(
        "ah.proxy.model_wait_ms",
        latency_ms.saturating_sub(proxy_wait_ms),
    );
    if let Some(account) = exchange.credential_account.filter(|a| !a.is_empty()) {
        span.set_attribute(
            "ah.proxy.credential_account",
            credential_account_attribute(account, telemetry.hash_account_names()),
        );
    }

    let context = span.context.clone();
    for wait in exchange.waits {
        let mut child = SpanRecord::child_of(&context, wait.phase.span_name(), SpanKind::Internal);
        child.start_unix_nanos = wait.start_unix_nanos;
        child.end_unix_nanos = wait.end_unix_nanos.max(wait.start_unix_nanos);
        child.set_attribute("ah.wait_phase", wait.phase.as_str());
        child.set_attribute("ah.proxy.wait_ms", wait.duration_ms());
        telemetry.emit(child);
    }
    telemetry.emit(span);
    context
}

#[cfg(test)]
mod tests {
    //! OpenTelemetry export M2 verification: the `gen_ai.*` / `ah.cost.*`
    //! LLM generation spans of both capture paths
    //! (`specs/OpenTelemetry-Observability-Export.md` § "LLM Generation
    //! Spans").
    //!
    //! Every path is the real one: the explicit base-URL path is
    //! `LlmApiProxy::proxy_request` with a prepared session, and the
    //! transparent path is a bound `TlsMitmProxy` that a client reaches by
    //! resolving the provider host to the listener, exactly as a redirected
    //! agent does — over HTTP/1.1 and HTTP/2 (Anthropic Messages SSE), and over
    //! a WebSocket (OpenAI Responses, Codex's transport). Usage normalisation, pricing and cache
    //! classification are the real `ah_llm_cost` code over the built-in
    //! price table.
    //!
    //! Mocks, and why (the two the milestone allows):
    //! - local provider-shaped upstreams (an axum route serving Anthropic
    //!   Messages JSON and SSE, and a WebSocket server answering OpenAI
    //!   Responses `response.create` messages, both with the documented usage
    //!   fields): token counts,
    //!   cache reads and writes must be exact and repeatable for the cost
    //!   assertions, and real providers are neither reachable from tests nor
    //!   deterministic. It also holds each answer ~25 ms, so the model wait is
    //!   measurably non-zero;
    //! - `ah_otel::test_support::OtlpHttpReceiver`, an in-process OTLP/HTTP
    //!   collector: the assertions are about the spans actually serialized on
    //!   the wire, decoded with the official OTLP protobuf messages, and no
    //!   collector is reachable from tests.
    use std::collections::HashMap;
    use std::sync::Arc;

    use ah_otel::proto::tonic::trace::v1::Span;
    use ah_otel::test_support::{
        OtlpHttpReceiver, TestLog, span_attribute, span_int_attribute, span_string_attribute,
    };
    use ah_otel::{ContentPolicy, ExportPipeline, ExporterSettings, TelemetryEmitter};

    use crate::config::{AuthMode, ProxyConfig};
    use crate::converters::ApiFormat;
    use crate::otel::ProxyTelemetry;
    use crate::proxy::{
        CredentialSet, ExtendedProviderDefinition, LlmApiProxy, ModelMapping, ProviderDefinition,
        ProxyMode, ProxyRequest,
    };

    /// A priced model (`claude-sonnet-4-5`: $3 input, $15 output per MTok;
    /// cache reads 0.1x and 5-minute writes 1.25x input — the published
    /// Anthropic rates the built-in table carries).
    const PRICED_MODEL: &str = "claude-sonnet-4-5";
    /// A model no price table row names.
    const UNPRICED_MODEL: &str = "acme-unpriced-1";
    /// The cached system prefix, as Anthropic reports it.
    const CACHED_TOKENS: u64 = 2048;

    /// Turn 1 writes the prefix (120 uncached, 2048 written, 40 out):
    /// 120×3 + 2048×3.75 + 40×15 = 8,640 µ$.
    const TURN1_MICRODOLLARS: i64 = 8_640;
    /// Turn 2 reads it (30 uncached, 2048 read, 25 out):
    /// 30×3 + 2048×0.3 + 25×15 = 1,079.4 µ$ → 1,079.
    const TURN2_MICRODOLLARS: i64 = 1_079;

    fn pipeline(receiver: &OtlpHttpReceiver) -> Arc<ExportPipeline> {
        ExportPipeline::start(ExporterSettings {
            protocol: ah_config_types::telemetry::OtelProtocol::OtlpHttp,
            endpoint: receiver.endpoint().to_string(),
            headers: Vec::new(),
            service_name: "agent-harbor".into(),
            environment: None,
            max_queue_size: 256,
            max_export_batch_size: 64,
            scheduled_delay: std::time::Duration::from_millis(50),
            export_timeout: std::time::Duration::from_secs(5),
            vendor: ah_otel::VendorProfile::Generic,
            status: None,
        })
        .unwrap()
    }

    fn telemetry(
        pipeline: &Arc<ExportPipeline>,
        session: &ah_otel::TraceContext,
    ) -> ProxyTelemetry {
        ProxyTelemetry::new(
            TelemetryEmitter::new(
                Arc::clone(pipeline),
                crate::secret_shielding::telemetry_shield(None),
                ContentPolicy::default(),
            ),
            Some(session.clone()),
        )
    }

    /// An Anthropic Messages request of `turns` user turns, its system
    /// prompt marked cacheable (`cache_control`).
    fn messages_request(model: &str, turns: usize, stream: bool) -> serde_json::Value {
        let mut messages = Vec::new();
        for turn in 1..=turns {
            if turn > 1 {
                messages.push(serde_json::json!({"role": "assistant", "content": format!("answer {}", turn - 1)}));
            }
            messages
                .push(serde_json::json!({"role": "user", "content": format!("question {turn}")}));
        }
        serde_json::json!({
            "model": model,
            "max_tokens": 256,
            "stream": stream,
            "system": [{
                "type": "text",
                "text": "You are the Agent Harbor test assistant. ".repeat(64),
                "cache_control": {"type": "ephemeral"}
            }],
            "messages": messages,
        })
    }

    /// The usage the upstream reports: a first turn writes the system
    /// prefix, a later turn reads it.
    fn usage_for(turns: usize) -> serde_json::Value {
        if turns <= 1 {
            serde_json::json!({
                "input_tokens": 120,
                "cache_creation_input_tokens": CACHED_TOKENS,
                "cache_read_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": CACHED_TOKENS, "ephemeral_1h_input_tokens": 0},
                "output_tokens": 40
            })
        } else {
            serde_json::json!({
                "input_tokens": 30,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": CACHED_TOKENS,
                "output_tokens": 25
            })
        }
    }

    /// A provider-shaped Anthropic Messages upstream: JSON or SSE (as the
    /// request asks), message id `msg_turn<N>`, usage per [`usage_for`].
    async fn spawn_anthropic_upstream() -> String {
        use axum::http::header;
        use axum::response::IntoResponse;
        let app = axum::Router::new().route(
            "/v1/messages",
            axum::routing::post(
                |axum::Json(request): axum::Json<serde_json::Value>| async move {
                    // The provider's own latency: the model-wait share.
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    let turns = request["messages"].as_array().map_or(0, |m| m.len().div_ceil(2));
                    let model = request["model"].as_str().unwrap_or_default().to_string();
                    let id = format!("msg_turn{turns}");
                    let usage = usage_for(turns);
                    if request["stream"].as_bool() == Some(true) {
                        let mut start_usage = usage.clone();
                        start_usage["output_tokens"] = serde_json::json!(1);
                        let events = [
                            (
                                "message_start",
                                serde_json::json!({"type": "message_start", "message": {
                            "id": id, "type": "message", "role": "assistant", "model": model,
                            "content": [], "stop_reason": null, "usage": start_usage}}),
                            ),
                            (
                                "content_block_start",
                                serde_json::json!({"type": "content_block_start", "index": 0,
                            "content_block": {"type": "text", "text": ""}}),
                            ),
                            (
                                "content_block_delta",
                                serde_json::json!({"type": "content_block_delta", "index": 0,
                            "delta": {"type": "text_delta", "text": "done"}}),
                            ),
                            (
                                "content_block_stop",
                                serde_json::json!({"type": "content_block_stop", "index": 0}),
                            ),
                            (
                                "message_delta",
                                serde_json::json!({"type": "message_delta",
                            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                            "usage": {"output_tokens": usage["output_tokens"]}}),
                            ),
                            ("message_stop", serde_json::json!({"type": "message_stop"})),
                        ];
                        let body: String = events
                            .iter()
                            .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
                            .collect();
                        ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
                    } else {
                        axum::Json(serde_json::json!({
                            "id": id, "type": "message", "role": "assistant", "model": model,
                            "content": [{"type": "text", "text": "done"}],
                            "stop_reason": "end_turn", "stop_sequence": null,
                            "usage": usage,
                        }))
                        .into_response()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}")
    }

    /// A base-URL proxy whose session routes both models to `base_url`.
    async fn base_url_proxy(base_url: String, telemetry: ProxyTelemetry) -> (LlmApiProxy, String) {
        let mut proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
        let key = "sk-session-otel-m2".to_string();
        proxy
            .prepare_session_extended(
                key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "anthropic".to_string(),
                        base_url,
                        headers: HashMap::from([(
                            "x-api-key".to_string(),
                            "provider-key".to_string(),
                        )]),
                        auth_mode: AuthMode::ApiKey,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: Vec::new(),
                    dynamic_credential_source: None,
                }],
                [PRICED_MODEL, UNPRICED_MODEL]
                    .into_iter()
                    .map(|model| ModelMapping {
                        source_pattern: model.to_string(),
                        provider: "anthropic".to_string(),
                        model: String::new(),
                    })
                    .collect(),
                "anthropic".to_string(),
                false,
            )
            .await
            .unwrap();
        proxy.set_telemetry(Arc::new(telemetry));
        (proxy, key)
    }

    fn base_url_request(key: &str, payload: serde_json::Value) -> ProxyRequest {
        ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            payload,
            headers: HashMap::from([("authorization".to_string(), format!("Bearer {key}"))]),
            request_id: "otel-m2".to_string(),
            streaming: false,
        }
    }

    /// A raw TLS MITM routing `host` to `upstream` (an `http://` base URL);
    /// returns its address and the PEM of its CA, the only root a redirected
    /// client trusts.
    async fn start_mitm(
        host: &str,
        upstream: String,
        telemetry: ProxyTelemetry,
        dir: &std::path::Path,
    ) -> (std::net::SocketAddr, String) {
        use crate::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir};
        let ca = generate_ca("agent-harbor-otel-m2-ca").unwrap();
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, dir).unwrap();
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                host.to_string(),
                MitmRoute {
                    upstream_base_url: upstream,
                    custom_backend_base_url: None,
                },
            )]),
            upstream_ca_cert_path: None,
            enable_http2: true,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: Some(Arc::new(telemetry)),
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .unwrap();
        let address = mitm.local_addr().unwrap();
        tokio::spawn(mitm.run());
        (address, ca.cert_pem)
    }

    /// An HTTPS client redirected to the MITM at `address` for
    /// `api.anthropic.com` (trusting only its CA, no proxy), speaking
    /// HTTP/1.1, or HTTP/2 (the MITM offers `h2` by ALPN).
    fn https_client(address: std::net::SocketAddr, ca_pem: &str, http2: bool) -> reqwest::Client {
        let builder = reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(ca_pem.as_bytes()).unwrap())
            .resolve("api.anthropic.com", address);
        let builder = if http2 {
            builder.http2_prior_knowledge()
        } else {
            builder.http1_only()
        };
        builder.build().unwrap()
    }

    /// The `gen_ai` spans of one session (both sessions of the campaign
    /// share its trace), in request order.
    fn llm_spans<'a>(spans: &'a [Span], session: &ah_otel::TraceContext) -> Vec<&'a Span> {
        let trace_id = session.trace_id.to_bytes().to_vec();
        let parent = session.span_id.to_bytes().to_vec();
        let mut llm: Vec<&Span> = spans
            .iter()
            .filter(|s| {
                s.trace_id == trace_id
                    && s.parent_span_id == parent
                    && span_string_attribute(s, "gen_ai.operation.name").is_some()
            })
            .collect();
        llm.sort_by_key(|s| s.start_time_unix_nano);
        llm
    }

    fn double(span: &Span, key: &str) -> Option<f64> {
        match span_attribute(span, key) {
            Some(ah_otel::proto::tonic::common::v1::any_value::Value::DoubleValue(v)) => Some(*v),
            _ => None,
        }
    }

    fn strings(span: &Span, key: &str) -> Vec<String> {
        match span_attribute(span, key) {
            Some(ah_otel::proto::tonic::common::v1::any_value::Value::ArrayValue(array)) => array
                .values
                .iter()
                .filter_map(|v| match v.value.as_ref() {
                    Some(ah_otel::proto::tonic::common::v1::any_value::Value::StringValue(s)) => {
                        Some(s.clone())
                    }
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The spec's attribute contract for one path's three LLM spans:
    /// turn 1 (cache write), turn 2 (cache read), and the unpriced model.
    fn assert_path(path: &str, spans: &[Span], session: &ah_otel::TraceContext) {
        let llm = llm_spans(spans, session);
        assert_eq!(llm.len(), 3, "{path}: one gen_ai span per request");
        let (turn1, turn2, unpriced) = (llm[0], llm[1], llm[2]);
        for span in [turn1, turn2] {
            assert_eq!(span.name, format!("chat {PRICED_MODEL}"), "{path}");
            assert_eq!(
                span.kind,
                ah_otel::proto::tonic::trace::v1::span::SpanKind::Client as i32,
                "{path}"
            );
            assert_eq!(
                span.parent_span_id,
                session.span_id.to_bytes().to_vec(),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.system"),
                Some("anthropic"),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.request.model"),
                Some(PRICED_MODEL),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.response.model"),
                Some(PRICED_MODEL),
                "{path}"
            );
            assert_eq!(
                strings(span, "gen_ai.response.finish_reasons"),
                vec!["end_turn"],
                "{path}"
            );
            assert_eq!(
                span_int_attribute(span, "ah.proxy.wait_ms"),
                Some(0),
                "{path}"
            );
        }

        // Turn 1: a cold write of the cacheable prefix.
        assert_eq!(
            span_string_attribute(turn1, "gen_ai.response.id"),
            Some("msg_turn1"),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "gen_ai.usage.input_tokens"),
            Some(120 + 2048),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "gen_ai.usage.output_tokens"),
            Some(40),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "gen_ai.usage.cache_read.input_tokens"),
            Some(0),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "gen_ai.usage.cache_creation.input_tokens"),
            Some(2048),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "ah.llm.usage.uncached_input_tokens"),
            Some(120),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "ah.llm.usage.cache_write_5m_tokens"),
            Some(2048),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "ah.llm.usage.cache_write_1h_tokens"),
            Some(0),
            "{path}"
        );
        assert_eq!(
            span_string_attribute(turn1, "ah.cost.cache_outcome"),
            Some("miss"),
            "{path}"
        );
        assert_eq!(
            span_string_attribute(turn1, "ah.cost.miss_reason"),
            Some("cold_start"),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "ah.cost.microdollars"),
            Some(TURN1_MICRODOLLARS),
            "{path}"
        );
        assert!(
            (double(turn1, "ah.cost.usd").unwrap() - 0.00864).abs() < 1e-12,
            "{path}"
        );

        // Vacuity guard: turn 2 reads the prefix turn 1 wrote.
        assert_eq!(
            span_string_attribute(turn2, "gen_ai.response.id"),
            Some("msg_turn2"),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.cache_read.input_tokens"),
            Some(CACHED_TOKENS as i64),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.input_tokens"),
            Some(30 + 2048),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.output_tokens"),
            Some(25),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.cache_creation.input_tokens"),
            Some(0),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "ah.llm.usage.uncached_input_tokens"),
            Some(30),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "ah.cost.microdollars"),
            Some(TURN2_MICRODOLLARS),
            "{path}"
        );
        assert!(
            (double(turn2, "ah.cost.usd").unwrap() - 0.0010794).abs() < 1e-12,
            "{path}"
        );
        assert_eq!(
            span_string_attribute(turn2, "ah.cost.cache_outcome"),
            Some("hit"),
            "{path}"
        );
        assert!(
            span_string_attribute(turn2, "ah.cost.miss_reason").is_none(),
            "{path}"
        );
        let model_wait = span_int_attribute(turn2, "ah.proxy.model_wait_ms").unwrap();
        assert!(
            model_wait >= 25,
            "{path}: model wait {model_wait} ms below the upstream's hold"
        );

        // Negative control: the unpriced model reports its usage but no cost
        // (never a false 0.0).
        assert_eq!(unpriced.name, format!("chat {UNPRICED_MODEL}"), "{path}");
        assert_eq!(
            span_int_attribute(unpriced, "gen_ai.usage.cache_read.input_tokens"),
            Some(CACHED_TOKENS as i64),
            "{path}: usage was read, so the missing cost is the price table's answer"
        );
        assert!(
            span_attribute(unpriced, "ah.cost.usd").is_none(),
            "{path}: unpriced model has a cost"
        );
        assert!(
            span_attribute(unpriced, "ah.cost.microdollars").is_none(),
            "{path}"
        );

        // No wait was absorbed, so no wait child span exists.
        assert!(
            spans
                .iter()
                .filter(|s| llm.iter().any(|l| l.span_id == s.parent_span_id))
                .all(|s| !s.name.starts_with("ah.proxy.")),
            "{path}: unexpected wait span"
        );
    }

    /// The WebSocket leg's priced model (`gpt-5.4`: $2.50 input, $15
    /// output per MTok, cached input 0.1x — OpenAI's published rates in the
    /// built-in table).
    const WS_PRICED_MODEL: &str = "gpt-5.4";
    /// WS turn 1 (2168 uncached in, 40 out): 2168×2.5 + 40×15 = 6,020 µ$.
    const WS_TURN1_MICRODOLLARS: i64 = 6_020;
    /// WS turn 2 (2078 in, 2048 of them cached, 25 out):
    /// 30×2.5 + 2048×0.25 + 25×15 = 962 µ$.
    const WS_TURN2_MICRODOLLARS: i64 = 962;

    /// A `response.create` of `turns` user turns.
    fn response_create(model: &str, turns: usize) -> serde_json::Value {
        let mut input = Vec::new();
        for turn in 1..=turns {
            if turn > 1 {
                input.push(serde_json::json!({"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": format!("answer {}", turn - 1)}]}));
            }
            input.push(serde_json::json!({"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": format!("question {turn}")}]}));
        }
        serde_json::json!({
            "type": "response.create",
            "model": model,
            "instructions": "You are the Agent Harbor test assistant. ".repeat(64),
            "input": input,
            "stream": true,
        })
    }

    /// A provider-shaped OpenAI Responses WebSocket upstream: each
    /// `response.create` is answered, after ~25 ms, with `response.created`,
    /// one text delta and `response.completed` (id `resp_turn<N>`; a first
    /// turn reads nothing from the cache, a later one the 2048-token prefix).
    async fn spawn_responses_websocket_upstream() -> String {
        use futures::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(socket).await else {
                        return;
                    };
                    while let Some(Ok(message)) = ws.next().await {
                        let Ok(request) = serde_json::from_str::<serde_json::Value>(
                            message.to_text().unwrap_or(""),
                        ) else {
                            continue;
                        };
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                        let turns = request["input"].as_array().map_or(0, |i| i.len().div_ceil(2));
                        let model = request["model"].clone();
                        let id = format!("resp_turn{turns}");
                        let usage = if turns <= 1 {
                            serde_json::json!({"input_tokens": 2168,
                                "input_tokens_details": {"cached_tokens": 0},
                                "output_tokens": 40, "total_tokens": 2208})
                        } else {
                            serde_json::json!({"input_tokens": 2078,
                                "input_tokens_details": {"cached_tokens": CACHED_TOKENS},
                                "output_tokens": 25, "total_tokens": 2103})
                        };
                        let events = [
                            serde_json::json!({"type": "response.created", "response": {"id": id,
                                "object": "response", "model": model, "status": "in_progress",
                                "output": []}}),
                            serde_json::json!({"type": "response.output_text.delta",
                                "item_id": "msg_1", "output_index": 0, "content_index": 0,
                                "delta": "done"}),
                            serde_json::json!({"type": "response.completed", "response": {"id": id,
                                "object": "response", "model": model, "status": "completed",
                                "output": [], "usage": usage}}),
                        ];
                        for event in events {
                            if ws.send(Message::Text(event.to_string())).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        format!("http://{address}")
    }

    /// A WebSocket client through the MITM at `address` for `api.openai.com`,
    /// trusting only its CA (TLS without ALPN, so the upgrade is HTTP/1.1,
    /// the transport the MITM relays WebSockets on).
    async fn websocket_client(
        address: std::net::SocketAddr,
        ca_pem: &str,
    ) -> tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>
    {
        use tokio_rustls::rustls;
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut ca_pem.as_bytes()) {
            roots.add(cert.unwrap()).unwrap();
        }
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(address).await.unwrap();
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(
                rustls::pki_types::ServerName::try_from("api.openai.com").unwrap(),
                tcp,
            )
            .await
            .unwrap();
        let (ws, _) = tokio_tungstenite::client_async("wss://api.openai.com/v1/responses", tls)
            .await
            .unwrap();
        ws
    }

    /// Send one `response.create` and read its events up to
    /// `response.completed`.
    async fn websocket_turn<S>(
        ws: &mut tokio_tungstenite::WebSocketStream<S>,
        request: &serde_json::Value,
    ) -> Vec<serde_json::Value>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use futures::{SinkExt as _, StreamExt as _};
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            request.to_string(),
        ))
        .await
        .unwrap();
        let mut events = Vec::new();
        loop {
            let message = tokio::time::timeout(std::time::Duration::from_secs(30), ws.next())
                .await
                .expect("a WebSocket event in time")
                .expect("the socket stays open")
                .unwrap();
            let event: serde_json::Value =
                serde_json::from_str(message.to_text().unwrap()).unwrap();
            let done = event["type"] == "response.completed";
            events.push(event);
            if done {
                return events;
            }
        }
    }

    /// The spec's attribute contract for the WebSocket leg: turn 1, turn 2
    /// (the cache hit) and the unpriced model, all `gen_ai.responses`.
    fn assert_websocket_path(spans: &[Span], session: &ah_otel::TraceContext) {
        let path = "mitm-websocket";
        let llm = llm_spans(spans, session);
        assert_eq!(llm.len(), 3, "{path}: one gen_ai span per turn");
        let (turn1, turn2, unpriced) = (llm[0], llm[1], llm[2]);
        for span in [turn1, turn2] {
            assert_eq!(span.name, format!("responses {WS_PRICED_MODEL}"), "{path}");
            assert_eq!(
                span.kind,
                ah_otel::proto::tonic::trace::v1::span::SpanKind::Client as i32,
                "{path}"
            );
            assert_eq!(
                span.parent_span_id,
                session.span_id.to_bytes().to_vec(),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.operation.name"),
                Some("responses"),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.system"),
                Some("openai"),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.request.model"),
                Some(WS_PRICED_MODEL),
                "{path}"
            );
            assert_eq!(
                span_string_attribute(span, "gen_ai.response.model"),
                Some(WS_PRICED_MODEL),
                "{path}"
            );
            assert_eq!(
                strings(span, "gen_ai.response.finish_reasons"),
                vec!["completed"],
                "{path}"
            );
            assert_eq!(
                span_int_attribute(span, "ah.proxy.wait_ms"),
                Some(0),
                "{path}"
            );
            assert!(
                span.status.is_none(),
                "{path}: a completed turn is not an error"
            );
        }
        assert_eq!(
            span_string_attribute(turn1, "gen_ai.response.id"),
            Some("resp_turn1"),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "gen_ai.usage.input_tokens"),
            Some(2168),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "gen_ai.usage.cache_read.input_tokens"),
            Some(0),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn1, "ah.cost.microdollars"),
            Some(WS_TURN1_MICRODOLLARS),
            "{path}"
        );
        assert_eq!(
            span_string_attribute(turn1, "ah.cost.cache_outcome"),
            Some("miss"),
            "{path}"
        );
        assert_eq!(
            span_string_attribute(turn1, "ah.cost.miss_reason"),
            Some("cold_start"),
            "{path}"
        );

        // Vacuity guard: the second turn reads the cached prefix.
        assert_eq!(
            span_string_attribute(turn2, "gen_ai.response.id"),
            Some("resp_turn2"),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.cache_read.input_tokens"),
            Some(CACHED_TOKENS as i64),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.input_tokens"),
            Some(2078),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "ah.llm.usage.uncached_input_tokens"),
            Some(30),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "gen_ai.usage.output_tokens"),
            Some(25),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(turn2, "ah.cost.microdollars"),
            Some(WS_TURN2_MICRODOLLARS),
            "{path}"
        );
        assert!(
            (double(turn2, "ah.cost.usd").unwrap() - 0.000962).abs() < 1e-12,
            "{path}"
        );
        assert_eq!(
            span_string_attribute(turn2, "ah.cost.cache_outcome"),
            Some("hit"),
            "{path}"
        );
        let model_wait = span_int_attribute(turn2, "ah.proxy.model_wait_ms").unwrap();
        assert!(
            model_wait >= 25,
            "{path}: model wait {model_wait} ms below the upstream's hold"
        );

        // Negative control: unpriced, usage read, no cost.
        assert_eq!(
            unpriced.name,
            format!("responses {UNPRICED_MODEL}"),
            "{path}"
        );
        assert_eq!(
            span_int_attribute(unpriced, "gen_ai.usage.cache_read.input_tokens"),
            Some(CACHED_TOKENS as i64),
            "{path}"
        );
        assert!(
            span_attribute(unpriced, "ah.cost.usd").is_none(),
            "{path}: unpriced model has a cost"
        );
        assert!(
            span_attribute(unpriced, "ah.cost.microdollars").is_none(),
            "{path}"
        );
    }
    #[tokio::test]
    async fn test_llm_proxy_emits_gen_ai_and_ah_cost_spans_on_base_url_and_mitm_paths() {
        let mut log = TestLog::new("llm-proxy-gen-ai-cost-spans");
        let receiver = OtlpHttpReceiver::start().await;
        let pipeline = pipeline(&receiver);
        let upstream = spawn_anthropic_upstream().await;
        let base_session =
            ah_otel::SessionTraceIds::derive("campaign-m2", "base-url-session").session;
        let mitm_session = ah_otel::SessionTraceIds::derive("campaign-m2", "mitm-session").session;
        let h2_session = ah_otel::SessionTraceIds::derive("campaign-m2", "mitm-h2-session").session;
        let ws_session = ah_otel::SessionTraceIds::derive("campaign-m2", "mitm-ws-session").session;

        // Base-URL path: a two-turn cached conversation, then an unpriced model.
        let (proxy, key) =
            base_url_proxy(upstream.clone(), telemetry(&pipeline, &base_session)).await;
        for payload in [
            messages_request(PRICED_MODEL, 1, false),
            messages_request(PRICED_MODEL, 2, false),
            messages_request(UNPRICED_MODEL, 2, false),
        ] {
            let response = proxy.proxy_request(base_url_request(&key, payload)).await.unwrap();
            log.record("base-url response", &response.payload);
            assert_eq!(response.status, 200);
        }

        // MITM paths: the same conversation, streamed, through the TLS MITM
        // over HTTP/1.1 and over HTTP/2 (one MITM process — one agent
        // session — each).
        let dir = tempfile::tempdir().unwrap();
        for (session, http2, leg) in [
            (&mitm_session, false, "mitm-http1"),
            (&h2_session, true, "mitm-http2"),
        ] {
            let leg_dir = dir.path().join(leg);
            std::fs::create_dir_all(&leg_dir).unwrap();
            let (address, ca_pem) = start_mitm(
                "api.anthropic.com",
                upstream.clone(),
                telemetry(&pipeline, session),
                &leg_dir,
            )
            .await;
            let client = https_client(address, &ca_pem, http2);
            for payload in [
                messages_request(PRICED_MODEL, 1, true),
                messages_request(PRICED_MODEL, 2, true),
                messages_request(UNPRICED_MODEL, 2, true),
            ] {
                let response = client
                    .post("https://api.anthropic.com/v1/messages")
                    .header("x-api-key", "agent-key")
                    .json(&payload)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), 200);
                let expected = if http2 {
                    reqwest::Version::HTTP_2
                } else {
                    reqwest::Version::HTTP_11
                };
                assert_eq!(
                    response.version(),
                    expected,
                    "{leg} negotiated its protocol"
                );
                let text = response.text().await.unwrap();
                log.record(leg, &text);
                assert!(
                    text.contains("message_stop"),
                    "the stream reached the agent whole"
                );
            }
        }

        // MITM WebSocket path (Codex's Responses transport): a two-turn
        // cached conversation on one socket, then an unpriced model.
        let ws_upstream = spawn_responses_websocket_upstream().await;
        let ws_dir = dir.path().join("mitm-websocket");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let (address, ca_pem) = start_mitm(
            "api.openai.com",
            ws_upstream,
            telemetry(&pipeline, &ws_session),
            &ws_dir,
        )
        .await;
        let mut ws = websocket_client(address, &ca_pem).await;
        for request in [
            response_create(WS_PRICED_MODEL, 1),
            response_create(WS_PRICED_MODEL, 2),
            response_create(UNPRICED_MODEL, 2),
        ] {
            let events = websocket_turn(&mut ws, &request).await;
            log.record("mitm-websocket events", &events);
            assert_eq!(events.len(), 3, "every event of the turn reached the agent");
        }

        assert!(pipeline.flush(std::time::Duration::from_secs(10)).await);
        let spans = receiver.spans();
        log.record("exported spans", &spans);
        assert_path("base-url", &spans, &base_session);
        assert_path("mitm-http1", &spans, &mitm_session);
        assert_path("mitm-http2", &spans, &h2_session);
        assert_websocket_path(&spans, &ws_session);
    }

    /// A Chat Completions upstream that refuses the primary credential with a
    /// quota `429` (the proxy switches to the alternate: a credential wait)
    /// and answers the first request asking for `"throttle"` with a capacity
    /// `529`, `Retry-After: 1` (the proxy holds and retries: a rate-limit
    /// wait).
    async fn spawn_waiting_upstream() -> String {
        use axum::http::{HeaderMap, StatusCode, header};
        use axum::response::IntoResponse;
        let throttled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(
                move |headers: HeaderMap, axum::Json(request): axum::Json<serde_json::Value>| {
                    let throttled = Arc::clone(&throttled);
                    async move {
                        let authorization =
                            headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
                        if authorization != "Bearer alt-token" {
                            return (
                                StatusCode::TOO_MANY_REQUESTS,
                                axum::Json(serde_json::json!({"error": {"message": "subscription quota limit exceeded"}})),
                            )
                                .into_response();
                        }
                        let wants_throttle = request.to_string().contains("throttle");
                        if wants_throttle && !throttled.swap(true, std::sync::atomic::Ordering::SeqCst) {
                            let mut response = (
                                StatusCode::from_u16(529).unwrap(),
                                axum::Json(serde_json::json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})),
                            )
                                .into_response();
                            response
                                .headers_mut()
                                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
                            return response;
                        }
                        axum::Json(serde_json::json!({
                            "id": "chatcmpl-wait", "object": "chat.completion", "created": 0, "model": "gpt-4.1",
                            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
                        }))
                        .into_response()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}/v1")
    }

    /// Deliverable 3: each wait the proxy absorbs is a child span of the
    /// request's LLM span, covering the wait, and its length is the span's
    /// `ah.proxy.wait_ms` share.
    #[tokio::test]
    async fn absorbed_credential_and_rate_limit_waits_are_child_spans_of_the_llm_span() {
        let mut log = TestLog::new("llm-proxy-wait-child-spans");
        let receiver = OtlpHttpReceiver::start().await;
        let pipeline = pipeline(&receiver);
        let session = ah_otel::SessionTraceIds::derive("campaign-m2", "wait-session").session;
        let upstream = spawn_waiting_upstream().await;
        let mut proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
        let key = "sk-session-otel-waits".to_string();
        proxy
            .prepare_session_extended(
                key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "openai".to_string(),
                        base_url: upstream,
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            "Bearer primary-token".to_string(),
                        )]),
                        auth_mode: AuthMode::ApiKey,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: vec![CredentialSet {
                        account_name: "alt-account".to_string(),
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            "Bearer alt-token".to_string(),
                        )]),
                        priority: 1,
                    }],
                    dynamic_credential_source: None,
                }],
                vec![ModelMapping {
                    source_pattern: "gpt".to_string(),
                    provider: "openai".to_string(),
                    model: String::new(),
                }],
                "openai".to_string(),
                true,
            )
            .await
            .unwrap();
        proxy.set_telemetry(Arc::new(
            telemetry(&pipeline, &session).with_hash_account_names(true),
        ));
        for content in ["switch", "throttle"] {
            let request = ProxyRequest {
                client_format: ApiFormat::OpenAI,
                mode: ProxyMode::Live,
                payload: serde_json::json!({"model": "gpt-4.1", "messages": [{"role": "user", "content": content}]}),
                headers: HashMap::from([("authorization".to_string(), format!("Bearer {key}"))]),
                request_id: format!("otel-wait-{content}"),
                streaming: false,
            };
            let response = proxy.proxy_request(request).await.unwrap();
            assert_eq!(response.status, 200, "{content}");
        }
        assert!(pipeline.flush(std::time::Duration::from_secs(10)).await);
        let spans = receiver.spans();
        log.record("exported spans", &spans);
        let llm = llm_spans(&spans, &session);
        assert_eq!(llm.len(), 2);
        let children = |parent: &Span, name: &str| -> Vec<Span> {
            spans
                .iter()
                .filter(|s| s.parent_span_id == parent.span_id && s.name == name)
                .cloned()
                .collect()
        };

        // Request 1: one credential switch, no throttle.
        let switched = llm[0];
        let credential = children(switched, "ah.proxy.credential_wait");
        assert_eq!(credential.len(), 1, "one credential wait");
        assert!(children(switched, "ah.proxy.rate_limit_wait").is_empty());
        assert_eq!(
            span_string_attribute(&credential[0], "ah.wait_phase"),
            Some("proxy_credential")
        );
        assert_eq!(credential[0].trace_id, switched.trace_id);
        assert!(credential[0].start_time_unix_nano >= switched.start_time_unix_nano);
        assert!(credential[0].end_time_unix_nano <= switched.end_time_unix_nano);
        // The serving account, hashed (`hash_account_names`).
        assert_eq!(
            span_string_attribute(switched, "ah.proxy.credential_account"),
            Some(super::credential_account_attribute("alt-account", true).as_str())
        );
        assert!(
            span_string_attribute(switched, "ah.proxy.credential_account")
                .is_some_and(|v| v.starts_with("sha256:") && !v.contains("alt-account"))
        );

        // Request 2: the 529 is held for its `Retry-After` second.
        let throttled = llm[1];
        let rate_limit = children(throttled, "ah.proxy.rate_limit_wait");
        assert_eq!(rate_limit.len(), 1, "one rate-limit wait");
        assert!(children(throttled, "ah.proxy.credential_wait").is_empty());
        assert_eq!(
            span_string_attribute(&rate_limit[0], "ah.wait_phase"),
            Some("proxy_rate_limit")
        );
        assert_eq!(
            span_int_attribute(&rate_limit[0], "ah.proxy.wait_ms"),
            Some(1_000)
        );
        assert_eq!(
            rate_limit[0].end_time_unix_nano - rate_limit[0].start_time_unix_nano,
            1_000_000_000
        );
        assert_eq!(
            span_int_attribute(throttled, "ah.proxy.wait_ms"),
            Some(1_000)
        );
        let total = (throttled.end_time_unix_nano - throttled.start_time_unix_nano) / 1_000_000;
        let model_wait = span_int_attribute(throttled, "ah.proxy.model_wait_ms").unwrap();
        assert!(
            model_wait as u64 + 1_000 <= total + 1,
            "the model's share excludes the hold"
        );
    }

    /// OpenTelemetry M4 verification: an OTLP collector that blackholes
    /// connections, or answers `503`, never slows the proxy's requests or the
    /// recorder's span bridge; the exporter drops the oldest spans and counts
    /// them, `ah telemetry status --json` reports them, and once the
    /// collector accepts again the same exporter exports normally.
    ///
    /// Mocks, and why (the ones the milestone allows, plus the M2 ones this
    /// test reuses): a local TCP listener that accepts and never answers (the
    /// blackholed collector — a real one cannot be made to hang on demand);
    /// `OtlpHttpReceiver` switched to `503` and back (a collector outage and
    /// recovery, on demand); the M2 provider-shaped upstream (a real provider
    /// is not reachable from tests). The proxy request path, the recorder's
    /// `RecorderTelemetry`, the exporter, its status file and the status
    /// document are the real ones.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_otel_exporter_backpressure_never_blocks_llm_proxy_or_pty_recorder() {
        use std::time::{Duration, Instant};

        const QUEUE: usize = 64;
        const REQUESTS: usize = 12;
        // One emit or recorder call, on a loaded test host. A call that
        // waited on the exporter would wait out its 2 s export timeout; the
        // spec's 20 ms bound is on the proxy's request overhead, asserted on
        // the medians below.
        const PER_CALL_BOUND: Duration = Duration::from_millis(250);
        let mut log = TestLog::new("otel-backpressure");
        let status_dir = tempfile::tempdir().unwrap();
        let status_lookup = {
            let dir = status_dir.path().to_string_lossy().into_owned();
            move |name: &str| {
                (name == ah_otel::status::TELEMETRY_STATUS_DIR_ENV).then(|| dir.clone())
            }
        };
        let table = |endpoint: &str| -> ah_config_types::telemetry::OtelConfig {
            serde_json::from_value(serde_json::json!({
                "enabled": true,
                "endpoint": endpoint,
                "max_queue_size": QUEUE,
                "max_export_batch_size": 16,
                "scheduled_delay_ms": 50,
                "export_timeout_ms": 2000,
            }))
            .unwrap()
        };
        let start = |endpoint: &str| {
            ah_otel::launch::start_pipeline(&table(endpoint), "llm-api-proxy", &status_lookup)
                .unwrap()
                .unwrap()
        };
        // The dropped items of this process's proxy exporter on `endpoint`,
        // as `ah telemetry status --json` prints them.
        let reported_drops = |endpoint: &str| -> (u64, serde_json::Value) {
            let document = ah_otel::status::status_document(None, &status_lookup).unwrap();
            let json = serde_json::to_value(&document).unwrap();
            let dropped = json["processes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|p| {
                    p["component"] == "llm-api-proxy"
                        && p["pid"] == std::process::id()
                        && p["endpoint"] == endpoint
                })
                .map(|p| p["dropped_items"].as_u64().unwrap())
                .max()
                .unwrap_or(0);
            (dropped, json)
        };
        let upstream = spawn_anthropic_upstream().await;
        let session = ah_otel::SessionTraceIds::derive("campaign-m4", "backpressure").session;

        // Proxy request latencies against `pipeline`'s collector.
        async fn latencies(proxy: &LlmApiProxy, key: &str) -> Vec<Duration> {
            let mut out = Vec::new();
            for turn in 0..REQUESTS {
                let started = Instant::now();
                let response = proxy
                    .proxy_request(base_url_request(
                        key,
                        messages_request(PRICED_MODEL, 1 + turn % 2, false),
                    ))
                    .await
                    .unwrap();
                assert_eq!(response.status, 200);
                out.push(started.elapsed());
            }
            out
        }
        fn median(mut values: Vec<Duration>) -> Duration {
            values.sort();
            values[values.len() / 2]
        }
        // Flood `n` spans into a full queue: (slowest emit, total).
        fn flood(emitter: &TelemetryEmitter, n: usize) -> (Duration, Duration) {
            let started = Instant::now();
            let mut slowest = Duration::ZERO;
            for i in 0..n {
                let call = Instant::now();
                emitter.emit(ah_otel::SpanRecord::root(
                    format!("flood-{i}"),
                    ah_otel::SpanKind::Internal,
                ));
                slowest = slowest.max(call.elapsed());
            }
            (slowest, started.elapsed())
        }

        // Baseline: a healthy collector.
        let healthy = OtlpHttpReceiver::start().await;
        let healthy_pipeline = start(healthy.endpoint());
        let (proxy, key) =
            base_url_proxy(upstream.clone(), telemetry(&healthy_pipeline, &session)).await;
        latencies(&proxy, &key).await; // warm-up: connections, classifiers
        let baseline = median(latencies(&proxy, &key).await);
        log.record("baseline median", baseline);

        // 1. A blackholed collector: accepts TCP connections, never answers.
        let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let blackhole_endpoint = format!("http://{}", blackhole.local_addr().unwrap());
        let _hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = blackhole.accept().await {
                held.push(stream);
            }
        });
        let pipeline = start(&blackhole_endpoint);
        let emitter = telemetry(&pipeline, &session).emitter().clone();
        let (slowest, total) = flood(&emitter, QUEUE + 500);
        log.record("blackhole flood", (slowest, total));
        assert!(slowest < PER_CALL_BOUND, "an emit waited {slowest:?}");
        // The recorder's bridge on the same blackholed exporter: the calls
        // the PTY loop and the command-trace bridge make.
        let recorder = ah_recorder::RecorderTelemetry::new(
            Some(TelemetryEmitter::new(
                Arc::clone(&pipeline),
                ah_recorder::telemetry::recorder_telemetry_shield(),
                ContentPolicy::default(),
            )),
            ah_recorder::trace_context::SessionTrace::new(session.clone()),
            ah_recorder::telemetry::SessionAttributes::from_recorder(
                Some("backpressure"),
                Some("claude"),
                None,
            ),
        );
        let mut recorder_slowest = Duration::ZERO;
        for i in 0..200_u32 {
            let call = Instant::now();
            recorder.observe_command_event(&ah_domain_types::SessionEvent::CommandStart {
                execution_id: format!("e{i}"),
                executable: "/bin/true".into(),
                args: vec!["true".into()],
                pid: 20_000 + i,
                parent_pid: Some(1),
                cwd: None,
                ts: chrono::Utc::now(),
            });
            recorder.observe_command_event(&ah_domain_types::SessionEvent::CommandEnd {
                execution_id: format!("e{i}"),
                exit_code: Some(0),
                signal: None,
                ts: chrono::Utc::now(),
            });
            recorder.snapshot_registered(u64::from(i) + 1);
            recorder_slowest = recorder_slowest.max(call.elapsed());
        }
        log.record("recorder slowest call", recorder_slowest);
        assert!(
            recorder_slowest < PER_CALL_BOUND,
            "a recorder call waited {recorder_slowest:?}"
        );
        // Proxy requests with every span going to the blackholed exporter.
        let (proxy, key) = base_url_proxy(upstream.clone(), telemetry(&pipeline, &session)).await;
        latencies(&proxy, &key).await;
        let blackholed = latencies(&proxy, &key).await;
        log.record("blackholed latencies", &blackholed);
        let blackholed_median = median(blackholed.clone());
        assert!(
            blackholed_median < baseline + Duration::from_millis(20),
            "median {blackholed_median:?} vs baseline {baseline:?}"
        );
        // A request that waited on the exporter would wait out its 2 s
        // export timeout at least once.
        let worst = blackholed.iter().max().copied().unwrap();
        assert!(
            worst < Duration::from_secs(1),
            "a request took {worst:?} against the blackholed collector"
        );
        // `ah telemetry status --json` reports the drops.
        let deadline = Instant::now() + Duration::from_secs(30);
        let (dropped, json) = loop {
            let (dropped, json) = reported_drops(&blackhole_endpoint);
            if dropped >= 500 || Instant::now() > deadline {
                break (dropped, json);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        log.record("status (blackhole)", &json);
        assert!(dropped >= 500, "status reports {dropped} dropped items");
        assert!(pipeline.stats().queue_depth <= QUEUE);

        // 2. A collector answering 503, then recovering.
        let outage = OtlpHttpReceiver::start().await;
        outage.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
        let pipeline = start(outage.endpoint());
        let emitter = telemetry(&pipeline, &session).emitter().clone();
        let (slowest, _) = flood(&emitter, QUEUE + 500);
        assert!(slowest < PER_CALL_BOUND, "an emit waited {slowest:?}");
        let (proxy, key) = base_url_proxy(upstream.clone(), telemetry(&pipeline, &session)).await;
        let refused = latencies(&proxy, &key).await;
        log.record("503 latencies", &refused);
        let refused_median = median(refused);
        assert!(
            refused_median < baseline + Duration::from_millis(20),
            "median {refused_median:?} vs baseline {baseline:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let stats = pipeline.stats();
            let refused_drops = stats
                .dropped
                .get(&(ah_otel::Signal::Spans, ah_otel::DropReason::UpstreamError))
                .copied()
                .unwrap_or(0);
            let (reported, _) = reported_drops(outage.endpoint());
            if (refused_drops > 0 && reported >= 500) || Instant::now() > deadline {
                assert!(refused_drops > 0, "no upstream_error drops: {stats:?}");
                assert!(reported >= 500, "status reports {reported} dropped items");
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Recovery: the same exporter (no restart) exports new spans once
        // the collector accepts again, after its back-off.
        outage.fail_with(None);
        let exported_before = pipeline.stats().exported_spans;
        let marker = ah_otel::SpanRecord::root("after-recovery", ah_otel::SpanKind::Internal);
        emitter.emit(marker);
        let response = proxy
            .proxy_request(base_url_request(
                &key,
                messages_request(PRICED_MODEL, 1, false),
            ))
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline
            && !outage.spans().iter().any(|span| span.name == "after-recovery")
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let spans = outage.spans();
        log.record(
            "after recovery",
            spans.iter().map(|s| &s.name).collect::<Vec<_>>(),
        );
        assert!(
            spans.iter().any(|span| span.name == "after-recovery"),
            "the recovered collector received nothing"
        );
        assert!(
            spans.iter().any(|span| span.name.starts_with("chat ")),
            "the proxy's LLM span exported after recovery"
        );
        assert!(pipeline.stats().exported_spans > exported_before);
    }
}
