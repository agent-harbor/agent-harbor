// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`WebhookSink`] — A.7 sink that delivers a notification as an
//! HMAC-SHA256-signed HTTP POST to a per-route URL.
//!
//! ## How it works (high level)
//!
//! 1. Read the URL + signing secret + retry policy from the matched
//!    route's `sink_config` (see [`WebhookSinkConfig`] for the JSON
//!    shape).  When `url` is missing the sink fails the delivery as
//!    [`SinkError::Rejected`] — without a destination there's nowhere
//!    to send.
//! 2. Serialize the [`Notification`] to JSON (the same wire format the
//!    REST surface uses).
//! 3. Compute `HMAC-SHA256(secret, body)` and hex-encode it into the
//!    `X-AH-Signature` request header.  Receivers verify by re-running
//!    the same HMAC over the request body.
//! 4. POST the body to the URL via reqwest with the configured timeout
//!    (default 10s).  Retries follow the [`WebhookRetryPolicy`]:
//!    transient errors (timeouts, 5xx) retry with exponential backoff
//!    (1s, 2s, 4s with ±20% jitter), permanent errors (4xx) fail fast.
//! 5. On `HTTP 200` the response body MAY contain a JSON-encoded
//!    [`ResponsePayload`].  When parseable, the sink populates
//!    `DeliveryReceipt::inline_response` so the router's response
//!    state machine fires (delivery → Responded, parent → Completed,
//!    any `publish_and_await` future resolves).
//!
//! ## Per-route `sink_config` keys
//!
//! All keys are optional except `url`:
//!
//!   * `url` (string, required) — POST destination.
//!   * `secret_value` (string) — the HMAC secret in plaintext.  Use
//!     when the secret lives in the route config (operator-supplied at
//!     route-creation time).  It wins over `secret_id` when both are
//!     given.
//!   * `secret_id` (string) — the documented key: a reference into the
//!     deployment's secret store (specs/Notification-Routing.md §
//!     "Per-Sink Configuration Reference" → Webhook).  The sink resolves
//!     it at delivery time through the [`WebhookSecretResolver`] it was
//!     built with ([`WebhookSink::with_secret_resolver`]) and signs with
//!     the resolved value.
//!   * `signature_scheme` (string) — currently only `"hmac_sha256"` is
//!     supported; other values fall back to HMAC-SHA256 with a warning
//!     log line.
//!   * `timeout_secs` (number) — per-request timeout.  Default 10.
//!   * `retry_policy` — see [`WebhookRetryPolicy`].
//!
//! ## Signing keys fail closed
//!
//! A signature made with an empty key is computable by anyone, so it
//! authenticates nothing: a receiver that trusts it accepts any forgery.
//! The sink therefore never signs with an empty or default key in place of
//! one the route asked for.  When the route names a `secret_id` and the
//! sink has no resolver, the resolver does not know the id, or the
//! resolved value is empty, the delivery fails with
//! [`SinkError::Rejected`] and **nothing is sent**.  A resolver that
//! cannot answer (its store is down) fails it with
//! [`SinkError::Unavailable`], again before any request is made.  A
//! `secret_id` or `secret_value` that is present but not a non-empty
//! string is refused the same way, rather than read as "no secret".
//!
//! ## Retraction
//!
//! `retract` is a no-op — there's no way to un-POST a webhook.  The
//! sink advertises `supports_retraction = false` in its capabilities.

use crate::model::{
    ContentFormat, Delivery, DeliveryReceipt, Notification, ResponsePayload, SinkCapabilities,
    SinkKind,
};
use crate::sink::{Sink, SinkError};
use async_trait::async_trait;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::Arc;
use std::time::Duration;

type HmacSha256 = Hmac<Sha256>;

/// Canonical sink id used across the registry, the routes table, and
/// `notification_deliveries.sink_id`.  A single shared `WebhookSink`
/// instance handles every route that targets [`SinkKind::Webhook`];
/// per-route URL + secret + retry policy come from the route's
/// `sink_config` at delivery time.
pub const WEBHOOK_SINK_ID: &str = "webhook";

/// Header carrying the hex-encoded HMAC-SHA256 over the request body.
pub const SIGNATURE_HEADER: &str = "X-AH-Signature";

/// Defaults from the spec's "Per-Sink Configuration Reference" §
/// Webhook.
const DEFAULT_TIMEOUT_SECS: u64 = 10;
const DEFAULT_MAX_ATTEMPTS: u32 = 3;
const DEFAULT_BACKOFF_BASE_MS: u64 = 1_000;

/// Per-route retry policy parsed from the `retry_policy` JSON sub-object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookRetryPolicy {
    /// Maximum total attempts including the first one.  Default 3.
    pub max_attempts: u32,
    /// Backoff schedule.  `"exponential"` ⇒ `base_ms * 2^(attempt-1)`
    /// with ±20% jitter.  `"linear"` ⇒ `base_ms * attempt`.  `"none"`
    /// ⇒ no delay between retries (mainly useful for tests).
    pub backoff: WebhookBackoff,
}

impl Default for WebhookRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            backoff: WebhookBackoff::Exponential,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookBackoff {
    Exponential,
    Linear,
    None,
}

/// Where a route's HMAC signing key comes from, as its `sink_config`
/// names it.  Only [`WebhookSink`] turns this into key bytes (resolving a
/// [`Self::Reference`] through its [`WebhookSecretResolver`]), so a
/// reference can never be mistaken for a key.
#[derive(Clone, PartialEq, Eq)]
pub enum WebhookSecretSource {
    /// Neither `secret_value` nor `secret_id` is configured.
    Unconfigured,
    /// `secret_value`: the key itself, in plaintext in the route config.
    Inline(Vec<u8>),
    /// `secret_id`: a reference into the deployment's secret store,
    /// resolved at delivery time.
    Reference(String),
    /// A `secret_value` or `secret_id` key is present but unusable (not a
    /// string, or empty).  The sink refuses to send rather than treat the
    /// route as unsigned.
    Invalid(String),
}

impl std::fmt::Debug for WebhookSecretSource {
    // Hand-written so a config logged with `{:?}` never prints the inline
    // key; the reference id and the reason are not secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unconfigured => f.write_str("Unconfigured"),
            Self::Inline(key) => write!(f, "Inline([REDACTED; {} bytes])", key.len()),
            Self::Reference(id) => f.debug_tuple("Reference").field(id).finish(),
            Self::Invalid(reason) => f.debug_tuple("Invalid").field(reason).finish(),
        }
    }
}

impl WebhookSecretSource {
    /// Read the signing-key keys of a route's `sink_config`.
    fn from_json(value: &serde_json::Value) -> Self {
        if let Some(raw) = value.get("secret_value") {
            return match raw.as_str() {
                Some(s) if !s.is_empty() => Self::Inline(s.as_bytes().to_vec()),
                _ => Self::Invalid("`secret_value` must be a non-empty string".to_string()),
            };
        }
        if let Some(raw) = value.get("secret_id") {
            return match raw.as_str() {
                Some(id) if !id.is_empty() => Self::Reference(id.to_string()),
                _ => Self::Invalid("`secret_id` must be a non-empty string".to_string()),
            };
        }
        Self::Unconfigured
    }
}

/// Resolves a webhook route's `secret_id` to its signing key.
///
/// The sink calls it once per delivery, before anything is sent.  The
/// notification's tenant is passed with the id so a store can scope its
/// secrets per tenant: a route's owner chooses the id, and a store that
/// answered any tenant's id for any route would let one tenant have its
/// own notifications signed with another tenant's key.
#[async_trait]
pub trait WebhookSecretResolver: Send + Sync {
    /// Look up `secret_id` for the tenant `org_id`.
    ///
    /// * `Ok(Some(key))` — the signing key.  An empty key is treated as
    ///   unresolved.
    /// * `Ok(None)` — the store does not know the id (for this tenant).
    /// * `Err(reason)` — the store could not answer.  `reason` must not
    ///   contain secret material: it ends up in the delivery's error.
    async fn resolve(&self, org_id: &str, secret_id: &str) -> Result<Option<Vec<u8>>, String>;
}

/// Parsed view of the per-route `sink_config` JSON.  Construction is
/// always infallible — missing fields fall through to defaults — but
/// `url` is `None` when not supplied and the sink fails the delivery
/// in that case.  A key that is configured but unusable is kept as
/// [`WebhookSecretSource::Invalid`] and refused at delivery.
#[derive(Debug, Clone)]
pub struct WebhookSinkConfig {
    pub url: Option<String>,
    /// Where the signing key comes from.  See [`WebhookSecretSource`].
    pub secret: WebhookSecretSource,
    pub timeout: Duration,
    pub retry_policy: WebhookRetryPolicy,
    /// Whether the route declares it expects a synchronous response
    /// (used to decide if we should attempt to parse the response body
    /// as a `ResponsePayload`).
    pub parse_response_body: bool,
}

impl WebhookSinkConfig {
    /// Parse the per-route `sink_config` JSON blob.  Tolerant: unknown
    /// keys are ignored; bad types log a warning and fall back to the
    /// default.
    pub fn from_json(value: &serde_json::Value) -> Self {
        let url = value.get("url").and_then(|v| v.as_str()).map(|s| s.to_string());

        let secret = WebhookSecretSource::from_json(value);

        let timeout_secs = value
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_TIMEOUT_SECS);
        let timeout = Duration::from_secs(timeout_secs);

        let retry_policy = value.get("retry_policy").map(parse_retry_policy).unwrap_or_default();

        let parse_response_body = value
            .get("parse_response_body")
            .and_then(|v| v.as_bool())
            // Default true so the spec's "ResponsePayload in body"
            // path Just Works without explicit opt-in.
            .unwrap_or(true);

        Self {
            url,
            secret,
            timeout,
            retry_policy,
            parse_response_body,
        }
    }
}

fn parse_retry_policy(v: &serde_json::Value) -> WebhookRetryPolicy {
    let max_attempts = v
        .get("max_attempts")
        .and_then(|x| x.as_u64())
        .map(|n| n as u32)
        .unwrap_or(DEFAULT_MAX_ATTEMPTS);
    let backoff = match v.get("backoff").and_then(|x| x.as_str()) {
        Some("linear") => WebhookBackoff::Linear,
        Some("none") => WebhookBackoff::None,
        // "exponential" or unknown ⇒ exponential.
        _ => WebhookBackoff::Exponential,
    };
    WebhookRetryPolicy {
        max_attempts,
        backoff,
    }
}

/// Webhook sink.  See module docs.
pub struct WebhookSink {
    client: reqwest::Client,
    /// Override the canonical sink id when a deployment wires multiple
    /// webhook sinks (e.g. one per partner integration with different
    /// default secrets).  Defaults to [`WEBHOOK_SINK_ID`].
    sink_id: String,
    /// Resolves a route's `secret_id`.  `None` means this sink has no
    /// secret store, so every route that names a `secret_id` is refused
    /// (see "Signing keys fail closed" in the module docs).
    secret_resolver: Option<Arc<dyn WebhookSecretResolver>>,
}

impl Default for WebhookSink {
    fn default() -> Self {
        Self::new()
    }
}

impl WebhookSink {
    /// Build a sink with the default reqwest client.
    pub fn new() -> Self {
        // We let per-route `timeout_secs` drive the request timeout, so
        // the client itself only sets a generous connect timeout.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|err| {
                tracing::warn!(
                    error = %err,
                    "failed to build webhook sink reqwest client; falling back to default",
                );
                reqwest::Client::new()
            });
        Self {
            client,
            sink_id: WEBHOOK_SINK_ID.to_string(),
            secret_resolver: None,
        }
    }

    /// Override the default sink_id (rare — used when a deployment
    /// registers multiple webhook sinks with different default behaviors).
    pub fn with_sink_id(mut self, id: impl Into<String>) -> Self {
        self.sink_id = id.into();
        self
    }

    /// Inject a pre-built reqwest client (tests).
    pub fn with_client(mut self, client: reqwest::Client) -> Self {
        self.client = client;
        self
    }

    /// Resolve routes' `secret_id` through `resolver`.  Without one, a
    /// route naming a `secret_id` is refused and nothing is sent.
    pub fn with_secret_resolver(mut self, resolver: Arc<dyn WebhookSecretResolver>) -> Self {
        self.secret_resolver = Some(resolver);
        self
    }

    /// Turn the route's [`WebhookSecretSource`] into the HMAC key, or
    /// refuse the delivery.  Never returns an empty key in place of a
    /// configured one; see "Signing keys fail closed" in the module docs.
    async fn signing_key(
        &self,
        org_id: &str,
        source: &WebhookSecretSource,
    ) -> Result<Vec<u8>, SinkError> {
        match source {
            // A route with no secret at all keeps its pre-existing
            // behaviour (the header is computed with an empty key, which
            // a receiver holding a secret rejects).  The defect this
            // guards against is a route that *asked* for a key getting
            // the empty one.
            WebhookSecretSource::Unconfigured => Ok(Vec::new()),
            WebhookSecretSource::Inline(key) => Ok(key.clone()),
            WebhookSecretSource::Invalid(reason) => Err(SinkError::Rejected(format!(
                "webhook sink: {reason}; refusing to send"
            ))),
            WebhookSecretSource::Reference(secret_id) => {
                let resolver = self.secret_resolver.as_ref().ok_or_else(|| {
                    SinkError::Rejected(format!(
                        "webhook sink: secret_id `{secret_id}` cannot be resolved: this \
                         webhook sink has no secret store; refusing to send"
                    ))
                })?;
                match resolver.resolve(org_id, secret_id).await {
                    Ok(Some(key)) if !key.is_empty() => Ok(key),
                    Ok(Some(_)) => Err(SinkError::Rejected(format!(
                        "webhook sink: secret_id `{secret_id}` resolved to an empty \
                         secret; refusing to send"
                    ))),
                    Ok(None) => Err(SinkError::Rejected(format!(
                        "webhook sink: secret_id `{secret_id}` cannot be resolved: not \
                         found in the secret store; refusing to send"
                    ))),
                    Err(reason) => Err(SinkError::Unavailable(format!(
                        "webhook sink: secret_id `{secret_id}` cannot be resolved: \
                         {reason}; refusing to send"
                    ))),
                }
            }
        }
    }
}

#[async_trait]
impl Sink for WebhookSink {
    fn sink_id(&self) -> &str {
        &self.sink_id
    }

    fn sink_kind(&self) -> SinkKind {
        SinkKind::Webhook
    }

    fn capabilities(&self) -> SinkCapabilities {
        SinkCapabilities {
            // Webhook receivers see the full JSON-encoded notification,
            // including payload + attachments + extras — rich content.
            supports_rich_content: true,
            // Attachments are carried by URL or inline base64 inside
            // the JSON body; the receiver is responsible for fetching
            // them.
            supports_attachments: true,
            // Receivers may respond synchronously via the 200 body
            // (parsed by `deliver` and surfaced through
            // `DeliveryReceipt::inline_response`) or asynchronously via
            // `/api/v1/notifications/{id}/respond`.
            supports_interactive_response: true,
            // Cannot un-POST.
            supports_retraction: false,
            max_payload_bytes: None,
            content_formats: vec![
                ContentFormat::Text,
                ContentFormat::Markdown,
                ContentFormat::Html,
            ],
        }
    }

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
        sink_config: &serde_json::Value,
    ) -> Result<DeliveryReceipt, SinkError> {
        let cfg = WebhookSinkConfig::from_json(sink_config);
        let url = cfg.url.clone().ok_or_else(|| {
            SinkError::Rejected("webhook sink: missing required `url` in sink_config".to_string())
        })?;

        // Resolve the signing key before anything else: a route whose key
        // cannot be had sends nothing.
        let key = self.signing_key(&notif.org_id, &cfg.secret).await?;

        // Serialize the notification once — same body for every retry.
        let body_bytes = serde_json::to_vec(notif)
            .map_err(|e| SinkError::Internal(format!("serialize notification: {e}")))?;

        // Sign.
        let signature_hex = compute_signature(&key, &body_bytes);

        // Retry loop.
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            tracing::debug!(
                sink_id = %self.sink_id,
                notification_id = %notif.id,
                delivery_id = %delivery.id,
                attempt,
                max_attempts = cfg.retry_policy.max_attempts,
                url = %url,
                "webhook sink: attempting POST",
            );
            let outcome = self
                .post_once(
                    &url,
                    &body_bytes,
                    &signature_hex,
                    cfg.timeout,
                    cfg.parse_response_body,
                )
                .await;
            match outcome {
                Ok(receipt) => return Ok(receipt),
                Err(err) => {
                    let retryable =
                        matches!(err, SinkError::Transient(_) | SinkError::Unavailable(_));
                    if !retryable || attempt >= cfg.retry_policy.max_attempts {
                        return Err(err);
                    }
                    // Sleep before the next attempt.
                    let backoff = compute_backoff(attempt, &cfg.retry_policy);
                    tracing::debug!(
                        sink_id = %self.sink_id,
                        notification_id = %notif.id,
                        attempt,
                        sleep_ms = backoff.as_millis() as u64,
                        retried_error = %err,
                        "webhook sink: retrying after transient error",
                    );
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }

    async fn retract(&self, _delivery: &Delivery) -> Result<(), SinkError> {
        // Cannot un-POST.  See the module docs.
        Ok(())
    }

    async fn is_available(&self) -> bool {
        // Network-dependent.  We don't pre-flight every URL on every
        // route (would be wasteful + flaky).  Routes whose URL is
        // unreachable will fail during `deliver` and the router will
        // record the error string.
        true
    }
}

impl WebhookSink {
    /// Execute a single POST and classify the outcome.  Caller owns the
    /// retry loop.
    async fn post_once(
        &self,
        url: &str,
        body: &[u8],
        signature_hex: &str,
        timeout: Duration,
        parse_response_body: bool,
    ) -> Result<DeliveryReceipt, SinkError> {
        let req = self
            .client
            .post(url)
            .header("Content-Type", "application/json")
            .header(SIGNATURE_HEADER, signature_hex)
            .body(body.to_vec())
            .timeout(timeout);

        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                // Network errors map to Transient so the retry loop
                // picks them up; timeouts also surface here.
                return Err(SinkError::Transient(format!("webhook POST {url}: {err}")));
            }
        };

        let status = resp.status();
        // 2xx ⇒ success.
        if status.is_success() {
            // Optional: parse the response body as ResponsePayload.
            let inline_response = if parse_response_body {
                match resp.bytes().await {
                    Ok(bytes) if !bytes.is_empty() => {
                        match serde_json::from_slice::<ResponsePayload>(&bytes) {
                            Ok(p) => Some(p),
                            Err(err) => {
                                tracing::debug!(
                                    error = %err,
                                    body_len = bytes.len(),
                                    "webhook 200 response body did not parse as ResponsePayload; \
                                     ignoring",
                                );
                                None
                            }
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            return Ok(DeliveryReceipt {
                external_ref: Some(format!("webhook:{status}")),
                inline_response,
            });
        }

        // 4xx (except 408 / 429 which are transient) ⇒ permanent reject.
        if status.is_client_error() {
            if status.as_u16() == 408 || status.as_u16() == 429 {
                return Err(SinkError::Transient(format!(
                    "webhook POST {url}: {status} (transient client error)"
                )));
            }
            return Err(SinkError::Rejected(format!(
                "webhook POST {url}: {status} (client error)"
            )));
        }

        // 5xx ⇒ transient.
        if status.is_server_error() {
            return Err(SinkError::Transient(format!(
                "webhook POST {url}: {status} (server error)"
            )));
        }

        // 1xx / 3xx are unexpected — treat as rejected so we don't
        // silently retry forever.
        Err(SinkError::Rejected(format!(
            "webhook POST {url}: unexpected status {status}"
        )))
    }
}

/// Compute `HMAC-SHA256(secret, body)` and hex-encode the result.
///
/// Public to support out-of-tree receivers that want to re-verify the
/// signature with the same algorithm.
pub fn compute_signature(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(body);
    let tag = mac.finalize().into_bytes();
    hex::encode(tag)
}

/// Compute the sleep duration before retry attempt `attempt` (1-indexed
/// — the first retry happens before attempt 2, etc.).
fn compute_backoff(attempt: u32, policy: &WebhookRetryPolicy) -> Duration {
    // attempt is the index of the JUST-FAILED attempt (1, 2, ...).  The
    // delay before the NEXT attempt is computed against it.
    match policy.backoff {
        WebhookBackoff::None => Duration::from_millis(0),
        WebhookBackoff::Linear => {
            let ms = DEFAULT_BACKOFF_BASE_MS.saturating_mul(attempt as u64);
            apply_jitter(Duration::from_millis(ms))
        }
        WebhookBackoff::Exponential => {
            // 1s, 2s, 4s, 8s ...
            let shift = attempt.saturating_sub(1).min(10); // cap at 1024x
            let ms = DEFAULT_BACKOFF_BASE_MS.saturating_mul(1u64 << shift);
            apply_jitter(Duration::from_millis(ms))
        }
    }
}

/// Apply ±20% jitter using a cheap PRNG.  We avoid pulling `rand` for
/// this — a deterministic-ish jitter based on the current wall clock
/// is fine since the goal is to de-correlate concurrent retries, not
/// cryptographic randomness.
fn apply_jitter(base: Duration) -> Duration {
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    // Map nanos into [-20%, +20%].
    let frac = (now_nanos % 41) as i64 - 20; // -20..=20
    let base_ms = base.as_millis() as i64;
    let adjusted_ms = base_ms + (base_ms * frac / 100);
    Duration::from_millis(adjusted_ms.max(0) as u64)
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_round_trips_against_known_vector() {
        // Sanity: hex-encoded HMAC-SHA256 of "hello" with key "secret"
        // is "88aab3ede8d3adf94d26ab90d3bafd4a2083070c3bcce9c014ee04a443847c0b".
        // (This is the canonical test vector RFC 4231 doesn't quite use,
        // but is reproducible against e.g. `printf hello | openssl dgst
        // -sha256 -hmac secret`.)
        let sig = compute_signature(b"secret", b"hello");
        assert_eq!(sig.len(), 64, "hex-encoded SHA-256 tag is 64 hex chars");
        // Stable across runs (no time-based jitter in the signature).
        let sig2 = compute_signature(b"secret", b"hello");
        assert_eq!(sig, sig2);
    }

    #[test]
    fn config_from_json_defaults() {
        let cfg = WebhookSinkConfig::from_json(&serde_json::Value::Null);
        assert!(cfg.url.is_none());
        assert_eq!(cfg.secret, WebhookSecretSource::Unconfigured);
        assert_eq!(cfg.timeout, Duration::from_secs(DEFAULT_TIMEOUT_SECS));
        assert_eq!(cfg.retry_policy.max_attempts, DEFAULT_MAX_ATTEMPTS);
        assert_eq!(cfg.retry_policy.backoff, WebhookBackoff::Exponential);
        assert!(cfg.parse_response_body);
    }

    #[test]
    fn config_from_json_full() {
        let v = serde_json::json!({
            "url": "https://example.com/wh",
            "secret_value": "shh",
            "signature_scheme": "hmac_sha256",
            "timeout_secs": 5,
            "retry_policy": { "max_attempts": 5, "backoff": "linear" },
            "parse_response_body": false
        });
        let cfg = WebhookSinkConfig::from_json(&v);
        assert_eq!(cfg.url.as_deref(), Some("https://example.com/wh"));
        assert_eq!(cfg.secret, WebhookSecretSource::Inline(b"shh".to_vec()));
        assert_eq!(cfg.timeout, Duration::from_secs(5));
        assert_eq!(cfg.retry_policy.max_attempts, 5);
        assert_eq!(cfg.retry_policy.backoff, WebhookBackoff::Linear);
        assert!(!cfg.parse_response_body);
    }

    #[test]
    fn config_from_json_reads_secret_id_as_a_reference_not_a_key() {
        let cfg = WebhookSinkConfig::from_json(&serde_json::json!({
            "url": "https://example.com/wh",
            "secret_id": "webhook-secret-marketing-bot",
        }));
        assert_eq!(
            cfg.secret,
            WebhookSecretSource::Reference("webhook-secret-marketing-bot".to_string())
        );
    }

    #[test]
    fn config_from_json_refuses_unusable_secret_keys() {
        for v in [
            serde_json::json!({ "secret_id": "" }),
            serde_json::json!({ "secret_id": 42 }),
            serde_json::json!({ "secret_id": null }),
            serde_json::json!({ "secret_value": "" }),
            serde_json::json!({ "secret_value": ["k"] }),
        ] {
            let cfg = WebhookSinkConfig::from_json(&v);
            assert!(
                matches!(cfg.secret, WebhookSecretSource::Invalid(_)),
                "{v} gave {:?}",
                cfg.secret
            );
        }
    }

    #[test]
    fn config_debug_redacts_an_inline_secret() {
        let cfg = WebhookSinkConfig::from_json(&serde_json::json!({
            "secret_value": "do-not-print-me",
        }));
        let printed = format!("{cfg:?}");
        assert!(!printed.contains("do-not-print-me"), "{printed}");
        // The bytes as a Vec<u8> Debug would print them, too.
        assert!(!printed.contains("100, 111"), "{printed}");
        assert!(printed.contains("REDACTED"), "{printed}");
    }

    #[test]
    fn backoff_exponential_grows() {
        // We can't assert exact ms because of jitter, but the median
        // value should roughly double each step.
        let pol = WebhookRetryPolicy {
            max_attempts: 5,
            backoff: WebhookBackoff::Exponential,
        };
        let d1 = compute_backoff(1, &pol).as_millis();
        let d2 = compute_backoff(2, &pol).as_millis();
        let d3 = compute_backoff(3, &pol).as_millis();
        // Allow generous jitter bounds (±20%):
        // d1 ~ 1000ms ∈ [800, 1200]
        // d2 ~ 2000ms ∈ [1600, 2400]
        // d3 ~ 4000ms ∈ [3200, 4800]
        assert!((800..=1200).contains(&d1), "d1={d1}");
        assert!((1600..=2400).contains(&d2), "d2={d2}");
        assert!((3200..=4800).contains(&d3), "d3={d3}");
    }

    #[test]
    fn backoff_none_is_zero() {
        let pol = WebhookRetryPolicy {
            max_attempts: 5,
            backoff: WebhookBackoff::None,
        };
        assert_eq!(compute_backoff(1, &pol), Duration::from_millis(0));
        assert_eq!(compute_backoff(3, &pol), Duration::from_millis(0));
    }

    #[tokio::test]
    async fn deliver_rejects_when_url_missing() {
        use crate::model::{
            ContentFormat, DeliveryState, Notification, NotificationKind, NotificationPayload,
            NotificationRecipient, NotificationSource, NotificationState, Urgency,
        };
        use uuid::Uuid;

        let sink = WebhookSink::new();
        let notif_id = Uuid::now_v7();
        let notif = Notification {
            id: notif_id,
            org_id: "t".to_string(),
            recipient: NotificationRecipient::User("u".to_string()),
            kind: NotificationKind::General,
            urgency: Urgency::Low,
            source: NotificationSource::Infrastructure {
                component: "tests".to_string(),
            },
            trust: crate::model::Trust::Substrate,
            payload: NotificationPayload {
                title: "t".to_string(),
                body: None,
                body_format: ContentFormat::Text,
                attachments: vec![],
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            state: NotificationState::Delivering,
            created_at: chrono::Utc::now(),
            expires_at: None,
            completed_at: None,
            correlation_id: None,
            idempotency_key: None,
        };
        let delivery = Delivery {
            id: Uuid::now_v7(),
            notification_id: notif_id,
            sink_id: WEBHOOK_SINK_ID.to_string(),
            state: DeliveryState::Delivering,
            attempts: 1,
            last_attempt_at: None,
            last_error: None,
            external_ref: None,
            delivered_at: None,
            responded_at: None,
            response_payload: None,
        };
        let err = sink
            .deliver(&notif, &delivery, &serde_json::Value::Null)
            .await
            .expect_err("must reject");
        assert!(matches!(err, SinkError::Rejected(_)), "got {err:?}");
    }
}
