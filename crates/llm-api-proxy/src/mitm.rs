// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Narrow raw TLS MITM listener for redirected HTTPS TCP connections.
//!
//! This module intentionally implements only the first production replacement
//! slice for mitmproxy: accept a local TCP connection redirected from an HTTPS
//! origin, terminate TLS with process-provided CA material, route HTTP/1.1 or
//! HTTP/2 requests by Host/`:authority`, forward to a configured upstream base
//! URL, optionally route known inference endpoints to a deterministic custom
//! backend, and stream the upstream response back to the client. Unknown and
//! non-LLM provider traffic is forwarded to the original upstream route.
//! The listener also accepts HTTP CONNECT before the TLS handshake, which lets
//! statically linked agents that honor `HTTPS_PROXY` use the same capture path
//! when `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` cannot interpose `connect(2)`.
//! Configured provider hosts are intercepted; other CONNECT targets are carried
//! as opaque TCP tunnels so enabling capture does not break unrelated traffic.
//! A route may name a port ([`route_key`]), and the listener also serves a
//! plain-HTTP/1.1 request, for an endpoint of a launch's own that serves plain
//! HTTP; a plain request that no plain-HTTP route takes is relayed unread.

use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use chrono::Utc;
use futures::{SinkExt, StreamExt, future::poll_fn};
use http::{HeaderName, HeaderValue};
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::broadcast,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        server::{ClientHello, ResolvesServerCert},
        sign::CertifiedKey,
    },
};
use tokio_tungstenite::{
    WebSocketStream, connect_async_tls_with_config,
    tungstenite::{
        Message as WsMessage, client::IntoClientRequest, handshake::server::create_response,
        protocol::Role,
    },
};
use tokio_util::task::TaskTracker;

use ah_account_limits::UsageEndpoint;
use ah_domain_types::monitor_bootstrap::SYNTHETIC_TOOL_USE_ID_PREFIX;

use crate::account_cache::{
    AccountCacheLedger, AccountCredentialRewriter, ActiveAccountCredential, ObservedExchange,
    ResolvedCredential, RewrittenHeaders,
};
use crate::account_limits::AccountLimitRecorder;
use crate::monitor_bootstrap::{self, Interception, MonitorBootstrap, SyntheticResponse};
use crate::notification_injection::response::WebSocketNoter;
use crate::notification_injection::{
    self as notes, LedgerNotes, NoteInjector, NoteWire, ResponseNoteStage, StageOutput,
};
use crate::notification_socket::{
    ExpectedEventData, ExpectedEventRequest, LlmApiCallCache, LlmApiCallData,
};
use crate::question_rewrite::QuestionRewriteStream;
use crate::request_recorder::{CapturedRequest, RequestRecordTee, WireProtocol};
use crate::request_shield::{
    PatternDetectionEvent, RequestShieldRuntime, SecretShieldedEvent, ShieldDecision,
    ShieldDirection, ShieldOutcome,
};
use crate::response_rehydrate::{ResponseRehydrator, StreamingRehydrator};

const MAX_HEADER_BYTES: usize = 64 * 1024;
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const RESPONSE_SUMMARY_BYTES: usize = 64 * 1024;

/// Route for one intercepted origin host.
#[derive(Debug, Clone)]
pub struct MitmRoute {
    /// Original upstream base URL, for example `https://api.anthropic.com`.
    pub upstream_base_url: String,
    /// Optional deterministic backend for known LLM provider endpoints.
    ///
    /// When set, inference requests and provider bootstrap calls required to
    /// reach them are routed here. Only inference requests are recorded as LLM
    /// calls; unknown and unrelated requests continue to `upstream_base_url`.
    pub custom_backend_base_url: Option<String>,
}

/// Who a captured request is attributed to (EP14).
///
/// The capture used to put the PROVIDER HOST in the `LlmApiCall` session
/// field, so nothing downstream could tell which Agent Harbor session or task
/// spent the tokens. The launcher knows both — it is started for one session —
/// and hands them over here; the host now travels in its own field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureAttribution {
    /// The Agent Harbor session the capture process was launched for.
    pub ah_session_id: Option<String>,
    /// The task that session belongs to, when the launcher knew it.
    pub task_id: Option<String>,
    /// The credentials account whose credential the agent presents, when the
    /// launcher selected one (`ah credentials`). Attributes subscription
    /// traffic to the plan it consumes.
    pub credential_account: Option<String>,
}

impl CaptureAttribution {
    /// Read the attribution a launcher exports to the capture process:
    /// `AH_SESSION_ID`, `AH_TASK_ID` and `AH_CREDENTIAL_ACCOUNT`. Empty values
    /// count as unset.
    pub fn from_env() -> Self {
        let read = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
        Self {
            ah_session_id: read("AH_SESSION_ID"),
            task_id: read("AH_TASK_ID"),
            credential_account: read("AH_CREDENTIAL_ACCOUNT"),
        }
    }
}

/// Account-bound credential rewriting, the account-attributed prompt-cache
/// ledger (RAR1; see [`crate::account_cache`]) and the account-attributed
/// limit-header recorder (Account Limits Dashboard AL2). `Default` does none
/// of them: the agent's own headers are forwarded and nothing is recorded.
#[derive(Debug, Clone, Default)]
pub struct AccountCacheCapture {
    /// Replaces the account-bound headers of every forwarded request with the
    /// active credential profile's.
    pub rewriter: Option<Arc<AccountCredentialRewriter>>,
    /// Appends one record per inference exchange, attributed to the
    /// credential that served it.
    pub ledger: Option<Arc<AccountCacheLedger>>,
    /// Records the limit headers of every inference response, attributed to
    /// the credential that served it (Account Limits Dashboard AL2;
    /// [`record_account_limit_headers`]).
    pub limits: Option<Arc<AccountLimitRecorder>>,
}

impl AccountCacheCapture {
    /// The headers to forward upstream and the credential they carry.
    fn rewrite(&self, headers: &[(String, String)]) -> Result<RewrittenHeaders> {
        match &self.rewriter {
            Some(rewriter) => rewriter.rewrite(headers),
            None => Ok((headers.to_vec(), None)),
        }
    }
}

/// One finished inference exchange, for [`record_account_cache_exchange`].
struct AccountCacheExchange<'a> {
    capture: &'a MitmCapture,
    active: Option<&'a ActiveAccountCredential>,
    forwarded_headers: &'a [(String, String)],
    request_body: &'a [u8],
    response_body: &'a [u8],
    retry_after: Option<&'a str>,
}

/// Append an inference exchange to the account cache ledger, when one is
/// configured. The credential is the rewriter's active profile, else the
/// launcher's account, else a redacted fingerprint of the headers that were
/// actually forwarded.
fn record_account_cache_exchange(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    exchange: AccountCacheExchange<'_>,
) {
    let Some(ledger) = context.account_cache.ledger.as_ref().filter(|_| inference_endpoint) else {
        return;
    };
    let attribution = &context.cost_capture.attribution;
    let credential = ResolvedCredential::resolve(
        exchange.active,
        attribution.credential_account.as_deref(),
        exchange.forwarded_headers,
    );
    let session_id = attribution.ah_session_id.as_deref().unwrap_or("mitm-capture");
    if let Err(error) = ledger.record(ObservedExchange {
        session_id,
        credential: &credential,
        origin_host: &exchange.capture.origin_host,
        method: &exchange.capture.method,
        path: &exchange.capture.path,
        status: exchange.capture.status,
        request_body: exchange.request_body,
        response_body: exchange.response_body,
        retry_after: exchange.retry_after,
        latency_ms: exchange.capture.timing.latency_ms,
    }) {
        tracing::warn!(%error, "failed to append the account cache affinity ledger");
    }
}

/// Record the limit headers of an upstream inference response, successful or
/// not, except one that refused the credential (401 or 403;
/// AL-INVALID-FIX) (Account Limits Dashboard AL2, spec § Rank 1), attributed to the
/// account whose credential the request carried: the rewriter's active
/// profile, else the launcher's `--credential-account`. Nothing is recorded
/// without a recorder or an account. The write is spawned off the response
/// path ([`AccountLimitRecorder::record_response`]).
fn record_account_limit_headers<'h>(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    status: u16,
    active: Option<&ActiveAccountCredential>,
    headers: impl IntoIterator<Item = (&'h str, &'h str)>,
) {
    let Some(recorder) = context.account_cache.limits.as_ref().filter(|_| inference_endpoint)
    else {
        return;
    };
    // A response that refused the credential records nothing
    // (`crate::account_limits::response_refuses_credential`; AL-INVALID-FIX).
    if crate::account_limits::response_refuses_credential(status) {
        return;
    }
    if let Some(account) = limit_attributed_account(context, active) {
        recorder.record_response(account, None, headers);
    }
}

/// The account a response's limits are attributed to: the rewriter's active
/// profile (the credential the request actually carried), else the
/// launcher's `--credential-account`.
fn limit_attributed_account<'a>(
    context: &'a MitmProxyContext,
    active: Option<&'a ActiveAccountCredential>,
) -> Option<&'a str> {
    active.map(|credential| credential.id.as_str()).or(context
        .cost_capture
        .attribution
        .credential_account
        .as_deref())
}

/// Record the body of an agent's own usage call (Account Limits Dashboard
/// AL8, spec § Rank 1, "Bodies"): Claude Code's `/api/oauth/usage`, Codex's
/// `/backend-api/wham/usage` or Gemini CLI's `retrieveUserQuota`, matched by
/// host, method and path ([`UsageEndpoint::for_request`]), attributed like
/// the limit headers ([`limit_attributed_account`]).
///
/// Only a successful response is read, and only when `response_summary` holds
/// the whole body (`response_body_bytes` of it; a usage body is a few
/// kilobytes, far below the summary's bound). The body is parsed in memory by
/// [`AccountLimitRecorder::record_usage_body`]; it is never stored.
fn record_account_usage_body(
    context: &MitmProxyContext,
    active: Option<&ActiveAccountCredential>,
    capture: &MitmCapture,
    headers: &http::HeaderMap,
    response_summary: &[u8],
) {
    let Some(recorder) = context.account_cache.limits.as_ref() else {
        return;
    };
    let Some(endpoint) =
        UsageEndpoint::for_request(&capture.origin_host, &capture.method, &capture.path)
    else {
        return;
    };
    if !(200..300).contains(&capture.status) {
        return;
    }
    if !summary_is_whole_body(capture.response_body_bytes, response_summary) {
        tracing::debug!(
            endpoint = endpoint.path(),
            body_bytes = capture.response_body_bytes,
            "account limits: a usage body larger than the response summary is not recorded"
        );
        return;
    }
    let Some(account) = limit_attributed_account(context, active) else {
        return;
    };
    let content_encoding = headers
        .get(http::header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok());
    recorder.record_usage_body(account, endpoint, content_encoding, response_summary);
}

/// Whether a response summary is the whole body of `body_bytes` bytes. Both
/// checks are needed: an overflowed summary is its head, a `\n\n` marker and
/// part of its tail (`ResponseSummary::finish`), and that can come to exactly
/// the body's length while not being the body.
fn summary_is_whole_body(body_bytes: usize, summary: &[u8]) -> bool {
    body_bytes <= RESPONSE_SUMMARY_BYTES && body_bytes == summary.len()
}

/// `(name, value)` pairs of a response header map, skipping values that are
/// not visible ASCII (no limit header is).
/// [`header_pairs`], owned.
fn owned_header_pairs(headers: &http::HeaderMap) -> Vec<(String, String)> {
    header_pairs(headers)
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn header_pairs(headers: &http::HeaderMap) -> impl Iterator<Item = (&str, &str)> {
    headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str(), value)))
}

/// Per-capture-process cost state: the attribution, and the encoder that
/// numbers requests and delta-encodes their prefix fingerprint chains.
#[derive(Debug)]
pub(crate) struct CostCapture {
    pub(crate) attribution: CaptureAttribution,
    encoder: Mutex<ah_llm_cost::ObservationEncoder>,
}

impl CostCapture {
    pub(crate) fn new(attribution: CaptureAttribution) -> Self {
        Self {
            attribution,
            encoder: Mutex::new(ah_llm_cost::ObservationEncoder::new(
                uuid::Uuid::new_v4().to_string(),
            )),
        }
    }

    /// The JSON of the request's cache observation, or empty when the body is
    /// not a prompt this capture can flatten.
    pub(crate) fn observe(
        &self,
        path: &str,
        model: &str,
        request: Option<&serde_json::Value>,
    ) -> Vec<u8> {
        let Some(request) = request else {
            return Vec::new();
        };
        let dialect = ah_llm_cost::UsageDialect::from_path(path);
        let observation = match self.encoder.lock() {
            Ok(mut encoder) => encoder.observe(dialect, model, request),
            Err(_) => return Vec::new(),
        };
        observation
            .and_then(|observation| serde_json::to_vec(&observation).ok())
            .unwrap_or_default()
    }
}

/// Runtime configuration for the raw TLS MITM listener.
///
/// Deliberately **not** `Clone` since TPWI M20. It carries a
/// [`PlaintextArtifactDir`](ah_config_types::monitoring::PlaintextArtifactDir),
/// whose point is that it is not duplicable, and nothing in this workspace ever
/// cloned a config: **every** construction site builds one and hands it straight to
/// [`TlsMitmProxy::bind`] (or, for the remote proxy, to the listener-independent
/// `MitmInterceptor` that `bind` wraps). A derive nobody uses is not worth weakening the
/// capability type for.
///
/// Stated as the property rather than as a count on purpose: the first draft of
/// this comment said "all twelve construction sites", which resolved to thirteen,
/// and a number here drifts with the next test file while the property does not.
pub struct TlsMitmConfig {
    /// Local address to bind. Use port 0 in tests to request an OS-assigned port.
    pub listen_addr: SocketAddr,
    /// PEM path for the local CA certificate trusted by the redirected client.
    pub ca_cert_path: PathBuf,
    /// PEM path for the local CA private key used to issue the listener cert.
    pub ca_key_path: PathBuf,
    /// Explicit origin host routing table.
    pub routes: HashMap<String, MitmRoute>,
    /// Optional CA PEM trusted only by the MITM's upstream HTTP client.
    pub upstream_ca_cert_path: Option<PathBuf>,
    /// Whether the listener advertises HTTP/2 via ALPN. Disable this for clients
    /// whose CONNECT+HTTP/2 streaming behavior is known to wedge the raw MITM.
    pub enable_http2: bool,
    /// Optional in-process metadata sink, used by focused integration tests.
    pub capture_tx: Option<broadcast::Sender<MitmCapture>>,
    /// Optional Agent Harbor event sink. When set, the MITM emits semantic
    /// request-capture events for known inference requests.
    pub event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    /// Optional Outbound Secret Shielding request-path runtime. When set, the
    /// MITM replaces known secret values with their stable placeholders in the
    /// parsed inference request body before relaying it upstream (M1), runs the
    /// pattern/entropy backstop for undeclared secrets (M3), and applies the
    /// `strict`-mode fail-closed gate on unscannable bodies (M3).
    pub request_shield_runtime: Option<Arc<RequestShieldRuntime>>,
    /// Optional Outbound Secret Shielding response-path rehydrator. When set,
    /// the MITM restores placeholders the provider echoes back to their real
    /// secret values before the bytes reach the agent, on both non-streaming and
    /// streaming SSE responses (M2). It shares the session value↔placeholder map
    /// with `request_shield_runtime`, so a request-minted placeholder reverses
    /// exactly.
    pub response_rehydrator: Option<Arc<ResponseRehydrator>>,
    /// Optional OpenTelemetry export of the MITM's LLM spans. When set, every
    /// inference exchange emits a span parented under the session trace, with
    /// shielded prompt/completion content when the session opted in; the
    /// completion is tapped before rehydration
    /// (`specs/OpenTelemetry-Observability-Export.md`).
    pub telemetry: Option<Arc<crate::otel::ProxyTelemetry>>,
    /// Optional `SecretShielded` event sink. When set together with
    /// `request_shield_runtime`, the MITM emits one event per replaced secret for
    /// the request direction.
    pub shield_event_tx: Option<broadcast::Sender<SecretShieldedEvent>>,
    /// Optional pattern-backstop detection sink. When set, the MITM emits one
    /// promotable detection event per undeclared secret the M3 backstop catches.
    pub pattern_event_tx: Option<broadcast::Sender<PatternDetectionEvent>>,
    /// Optional server-owned per-command allowlist shared with an in-process
    /// [`CommandTraceServer`](ah_command_trace_server::CommandTraceServer). When
    /// set (the native SSH-Remote-Sessions path), the MITM response path extracts
    /// the model's `tool_use`/tool-call command(s) and `insert`s them into this
    /// allowlist BEFORE releasing the completing response bytes to the agent — the
    /// happens-before handshake that lets the agent's command-trace shim route
    /// exactly its declared tool command to the remote command-exec service. The
    /// same `Arc` backs the socket the agent's shim consumes from via
    /// `AllowlistMatchConsume`. `None` (ACP path / no routing) leaves the response
    /// path untouched. @spec specs/Proxy-Driven-Command-Routing.md
    pub allowlist: Option<ah_command_trace_server::SharedAllowlist>,
    /// Optional plaintext artifact directory. When set, the MITM writes
    /// per-exchange request/response header files and exact body bytes for
    /// manual inspection under stable numbered filenames.
    ///
    /// TPWI **M20**: this used to be an `Option<PathBuf>`, and both production
    /// callers passed `Some(out_dir.join("plaintext"))` **unconditionally** — so
    /// the writer the grant floor pins off was not even defaulted off. It is now
    /// an [`ah_config_types::monitoring::PlaintextArtifactDir`], whose only
    /// constructor requires the trusted-local witness, so a
    /// `third_party_no_store` session has no value to put here. See that type for
    /// why this is a value rather than a flag.
    pub plaintext_artifacts: Option<ah_config_types::monitoring::PlaintextArtifactDir>,
    /// Optional credential broker. When set, the upstream provider request is
    /// addressed to the broker's loopback port instead of to the provider, and the
    /// broker — running at **its own uid** — injects the provider credential at
    /// egress.
    ///
    /// TPWI **M20** / M19 residual 1. This is the `upstream_request_builder` seam
    /// the ledger names: everything downstream of it (`reqwest::Response`, the SSE
    /// streaming path, the chunked writer) is untouched, which is why the brokered
    /// path is a URL rewrite rather than a second transport.
    pub credential_broker: Option<CredentialBrokerRelay>,
    /// Optional consolidated request-recording tee. When set (the launcher was
    /// given `--agent`/`--request-log`), the transparent MITM path parses each
    /// shielded inference request body for its declared tools and records a
    /// [`CapturedRequest`] into the SAME single
    /// [`RequestRecorder`](crate::request_recorder::RequestRecorder) the mock
    /// path uses, so the real path can refresh the change-point `agent-requests/`
    /// corpus identically. `None` (existing callers) leaves the tee a no-op.
    /// @spec specs/Agent-Request-Fixtures.md
    pub request_record_tee: Option<RequestRecordTee>,
    /// Who captured requests are attributed to (EP14): the Agent Harbor
    /// session, task and credentials account stamped on every `LlmApiCall`.
    /// `Default` attributes nothing, which is what in-process tests want.
    pub capture_attribution: CaptureAttribution,
    /// Account-bound credential rewriting and the account cache-affinity
    /// ledger (RAR1). `Default` forwards the agent's headers and records
    /// nothing.
    pub account_cache: AccountCacheCapture,
    /// The session's first-response `ah agent notifications` bootstrap (Agent
    /// Notification Channel M9; [`crate::monitor_bootstrap`]). When set, the
    /// session's first qualifying Anthropic Messages request is answered with
    /// the synthesized monitor-launch turn instead of being forwarded. Every
    /// MITM folds an already-synthesized turn out of the requests it
    /// forwards, set or not.
    pub monitor_bootstrap: Option<Arc<MonitorBootstrap>>,
    /// The session's Active Proxy response note (Agent Notification Channel
    /// M5; [`crate::notification_injection`]). When set, an inference
    /// response whose request is not in a constrained output mode gets the
    /// session's queued events appended as an Agent Harbor note at a
    /// structured-item boundary. Every MITM folds delivered notes out of the
    /// requests it forwards, set or not.
    pub notification_injector: Option<Arc<NoteInjector>>,
    /// The spend circuit-breaker gate of the session this listener serves
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"): each inference
    /// request is admitted before it is forwarded and settled when it
    /// completes. `None` for a listener whose session is not gated.
    pub spend_gate: Option<Arc<ah_spend_gate::SpendGate>>,
    /// Optional task tracker that owns the per-connection MITM handler
    /// tasks. The caller can `tracker.close()` + `tracker.wait()` after
    /// aborting the accept loop to drain any in-flight TLS exchanges,
    /// guaranteeing that the response-side `event_tx.send(...)` and
    /// `capture_tx.send(...)` finish before the process exits. Without a
    /// tracker, the per-connection tasks are spawned bare onto the tokio
    /// runtime and are killed mid-flight when the runtime is dropped,
    /// silently losing the trailing `LlmRequest` event.
    pub task_tracker: Option<TaskTracker>,
    /// Collection mode (Account Limits Dashboard AL19;
    /// [`crate::collection_mode`]): when set, only the guard's allow-list is
    /// forwarded; every other request, and every `CONNECT` to an unrouted
    /// host, is answered locally with `403` and counted. `None` forwards as
    /// usual.
    pub collection_mode: Option<Arc<crate::collection_mode::CollectionGuard>>,
}

/// Per-request wall-clock + proxy-wait timing measured around a live MITM
/// forward, so the emitted [`LlmApiCallData`] carries real timing rather than
/// zeros (Session-Analytics M0 agent-wait-time capture).
///
/// `request_started_at_ns` / `latency_ms` are measured on the live request path
/// (around the upstream forward). `credential_wait_ms` / `rate_limit_wait_ms`
/// carry any proxy-attributable wait the forward absorbed transparently
/// (credential rotation / 429-529 throttle). The raw TLS MITM forward performs
/// a single upstream send with no such recovery, so those two are `0` there;
/// the fields are plumbed so a path that DOES recover can surface it, and so
/// `ah_analytics::wait_time::decompose` can split model-wait vs proxy-wait
/// end-to-end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestTiming {
    /// Wall-clock at request start (ns since Unix epoch); `0` if uncaptured.
    pub request_started_at_ns: u64,
    /// Total wall-clock the request was outstanding (start → response), ms.
    pub latency_ms: u64,
    /// Proxy-attributable credential-rotation wait absorbed inside the request, ms.
    pub credential_wait_ms: u64,
    /// Proxy-attributable rate-limit-absorb wait absorbed inside the request, ms.
    pub rate_limit_wait_ms: u64,
    /// Wall-clock (ns since the Unix epoch) at which the response's first
    /// piece of usage streamed through (Anthropic `message_start`, the first
    /// chunk carrying a `usage` object); `0` if none was seen. The spending
    /// rate spreads the request's cost from here
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate").
    pub first_usage_at_ns: u64,
}

/// Metadata captured for a completed MITM exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MitmCapture {
    pub origin_host: String,
    pub upstream_url: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub request_body_bytes: usize,
    pub response_body_bytes: usize,
    /// Per-request timing measured on the live forward (M0 agent-wait-time
    /// capture). See [`RequestTiming`]. Defaults to all-zero for construction
    /// sites without a live request context (e.g. WebSocket summaries).
    pub timing: RequestTiming,
    /// The request and response headers the exchange's usage record reads
    /// (LRC-AREQ1): the role hints and the request id, the usage windows.
    /// Empty where no live exchange was seen.
    pub usage_headers: UsageHeaders,
    /// The answer was made by the proxy, not the upstream
    /// ([`ReplayDecision::Answer`]): the usage metrics do not count it as an
    /// upstream response (`specs/Remote-LLM-Proxy-Usage-Metrics.md`
    /// RUM-AREQ2). Nothing else reads it.
    pub local_answer: bool,
}

/// The headers of one exchange its usage record needs
/// (`specs/LLM-Request-Capture.md` LRC-AREQ1), kept apart from the rest so
/// the capture holds no credential header: on the request, the agent's own
/// word on the request's role (`ah_llm_cost::live_usage::classify_request_role`);
/// on the response, the provider's request id and the usage-window headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageHeaders {
    /// The role hints the agent sent.
    pub request: Vec<(String, String)>,
    /// The request id and usage-window headers the provider answered with.
    pub response: Vec<(String, String)>,
}

impl UsageHeaders {
    /// Keep, of a request's and its response's headers, only those a usage
    /// record reads.
    pub fn keep(request: &[(String, String)], response: &[(String, String)]) -> Self {
        use ah_llm_cost::live_usage::{
            ANTHROPIC_BETA_HEADER, CLAUDE_CODE_APP_HEADER, ROLE_HEADERS,
        };
        let request = request
            .iter()
            .filter(|(name, _)| {
                // The headers the role is decided by (the agents' own word,
                // Codex's turn metadata, and the user agent the side-call
                // catalogue matches by; `classify_request_role`, LRC-AREQ1),
                // then the rest a usage record reads.
                ROLE_HEADERS
                    .iter()
                    .chain(&[
                        CLAUDE_CODE_APP_HEADER,
                        // A request's ask for the 1M window
                        // (`ah_llm_cost::occupancy::effective_context_window`)
                        // and the beta set the context breakdown reports (M4).
                        // Not a credential.
                        ANTHROPIC_BETA_HEADER,
                    ])
                    .any(|kept| name.eq_ignore_ascii_case(kept))
            })
            .cloned()
            .collect();
        let response = response
            .iter()
            .filter(|(name, _)| {
                let name = name.to_ascii_lowercase();
                matches!(
                    name.as_str(),
                    "request-id" | "x-request-id" | "openai-request-id"
                ) || name.starts_with("anthropic-ratelimit-unified-")
                    || name.starts_with("x-codex-")
            })
            .cloned()
            .collect();
        Self { request, response }
    }
}

/// A reachable credential broker, as the MITM request path sees it.
///
/// TPWI **M20**. This type is the `upstream_request_builder` seam's whole input:
/// one loopback address plus the relay header names, **carried as data** rather
/// than transcribed here. `ah_credential_broker::relay` owns those names — two
/// literals is how two processes end up disagreeing about a header — so the only
/// constructor reads them from that crate.
///
/// # On a platform with no broker there is no constructor, and that is the point
///
/// [`Self::from_broker_endpoint`] is `#[cfg(unix)]`, because
/// `ah_credential_broker` is: its isolation mechanism is `getuid`/`prctl`/
/// `/proc`/`ptrace`. So on a non-unix target this type exists, has no constructor,
/// and `Option<CredentialBrokerRelay>` can only ever be `None` — the brokered path
/// is **unrepresentable** there rather than silently unchecked. That is the same
/// direction `run_raw_tls_mitm_launch`'s `cfg(not(unix))` branch takes: a platform
/// whose isolation mechanism is absent must not be the platform on which the gate
/// disappears.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CredentialBrokerRelay {
    addr: SocketAddr,
    target_host_header: &'static str,
    operation_header: &'static str,
    operation: &'static str,
    query_refusal_id: &'static str,
}

impl CredentialBrokerRelay {
    /// The only constructor.
    #[cfg(unix)]
    pub fn from_broker_endpoint(endpoint: crate::credential_broker::BrokerEndpoint) -> Self {
        use ah_credential_broker::relay::{RELAY_OPERATION_HEADER, RELAY_TARGET_HOST_HEADER};
        Self {
            addr: endpoint.addr(),
            target_host_header: RELAY_TARGET_HOST_HEADER,
            operation_header: RELAY_OPERATION_HEADER,
            operation: ah_credential_broker::admin::BrokerOperation::ForwardProviderRequest.id(),
            query_refusal_id: ah_credential_broker::relay::RelayRefusal::QueryStringNotPermitted {
                query: String::new(),
            }
            .id(),
        }
    }

    /// The broker's address.
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Rewrite a provider URL onto the broker.
    ///
    /// The provider's **path survives byte for byte** and its host moves into the
    /// relay header, so the broker's allowlist decision — which compares the path
    /// at a segment boundary — is made about the same string the provider will
    /// route on. A rewrite that normalized, trimmed or re-encoded the path would
    /// make the two decisions about different strings, which is the whole mechanism
    /// of a path-traversal bypass.
    ///
    /// A **query string is refused here**, with the broker's own refusal id. The
    /// broker refuses one too, and refusing at the client as well is not a second
    /// check with a second source of truth: it is the same refusal moved *before*
    /// the agent's bytes leave the proxy, because a refusal after the exchange has
    /// started is a refusal after the effect.
    fn rewrite(
        &self,
        upstream: &reqwest::Url,
    ) -> Result<(reqwest::Url, Vec<(&'static str, String)>)> {
        let host = upstream
            .host_str()
            .ok_or_else(|| anyhow!("broker_relay_missing_target_host: upstream URL has no host"))?;
        if let Some(query) = upstream.query().filter(|q| !q.is_empty()) {
            bail!(
                "{id}: the credential broker relays a path, and this request carries a {len}-byte \
                 query string; the provider route cannot be served under a third-party grant by \
                 this build",
                id = self.query_refusal_id,
                len = query.len()
            );
        }
        let url = reqwest::Url::parse(&format!("http://{}{}", self.addr, upstream.path()))
            .context("assemble the broker relay URL")?;
        Ok((
            url,
            vec![
                (self.target_host_header, host.to_string()),
                (self.operation_header, self.operation.to_string()),
            ],
        ))
    }
}

/// Generated local CA material.
#[derive(Clone)]
pub struct GeneratedCa {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

/// The CA signing key must never reach a log (`specs/Remote-LLM-Proxy.md`
/// § Non-goals), so `Debug` shows the certificate and redacts the key.
impl std::fmt::Debug for GeneratedCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedCa")
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"<redacted>")
            .field("cert_der", &self.cert_der)
            .field("key_der", &"<redacted>")
            .finish()
    }
}

/// Generated server certificate material signed by a local CA.
#[derive(Debug, Clone)]
pub struct GeneratedServerCertificate {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

/// Bound raw TLS MITM listener.
pub struct TlsMitmProxy {
    listener: TcpListener,
    interceptor: MitmInterceptor,
    task_tracker: Option<TaskTracker>,
    /// The port an unrouted raw TLS connection is relayed to on the host its
    /// SNI names ([`UNROUTED_TLS_PORT`] unless a test moves it; see
    /// [`handle_tcp_mitm_connection`]).
    unrouted_tls_port: u16,
}

/// The port a raw TLS connection whose SNI names an unrouted host is relayed
/// to. The capture redirects provider HTTPS origins, so the connection was
/// made to port 443 of the host it names.
pub const UNROUTED_TLS_PORT: u16 = 443;

/// What a listener does with a `CONNECT` whose target host has no route.
///
/// The local capture listener ([`TlsMitmProxy`]) carries such targets as
/// opaque TCP tunnels, so enabling capture does not break an agent's
/// unrelated traffic. The remote proxy (`crate::remote`) serves many devices
/// and injects real credentials, so it must not be a general-purpose relay:
/// it refuses unrouted targets without dialing them
/// (`specs/Remote-LLM-Proxy-Trust.md` § Device authentication).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectPolicy {
    /// Relay an unrouted target as an opaque TCP tunnel (local capture).
    TunnelUnrouted,
    /// Refuse an unrouted target with `403` and never dial it (remote proxy).
    DenyUnrouted,
}

/// How a listener answers one `CONNECT` request under a [`ConnectPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectDecision {
    /// The host is routed: answer `200` and intercept the TLS that follows.
    Intercept,
    /// The host is unrouted and the policy tunnels it.
    Tunnel,
    /// The host is unrouted and the policy refuses it.
    Deny,
}

/// Decide a `CONNECT` to `target` (`host:port`) against `routes`.
///
/// Errors when the target is not an authority (`host:port`); the caller
/// answers that without dialing anything.
pub(crate) fn decide_connect(
    routes: &HashMap<String, MitmRoute>,
    target: &str,
    policy: ConnectPolicy,
) -> Result<ConnectDecision> {
    let port = authority_host_and_port(target).1;
    decide_connect_with(
        |host| lookup_route(routes, host, port).is_some(),
        target,
        policy,
    )
}

/// The key a route is stored under: its host, lower-cased and without a
/// trailing dot, and the port when the route names one (`127.0.0.1:8080`,
/// `[::1]:9000`).
///
/// A launch with an endpoint of its own is captured with that endpoint as
/// its upstream, and where the agent is redirected at the network its route
/// covers the endpoint's host and port (specs/LLM-Request-Capture.md § "When
/// capture runs: the default and the opt-outs", HL24). Keying such a route by
/// host and port leaves the host's other ports, and a route for the host
/// alone, as they were.
pub fn route_key(host_or_authority: &str) -> String {
    match authority_host_and_port(host_or_authority) {
        (host, Some(port)) => host_and_port_key(&host, port),
        (host, None) => host,
    }
}

fn host_and_port_key(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Split a `Host` value, a `CONNECT` target or a route's host into the host,
/// lower-cased and without a trailing dot, and the port when one is named.
/// An IPv6 literal with a port is bracketed (`[::1]:9000`, RFC 3986 §3.2.2).
pub(crate) fn authority_host_and_port(authority: &str) -> (String, Option<u16>) {
    let authority = authority.trim();
    let normalize = |host: &str| host.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some((host, tail)) = authority.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        let port = tail.strip_prefix(':').and_then(|port| port.parse().ok());
        return (normalize(host), port);
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => match port.parse() {
            Ok(port) => (normalize(host), Some(port)),
            Err(_) => (normalize(authority), None),
        },
        _ => (normalize(authority), None),
    }
}

/// The route for a request to `host` (as [`authority_host_and_port`] gives
/// it) on `port`: the route keyed by that host and port, else the one keyed
/// by the host alone.
pub(crate) fn lookup_route<'r>(
    routes: &'r HashMap<String, MitmRoute>,
    host: &str,
    port: Option<u16>,
) -> Option<&'r MitmRoute> {
    port.and_then(|port| routes.get(&host_and_port_key(host, port)))
        .or_else(|| routes.get(host))
}

/// Whether any route names `host`, on any port. A connection redirected by
/// its destination address carries no port in its TLS SNI, so it is
/// intercepted when its host has a route and the request inside is routed by
/// its `Host`.
fn route_host_is_routed(routes: &HashMap<String, MitmRoute>, host: &str) -> bool {
    routes.keys().any(|key| authority_host_and_port(key).0 == host)
}

/// Whether `route` forwards to a plain-HTTP upstream. Only such a route takes
/// a plain-HTTP request; a provider's production route (HTTPS) does not, so a
/// plain request is never upgraded to a provider.
fn route_upstream_is_plain_http(route: &MitmRoute) -> bool {
    reqwest::Url::parse(&route.upstream_base_url).is_ok_and(|url| url.scheme() == "http")
}

/// [`decide_connect`] for a listener whose routed hosts are not a
/// [`MitmRoute`] table: `is_routed` answers for the target's normalized host
/// ([`connect_authority_host`]). The SaaS connector egress broker
/// (`crate::connector_broker`) routes exactly the hosts its bound connectors
/// allow, under [`ConnectPolicy::DenyUnrouted`].
pub(crate) fn decide_connect_with(
    is_routed: impl Fn(&str) -> bool,
    target: &str,
    policy: ConnectPolicy,
) -> Result<ConnectDecision> {
    let host = connect_authority_host(target)
        .ok_or_else(|| anyhow!("CONNECT target is not host:port: {}", target))?;
    Ok(if is_routed(&host) {
        ConnectDecision::Intercept
    } else {
        match policy {
            ConnectPolicy::TunnelUnrouted => ConnectDecision::Tunnel,
            ConnectPolicy::DenyUnrouted => ConnectDecision::Deny,
        }
    })
}

/// The listener-independent half of the raw TLS MITM: the interception TLS
/// acceptor (one SAN certificate for every routed host) and the shared
/// per-connection context (routes, upstream client, capture sinks).
///
/// [`TlsMitmProxy`] wraps one around its own TCP listener. The remote proxy
/// (`crate::remote`) wraps one around its TLS-first listener and hands it only
/// the streams it has already authenticated, so both listeners share one
/// request path (and the credential rewriting on it).
#[derive(Clone)]
pub(crate) struct MitmInterceptor {
    acceptor: TlsAcceptor,
    context: MitmProxyContext,
}

impl MitmInterceptor {
    /// Build an interceptor from `config`, reading the CA from its paths.
    ///
    /// `listen_addr` and `task_tracker` belong to the listener and are not
    /// read here.
    pub(crate) fn from_config(config: TlsMitmConfig) -> Result<Self> {
        if config.routes.is_empty() {
            bail!("raw TLS MITM requires at least one route");
        }
        let ca_cert_pem = std::fs::read_to_string(&config.ca_cert_path)
            .with_context(|| format!("read CA cert {}", config.ca_cert_path.display()))?;
        let ca_key_pem = std::fs::read_to_string(&config.ca_key_path)
            .with_context(|| format!("read CA key {}", config.ca_key_path.display()))?;
        Self::from_config_with_ca(config, &ca_cert_pem, &ca_key_pem)
    }

    /// Build an interceptor from `config` and CA material the caller has
    /// already read and checked; `config`'s CA paths are not read.
    pub(crate) fn from_config_with_ca(
        config: TlsMitmConfig,
        ca_cert_pem: &str,
        ca_key_pem: &str,
    ) -> Result<Self> {
        if config.routes.is_empty() {
            bail!("raw TLS MITM requires at least one route");
        }

        // One name per host: a route with a port and the host's own route
        // share a certificate name.
        let mut subject_names = config
            .routes
            .keys()
            .map(|host| authority_host_and_port(host).0)
            .collect::<Vec<_>>();
        subject_names.sort();
        subject_names.dedup();
        let tls_config =
            single_ca_server_config(ca_cert_pem, ca_key_pem, &subject_names, config.enable_http2)?;

        let http_client = build_upstream_client(config.upstream_ca_cert_path.as_deref())?;
        // The writer is constructed from a value whose only producer requires the
        // trusted-local witness, so a `third_party_no_store` session cannot reach
        // `PlaintextRecorder::new` at all — see
        // `ah_config_types::monitoring::PlaintextArtifactDir`. Note the position:
        // `PlaintextRecorder::new` is what calls `create_dir_all`, so the capability
        // check is upstream of the directory's creation rather than beside it.
        let plaintext_recorder = match config.plaintext_artifacts.as_ref() {
            Some(resolved) => Some(Arc::new(PlaintextRecorder::new(
                resolved.dir().to_path_buf(),
                resolved.max_bytes(),
                resolved.removes_recorded_exchanges(),
            )?)),
            None => None,
        };

        Ok(Self {
            acceptor: TlsAcceptor::from(Arc::new(tls_config)),
            context: MitmProxyContext {
                routes: Arc::new(
                    config
                        .routes
                        .into_iter()
                        .map(|(host, route)| (route_key(&host), route))
                        .collect(),
                ),
                http_client,
                upstream_ca_cert_path: config.upstream_ca_cert_path.clone(),
                capture_tx: config.capture_tx,
                event_tx: config.event_tx,
                request_shield_runtime: config.request_shield_runtime,
                response_rehydrator: config.response_rehydrator,
                telemetry: config.telemetry,
                shield_event_tx: config.shield_event_tx,
                pattern_event_tx: config.pattern_event_tx,
                expected_tools: Arc::new(Mutex::new(HashMap::new())),
                completed_tools: Arc::new(Mutex::new(HashSet::new())),
                consumed_codex_collaboration_messages: Arc::new(Mutex::new(HashMap::new())),
                allowlist: config.allowlist,
                plaintext_recorder,
                credential_broker: config.credential_broker,
                request_record_tee: config.request_record_tee,
                cost_capture: Arc::new(CostCapture::new(config.capture_attribution)),
                account_cache: config.account_cache,
                notification_injector: config.notification_injector,
                question_rewriter: None,
                spend_gate: config.spend_gate,
                recorded_notes: None,
                monitor_bootstrap: config.monitor_bootstrap,
                pin_upstream_origin: false,
                tunnel_host: None,
                upstream_hooks: None,
                collection_mode: config.collection_mode,
                overload_policy: crate::overload::OverloadPolicy::default(),
                overload_sequences: crate::overload_sequence::OverloadHoldSequences::default(),
                agent_overload_timing: None,
                manager_feed: None,
                prefix_normalization: None,
                monitors: crate::traffic_capture::ExchangeMonitors::default(),
                context_holder: None,
                agent_config_delivery: None,
            },
        })
    }

    /// Build an interceptor whose TLS listener signs leaf certificates with
    /// whichever of `cas` the connection's upstream host falls under, rather
    /// than one CA for every routed host (decision Q113, "per-host CA
    /// selection"; `specs/Remote-LLM-Proxy-Trust.md` § Per-host CA
    /// selection).
    ///
    /// `cas` is `(cert_pem, key_pem)` pairs, highest priority first. For each
    /// one, this issues a leaf naming exactly the routed hosts that CA's
    /// **own** name-constraints extension permits (not a caller-supplied
    /// list of hosts: a narrowly-scoped CA can never be made to sign outside
    /// what its certificate already permits). A routed host that no `ca`
    /// permits gets no certificate from this constructor; the TLS handshake
    /// for it fails closed rather than silently falling back to an
    /// unconstrained CA. A caller that wants a catch-all for hosts no named
    /// CA covers supplies one — unconstrained or otherwise — as `cas`'s last
    /// entry explicitly.
    ///
    /// Unlike [`Self::from_config_with_ca`], which signs one certificate
    /// naming every routed host under one CA, this resolves the certificate
    /// per connection by the TLS ClientHello's SNI, because two CAs can never
    /// share one certificate.
    pub(crate) fn from_config_with_cas(
        config: TlsMitmConfig,
        cas: &[(String, String)],
    ) -> Result<Self> {
        if config.routes.is_empty() {
            bail!("raw TLS MITM requires at least one route");
        }

        // One name per host: a route with a port and the host's own route
        // share a certificate name.
        let mut subject_names = config
            .routes
            .keys()
            .map(|host| authority_host_and_port(host).0)
            .collect::<Vec<_>>();
        subject_names.sort();
        subject_names.dedup();
        let tls_config = multi_ca_server_config(&subject_names, cas, config.enable_http2)?;

        let http_client = build_upstream_client(config.upstream_ca_cert_path.as_deref())?;
        // See the identical comment in `from_config_with_ca`.
        let plaintext_recorder = match config.plaintext_artifacts.as_ref() {
            Some(resolved) => Some(Arc::new(PlaintextRecorder::new(
                resolved.dir().to_path_buf(),
                resolved.max_bytes(),
                resolved.removes_recorded_exchanges(),
            )?)),
            None => None,
        };

        Ok(Self {
            acceptor: TlsAcceptor::from(Arc::new(tls_config)),
            context: MitmProxyContext {
                routes: Arc::new(
                    config
                        .routes
                        .into_iter()
                        .map(|(host, route)| (route_key(&host), route))
                        .collect(),
                ),
                http_client,
                upstream_ca_cert_path: config.upstream_ca_cert_path.clone(),
                capture_tx: config.capture_tx,
                event_tx: config.event_tx,
                request_shield_runtime: config.request_shield_runtime,
                response_rehydrator: config.response_rehydrator,
                telemetry: config.telemetry,
                shield_event_tx: config.shield_event_tx,
                pattern_event_tx: config.pattern_event_tx,
                expected_tools: Arc::new(Mutex::new(HashMap::new())),
                completed_tools: Arc::new(Mutex::new(HashSet::new())),
                consumed_codex_collaboration_messages: Arc::new(Mutex::new(HashMap::new())),
                allowlist: config.allowlist,
                plaintext_recorder,
                credential_broker: config.credential_broker,
                request_record_tee: config.request_record_tee,
                cost_capture: Arc::new(CostCapture::new(config.capture_attribution)),
                account_cache: config.account_cache,
                notification_injector: config.notification_injector,
                question_rewriter: None,
                spend_gate: config.spend_gate,
                recorded_notes: None,
                monitor_bootstrap: config.monitor_bootstrap,
                pin_upstream_origin: false,
                tunnel_host: None,
                upstream_hooks: None,
                collection_mode: config.collection_mode,
                overload_policy: crate::overload::OverloadPolicy::default(),
                overload_sequences: crate::overload_sequence::OverloadHoldSequences::default(),
                agent_overload_timing: None,
                manager_feed: None,
                prefix_normalization: None,
                monitors: crate::traffic_capture::ExchangeMonitors::default(),
                context_holder: None,
                agent_config_delivery: None,
            },
        })
    }

    /// See [`TlsMitmProxy::with_question_rewriter`].
    #[must_use]
    pub(crate) fn with_question_rewriter(
        mut self,
        rewriter: Arc<crate::question_rewrite::QuestionRewriter>,
    ) -> Self {
        self.context.question_rewriter = Some(rewriter);
        self
    }

    /// See [`TlsMitmProxy::fold_notes_recorded_in`].
    #[must_use]
    pub(crate) fn fold_notes_recorded_in(mut self, ledger: impl Into<std::path::PathBuf>) -> Self {
        self.context.recorded_notes = Some(Arc::new(LedgerNotes::read_only(ledger)));
        self
    }

    /// Absorb provider overloads of OpenAI Responses inference requests under
    /// `policy` instead of the default ([`crate::overload::OverloadPolicy`]).
    #[must_use]
    pub(crate) fn with_overload_policy(mut self, policy: crate::overload::OverloadPolicy) -> Self {
        self.context.overload_policy = policy;
        self
    }

    /// Bound the Responses WebSocket's overload hold by the session's agent
    /// overload timing record ([`TlsMitmProxy::with_agent_overload_timing`]).
    #[must_use]
    pub(crate) fn with_agent_overload_timing(
        mut self,
        timing: Option<Arc<ah_domain_types::overload_timing::AgentOverloadTimingSpec>>,
    ) -> Self {
        self.context.agent_overload_timing = timing;
        self
    }

    /// Keep this interceptor's held overload sequences in `sequences`.
    pub(crate) fn with_overload_sequences(
        mut self,
        sequences: crate::overload_sequence::OverloadHoldSequences,
    ) -> Self {
        self.context.overload_sequences = sequences;
        self
    }

    /// Answer the Manager baseline's journal-feed turns, or observe a fork's
    /// first turn, as `stage` says ([`crate::manager_feed`]).
    #[must_use]
    pub(crate) fn with_manager_feed(mut self, stage: Arc<crate::manager_feed::FeedStage>) -> Self {
        self.context.manager_feed = Some(stage);
        self
    }

    /// Deliver Shared Agent Configuration through this listener's responses,
    /// as `stage` says ([`crate::agent_config_delivery`]).
    #[must_use]
    pub(crate) fn with_agent_config_delivery(
        mut self,
        stage: Arc<crate::agent_config_delivery::AgentConfigDelivery>,
    ) -> Self {
        self.context.agent_config_delivery = Some(stage);
        self
    }

    /// Rewrite the Manager forks' unstable prefix details back to their
    /// baseline's, as `stage` says ([`crate::prefix_normalization`]).
    #[must_use]
    pub(crate) fn with_prefix_normalization(
        mut self,
        stage: Arc<crate::prefix_normalization::PrefixNormalizer>,
    ) -> Self {
        self.context.prefix_normalization = Some(stage);
        self
    }

    /// Observe every exchange of this listener with `monitors` (the AHR
    /// traffic capture, HD-AREQ5, and the session-silence watch, HD-AREQ2).
    #[must_use]
    pub(crate) fn with_exchange_monitors(
        mut self,
        monitors: crate::traffic_capture::ExchangeMonitors,
    ) -> Self {
        self.context.monitors = monitors;
        self
    }

    /// Keep the latest request bodies in `holder` (LRC-AREQ4).
    #[must_use]
    pub(crate) fn with_context_holder(
        mut self,
        holder: Arc<crate::context_breakdown::ContextHolder>,
    ) -> Self {
        self.context.context_holder = Some(holder);
        self
    }

    /// Refuse, without dialing, every request whose upstream URL is not on
    /// its route's own origin (see [`ensure_route_origin`]).
    pub(crate) fn pin_upstream_origin(mut self) -> Self {
        self.context.pin_upstream_origin = true;
        self
    }

    /// The routing table, keyed by normalized origin host.
    pub(crate) fn routes(&self) -> &HashMap<String, MitmRoute> {
        &self.context.routes
    }

    /// Serve the tunnel of an intercepted `CONNECT` to `host`: terminate the
    /// client's TLS on the interception certificate and serve the HTTP/1.1
    /// or HTTP/2 requests inside it.
    ///
    /// The tunnel is bound to `host`: a TLS SNI naming another host closes
    /// the connection, and a request whose `Host` / `:authority` names
    /// another host is answered `421` without being forwarded.
    ///
    /// Every request in the tunnel goes upstream through `hooks` (see
    /// [`UpstreamRequestHooks`]).
    pub(crate) async fn serve_connect_tunnel<S>(
        &self,
        stream: S,
        host: &str,
        hooks: Arc<dyn UpstreamRequestHooks>,
    ) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut context = self.context.clone();
        context.tunnel_host = Some(normalize_host(host));
        context.upstream_hooks = Some(hooks);
        handle_raw_tls_connection(stream, self.acceptor.clone(), context).await
    }

    /// Serve one HTTP/1.1 request the caller has already read from `stream`
    /// and addressed: its `host` names the routed origin and its `target` is
    /// the origin-form path to forward. The response is written to `stream`.
    /// The request goes upstream through `hooks`.
    pub(crate) async fn serve_http11_request<S>(
        &self,
        stream: &mut S,
        request: RawHttpRequest,
        hooks: Arc<dyn UpstreamRequestHooks>,
    ) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut context = self.context.clone();
        context.upstream_hooks = Some(hooks);
        handle_http11_request(stream, request, context).await
    }
}

impl TlsMitmProxy {
    /// Bind a MITM listener and prepare a single SAN certificate for all
    /// configured route hosts.
    pub async fn bind(config: TlsMitmConfig) -> Result<Self> {
        let listen_addr = config.listen_addr;
        let task_tracker = config.task_tracker.clone();
        let interceptor = MitmInterceptor::from_config(config)?;
        let listener = TcpListener::bind(listen_addr)
            .await
            .with_context(|| format!("bind MITM listener {}", listen_addr))?;

        Ok(Self {
            listener,
            interceptor,
            task_tracker,
            unrouted_tls_port: UNROUTED_TLS_PORT,
        })
    }

    /// [`Self::bind`] with CA material the caller holds in memory:
    /// `config.ca_cert_path` and `config.ca_key_path` are not read, so the
    /// signing key never needs a file (RLP-AREQ3,
    /// `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody).
    pub async fn bind_with_ca(
        config: TlsMitmConfig,
        ca_cert_pem: &str,
        ca_key_pem: &str,
    ) -> Result<Self> {
        let listen_addr = config.listen_addr;
        let listener = TcpListener::bind(listen_addr)
            .await
            .with_context(|| format!("bind MITM listener {}", listen_addr))?;
        Self::with_listener_and_ca(config, listener, ca_cert_pem, ca_key_pem)
    }

    /// [`Self::bind_with_ca`] on a listener the caller already holds
    /// (`config.listen_addr` is not used): one bound by another process and
    /// inherited, for a wrapper whose sandbox refuses it every `bind(2)`
    /// (MACSB-AREQ2, `specs/Sandboxing/Local-Sandboxing-on-macOS.md`).
    pub fn with_listener_and_ca(
        config: TlsMitmConfig,
        listener: TcpListener,
        ca_cert_pem: &str,
        ca_key_pem: &str,
    ) -> Result<Self> {
        let task_tracker = config.task_tracker.clone();
        let interceptor = MitmInterceptor::from_config_with_ca(config, ca_cert_pem, ca_key_pem)?;
        Ok(Self {
            listener,
            interceptor,
            task_tracker,
            unrouted_tls_port: UNROUTED_TLS_PORT,
        })
    }

    /// [`Self::bind_with_ca`], but resolving the leaf certificate per
    /// connection among several CAs instead of signing every routed host
    /// under one (decision Q113, "per-host CA selection"; see
    /// [`MitmInterceptor::from_config_with_cas`]).
    pub async fn bind_with_cas(config: TlsMitmConfig, cas: &[(String, String)]) -> Result<Self> {
        let listen_addr = config.listen_addr;
        let task_tracker = config.task_tracker.clone();
        let interceptor = MitmInterceptor::from_config_with_cas(config, cas)?;
        let listener = TcpListener::bind(listen_addr)
            .await
            .with_context(|| format!("bind MITM listener {}", listen_addr))?;

        Ok(Self {
            listener,
            interceptor,
            task_tracker,
            unrouted_tls_port: UNROUTED_TLS_PORT,
        })
    }

    /// Relay a raw TLS connection whose SNI names an unrouted host to `port`
    /// of that host instead of [`UNROUTED_TLS_PORT`]. Tests use it to stand a
    /// local TLS server in for the other host.
    #[must_use]
    pub fn with_unrouted_tls_port(mut self, port: u16) -> Self {
        self.unrouted_tls_port = port;
        self
    }

    /// Return the actual local address. This is useful when binding port 0.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Fold out of replayed model turns the Agent Harbor notes the session's
    /// ledger at `ledger` records (read-only), for a proxy handed no note spec
    /// (Agent Notification Channel M5): an earlier launch of the session may
    /// have delivered notes its agent now replays. Note-shaped text the ledger
    /// does not record stays the model's own. A proxy with a note spec folds
    /// by its injector's own ledger, and this is not consulted.
    #[must_use]
    pub fn fold_notes_recorded_in(mut self, ledger: impl Into<std::path::PathBuf>) -> Self {
        self.interceptor = self.interceptor.fold_notes_recorded_in(ledger);
        self
    }

    /// Rewrite the session's blocking question tool calls into asynchronous
    /// submissions (`specs/Active-Proxy.md` § "Asynchronous question
    /// rewrite", AP-AREQ1). Off unless this is called.
    #[must_use]
    pub fn with_question_rewriter(
        mut self,
        rewriter: Arc<crate::question_rewrite::QuestionRewriter>,
    ) -> Self {
        self.interceptor = self.interceptor.with_question_rewriter(rewriter);
        self
    }

    /// Absorb provider overloads of OpenAI Responses inference requests under
    /// `policy` instead of [`crate::overload::OverloadPolicy::default`]
    /// (`specs/Halt-Discovery.md` § "Provider overload absorption").
    #[must_use]
    pub fn with_overload_policy(mut self, policy: crate::overload::OverloadPolicy) -> Self {
        self.interceptor = self.interceptor.with_overload_policy(policy);
        self
    }

    /// Take the agent's timers from the session's agent overload timing
    /// record, which the launcher resolved from the agent capability record
    /// (`ah_domain_types::overload_timing`): on the Responses WebSocket the
    /// overload hold ends a margin before the record's stream-idle timer,
    /// for a connection whose `User-Agent` names a version the record
    /// measured; any other connection keeps the configured deadline
    /// (`specs/Halt-Discovery.md` → "The deadline").
    #[must_use]
    pub fn with_agent_overload_timing(
        mut self,
        timing: Option<Arc<ah_domain_types::overload_timing::AgentOverloadTimingSpec>>,
    ) -> Self {
        self.interceptor = self.interceptor.with_agent_overload_timing(timing);
        self
    }

    /// Keep this listener's held overload sequences
    /// (`crate::overload_sequence`) in `sequences`, which the notification
    /// socket's provider prober reads too
    /// ([`crate::overload_probe::OverloadProber`]): the socket is bound
    /// before the listener, so the two share sequences made beforehand.
    #[must_use]
    pub fn with_overload_sequences(
        mut self,
        sequences: crate::overload_sequence::OverloadHoldSequences,
    ) -> Self {
        self.interceptor = self.interceptor.with_overload_sequences(sequences);
        self
    }

    /// Enable the Manager proxy-fed baseline's feed stage for this session
    /// (`specs/Active-Proxy.md` § "Journal-feed turns (Manager proxy-fed
    /// baseline)"): a baseline's own journal-feed turns are answered with the
    /// fixed reply, and a fork's first turn advances the baseline's cache
    /// record. Without it every request is forwarded.
    #[must_use]
    pub fn with_manager_feed(mut self, stage: Arc<crate::manager_feed::FeedStage>) -> Self {
        self.interceptor = self.interceptor.with_manager_feed(stage);
        self
    }

    /// Enable Shared Agent Configuration's proxy delivery for this session
    /// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md`): Antigravity
    /// CLI's `listExperiments` answers are relayed with its rule flag turned
    /// on, and the read injection replaces the model's turn with read calls
    /// of the files due, when `stage`'s spec asks for them. Without it no
    /// response is edited for agent configuration.
    #[must_use]
    pub fn with_agent_config_delivery(
        mut self,
        stage: Arc<crate::agent_config_delivery::AgentConfigDelivery>,
    ) -> Self {
        self.interceptor = self.interceptor.with_agent_config_delivery(stage);
        self
    }

    /// Enable the Manager forks' prefix-normalization stage for this session
    /// (`specs/Active-Proxy.md` § "Prefix normalization (Manager forks)"):
    /// the details its spec names are rewritten back to the baseline's before
    /// a request is forwarded, each rewrite recorded in the stage's ledger.
    /// Without it no request is rewritten.
    #[must_use]
    pub fn with_prefix_normalization(
        mut self,
        stage: Arc<crate::prefix_normalization::PrefixNormalizer>,
    ) -> Self {
        self.interceptor = self.interceptor.with_prefix_normalization(stage);
        self
    }

    /// Observe every exchange of this listener: publish it, redacted, as LLM
    /// traffic for the session's AHR file (`specs/Halt-Discovery.md` § "LLM
    /// traffic capture in AHR"), and/or watch the session for silence
    /// (§ "Session silence detection"). Both need the notification socket's
    /// event channel; without one there is nobody to publish to.
    #[must_use]
    pub fn with_exchange_monitors(
        mut self,
        monitors: crate::traffic_capture::ExchangeMonitors,
    ) -> Self {
        self.interceptor = self.interceptor.with_exchange_monitors(monitors);
        self
    }

    /// Keep, in memory only, the body of this listener's latest completed
    /// `main` request and of the one in flight, in `holder`, for the on-demand
    /// context breakdown (`specs/LLM-Request-Capture.md` LRC-AREQ4). The
    /// capture wrapper serves the holder on an owner-only channel
    /// (`crate::context_breakdown::local`).
    #[must_use]
    pub fn with_context_holder(
        mut self,
        holder: Arc<crate::context_breakdown::ContextHolder>,
    ) -> Self {
        self.interceptor = self.interceptor.with_context_holder(holder);
        self
    }

    /// Run the listener until its task is cancelled or the listener errors.
    pub async fn run(self) -> Result<()> {
        loop {
            let (stream, peer_addr) = self.listener.accept().await?;
            let acceptor = self.interceptor.acceptor.clone();
            let context = self.interceptor.context.clone();
            let unrouted_tls_port = self.unrouted_tls_port;

            let connection_task = async move {
                if let Err(error) =
                    handle_tcp_mitm_connection(stream, acceptor, context, unrouted_tls_port).await
                {
                    tracing::warn!(%peer_addr, %error, "raw TLS MITM connection failed");
                }
            };

            match &self.task_tracker {
                Some(tracker) => {
                    tracker.spawn(connection_task);
                }
                None => {
                    tokio::spawn(connection_task);
                }
            }
        }
    }
}

/// One connection to the local listener: a `CONNECT` request, or a raw TLS
/// connection the command-trace shim redirected here.
///
/// The shim redirects by destination address, and several host names can
/// share one address (Copilot CLI's `api.individual.githubcopilot.com` and
/// `api.githubcopilot.com`), so a redirected connection may be for a host
/// that has no route. Such a connection is routed by its TLS SNI, not by the
/// address it was made to: one whose SNI names a routed host is intercepted
/// under that host's certificate; one whose SNI names an unrouted host is
/// relayed unopened to that host (`unrouted_tls_port`), exactly as a
/// `CONNECT` to an unrouted host is tunnelled
/// ([`ConnectPolicy::TunnelUnrouted`]), so the client completes TLS with the
/// host's own certificate instead of failing on the listener's. Collection
/// mode forwards nothing it cannot inspect and refuses it instead.
async fn handle_tcp_mitm_connection(
    stream: TcpStream,
    acceptor: TlsAcceptor,
    context: MitmProxyContext,
    unrouted_tls_port: u16,
) -> Result<()> {
    // One deadline covers every byte read before the connection is routed:
    // the prefix below and the ClientHello after it. A client that connects
    // and sends nothing (or too little) is closed when it passes.
    let deadline = tokio::time::Instant::now() + FIRST_BYTES_DEADLINE;
    const CONNECT_PREFIX: &[u8] = b"CONNECT ";
    let mut prefix = [0_u8; CONNECT_PREFIX.len()];
    // Enough bytes to decide: the whole prefix, or bytes that already cannot
    // begin one (a TLS record starts with 0x16).
    let read = peek_until(
        &stream,
        &mut prefix,
        deadline,
        "the connection's first bytes",
        |bytes| !CONNECT_PREFIX.starts_with(bytes),
    )
    .await?;
    if prefix[..read].starts_with(CONNECT_PREFIX) {
        return handle_connect_proxy_connection(stream, acceptor, context).await;
    }
    // A TLS record starts with 0x16; an HTTP request line with its method.
    if prefix[..read].first().is_some_and(u8::is_ascii_alphabetic) {
        return handle_plain_http_connection(stream, context, deadline).await;
    }

    if let Some(sni) = peek_client_hello_sni(&stream, deadline).await? {
        let host = normalize_host(&sni);
        if !route_host_is_routed(&context.routes, &host) {
            if let Some(guard) = &context.collection_mode {
                guard.refuse_connect(&host);
                return Ok(());
            }
            return relay_unrouted_tls(stream, &host, unrouted_tls_port).await;
        }
    }

    handle_raw_tls_connection(stream, acceptor, context).await
}

/// One plain-HTTP/1.1 request on the local listener: an endpoint of a
/// launch's own that serves plain HTTP, such as a local backend, is captured
/// like any other (specs/LLM-Request-Capture.md § "When capture runs: the
/// default and the opt-outs": "A plain-HTTP endpoint, such as a local
/// backend, is proxied the same way").
///
/// The request comes from an environment proxy (`HTTP_PROXY`), with an
/// absolute-form target (RFC 9112 §3.2.2), or from a connection redirected by
/// its destination, with an origin-form target and a `Host`. Its host and
/// port (80 when none is named) are read without consuming anything. When a
/// route with a plain-HTTP upstream takes them, the request is served as a
/// routed request and captured. Otherwise it is relayed unread to that host
/// and port, as an unrouted `CONNECT` is tunnelled, so the agent's other
/// plain-HTTP traffic still works; collection mode refuses it instead.
async fn handle_plain_http_connection(
    mut stream: TcpStream,
    context: MitmProxyContext,
    deadline: tokio::time::Instant,
) -> Result<()> {
    let mut head = vec![0_u8; MAX_HEADER_BYTES];
    let read = peek_until(
        &stream,
        &mut head,
        deadline,
        "a plain HTTP request's head",
        |bytes| find_header_end(bytes).is_some(),
    )
    .await?;
    let (host, port) = plain_http_request_authority(&head[..read])
        .ok_or_else(|| anyhow!("plain HTTP request names no host"))?;
    let port = port.unwrap_or(80);
    let routed =
        lookup_route(&context.routes, &host, Some(port)).is_some_and(route_upstream_is_plain_http);
    if !routed {
        if let Some(guard) = &context.collection_mode {
            guard.refuse_connect(&host);
            return Ok(());
        }
        return relay_unrouted(stream, &host, port, "plain HTTP").await;
    }
    let mut request = read_http11_request(&mut stream).await?;
    request.target = origin_form_target(&request.target);
    request.host = host_and_port_key(&host, port);
    handle_http11_request(&mut stream, request, context).await
}

/// The host and port a plain-HTTP request head names: the authority of an
/// absolute-form `http://` target, else its `Host` header.
fn plain_http_request_authority(head: &[u8]) -> Option<(String, Option<u16>)> {
    let end = find_header_end(head)?;
    let text = std::str::from_utf8(&head[..end]).ok()?;
    let mut lines = text.split("\r\n");
    let target = lines.next()?.split_whitespace().nth(1)?;
    if let Some(rest) = target.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        return (!authority.is_empty()).then(|| authority_host_and_port(authority));
    }
    lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("host"))
        .map(|(_, value)| authority_host_and_port(value))
        .filter(|(host, _)| !host.is_empty())
}

/// Relay a connection of `kind`, unread, to `port` of `host`.
async fn relay_unrouted(
    mut downstream: TcpStream,
    host: &str,
    port: u16,
    kind: &str,
) -> Result<()> {
    let mut upstream = TcpStream::connect((host, port))
        .await
        .with_context(|| format!("connect unrouted {kind} host {host}:{port}"))?;
    tokio::io::copy_bidirectional(&mut downstream, &mut upstream)
        .await
        .with_context(|| format!("relay unrouted {kind} connection to {host}:{port}"))?;
    Ok(())
}

/// Relay a raw TLS connection, unread, to `port` of `host`.
async fn relay_unrouted_tls(downstream: TcpStream, host: &str, port: u16) -> Result<()> {
    relay_unrouted(downstream, host, port, "TLS").await
}

/// The largest ClientHello [`peek_client_hello_sni`] waits for: one TLS
/// record (2^14 bytes of payload) and its header.
const MAX_CLIENT_HELLO_PEEK: usize = 5 + 16 * 1024;

/// How long [`handle_tcp_mitm_connection`] waits, from accepting a
/// connection, for the bytes it routes the connection by: the 8-byte prefix
/// that tells a `CONNECT` from a raw TLS connection, then the whole
/// ClientHello record. A connection that has not sent them by then is closed.
const FIRST_BYTES_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Peek at `stream` (without consuming anything) into `buffer` until
/// `enough` accepts the bytes, the buffer is full, or the peer has closed
/// (a read of 0 bytes). Returns how many bytes are in `buffer`; fails once
/// `deadline` passes, naming `what` was awaited.
///
/// The deadline is checked on every pass, not only around the read:
/// `timeout_at` polls its future before its timer, so a `peek` that is always
/// ready (a short read that never grows) would never time out there and the
/// loop would spin forever.
async fn peek_until(
    stream: &TcpStream,
    buffer: &mut [u8],
    deadline: tokio::time::Instant,
    what: &str,
    enough: impl Fn(&[u8]) -> bool,
) -> Result<usize> {
    loop {
        let read = tokio::time::timeout_at(deadline, stream.peek(buffer))
            .await
            .with_context(|| format!("wait for {what}"))?
            .with_context(|| format!("peek {what}"))?;
        if read == 0 || read == buffer.len() || enough(&buffer[..read]) {
            return Ok(read);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("{what} did not arrive within {FIRST_BYTES_DEADLINE:?}");
        }
        // `peek` returns at once with what is buffered; give the rest a
        // moment to arrive.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// The SNI of the TLS ClientHello waiting on `stream`, read without
/// consuming it (`peek`), so the connection can still be intercepted or
/// relayed byte for byte. `None` when the client sent no SNI or the bytes
/// are not a ClientHello (the TLS acceptor then answers them as before).
/// Fails when the whole record has not arrived by `deadline`.
async fn peek_client_hello_sni(
    stream: &TcpStream,
    deadline: tokio::time::Instant,
) -> Result<Option<String>> {
    let mut buffer = vec![0_u8; MAX_CLIENT_HELLO_PEEK];
    let read = peek_until(
        stream,
        &mut buffer,
        deadline,
        "the TLS ClientHello",
        |bytes| parse_client_hello_sni(bytes) != ClientHelloSni::Incomplete,
    )
    .await?;
    match parse_client_hello_sni(&buffer[..read]) {
        ClientHelloSni::Sni(name) => Ok(Some(name)),
        ClientHelloSni::Incomplete | ClientHelloSni::NoSni | ClientHelloSni::NotClientHello => {
            Ok(None)
        }
    }
}

/// What the first bytes of a connection say about its TLS SNI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClientHelloSni {
    /// Not yet a whole ClientHello record.
    Incomplete,
    /// A ClientHello without a `host_name` server name.
    NoSni,
    /// Not a TLS handshake record holding a ClientHello.
    NotClientHello,
    /// The ClientHello's `host_name`.
    Sni(String),
}

/// Parse the SNI out of a TLS ClientHello record (RFC 8446 §4.1.2,
/// <https://www.rfc-editor.org/rfc/rfc8446#section-4.1.2>; the `server_name`
/// extension, RFC 6066 §3, <https://www.rfc-editor.org/rfc/rfc6066#section-3>).
/// Only the first record is read: a ClientHello split across records (it
/// would have to exceed 16 KiB) is reported without its SNI.
pub(crate) fn parse_client_hello_sni(bytes: &[u8]) -> ClientHelloSni {
    use ClientHelloSni::{Incomplete, NoSni, NotClientHello, Sni};
    /// A cursor over the record that answers `None` past its end.
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            if self.0.len() < n {
                return None;
            }
            let (head, tail) = self.0.split_at(n);
            self.0 = tail;
            Some(head)
        }
        fn u8(&mut self) -> Option<usize> {
            self.take(1).map(|b| usize::from(b[0]))
        }
        fn u16(&mut self) -> Option<usize> {
            self.take(2).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
        }
        fn u24(&mut self) -> Option<usize> {
            self.take(3)
                .map(|b| (usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]))
        }
    }

    if bytes.is_empty() {
        return Incomplete;
    }
    // TLSPlaintext: content type 22 (handshake), legacy version, length.
    if bytes[0] != 22 {
        return NotClientHello;
    }
    if bytes.len() < 5 {
        return Incomplete;
    }
    let record_len = usize::from(u16::from_be_bytes([bytes[3], bytes[4]]));
    if bytes.len() < 5 + record_len {
        return Incomplete;
    }
    let parse = || -> Option<ClientHelloSni> {
        let mut record = Reader(&bytes[5..5 + record_len]);
        // Handshake: msg_type 1 (client_hello), uint24 length.
        if record.u8()? != 1 {
            return Some(NotClientHello);
        }
        let body_len = record.u24()?;
        let mut hello = Reader(record.take(body_len)?);
        hello.take(2 + 32)?; // legacy_version, random
        let session_id = hello.u8()?;
        hello.take(session_id)?;
        let suites = hello.u16()?;
        hello.take(suites)?;
        let compression = hello.u8()?;
        hello.take(compression)?;
        if hello.0.is_empty() {
            return Some(NoSni);
        }
        let extensions_len = hello.u16()?;
        let mut extensions = Reader(hello.take(extensions_len)?);
        while !extensions.0.is_empty() {
            let kind = extensions.u16()?;
            let len = extensions.u16()?;
            let mut data = Reader(extensions.take(len)?);
            if kind != 0 {
                continue;
            }
            let list_len = data.u16()?;
            let mut names = Reader(data.take(list_len)?);
            while !names.0.is_empty() {
                let name_type = names.u8()?;
                let name_len = names.u16()?;
                let name = names.take(name_len)?;
                if name_type == 0 {
                    return Some(match std::str::from_utf8(name) {
                        Ok(name) if !name.is_empty() => Sni(name.to_string()),
                        _ => NoSni,
                    });
                }
            }
        }
        Some(NoSni)
    };
    parse().unwrap_or(NotClientHello)
}

async fn handle_connect_proxy_connection(
    mut stream: TcpStream,
    acceptor: TlsAcceptor,
    context: MitmProxyContext,
) -> Result<()> {
    let request = read_http11_request(&mut stream).await.context("read CONNECT request")?;
    if !request.method.eq_ignore_ascii_case("CONNECT") {
        bail!("expected CONNECT request, got {}", request.method);
    }

    // The local capture listener tunnels unrouted targets; the remote proxy
    // (`crate::remote`) and collection mode refuse them: a collection forwards
    // nothing it cannot inspect.
    let policy = if context.collection_mode.is_some() {
        ConnectPolicy::DenyUnrouted
    } else {
        ConnectPolicy::TunnelUnrouted
    };
    match decide_connect(&context.routes, &request.target, policy)? {
        ConnectDecision::Intercept => {}
        ConnectDecision::Tunnel => {
            return tunnel_unconfigured_connect(stream, request.target.trim()).await;
        }
        ConnectDecision::Deny => {
            if let Some(guard) = &context.collection_mode {
                guard.refuse_connect(
                    &connect_authority_host(&request.target)
                        .unwrap_or_else(|| "unparsed".to_string()),
                );
            }
            return write_error_response(&mut stream, 403, "Forbidden").await;
        }
    }

    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .context("write CONNECT response")?;
    handle_raw_tls_connection(stream, acceptor, context).await
}

pub(crate) async fn tunnel_unconfigured_connect<S>(mut downstream: S, target: &str) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut upstream = TcpStream::connect(target)
        .await
        .with_context(|| format!("connect unconfigured CONNECT target {target}"))?;
    downstream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .context("write passthrough CONNECT response")?;
    tokio::io::copy_bidirectional(&mut downstream, &mut upstream)
        .await
        .context("relay passthrough CONNECT tunnel")?;
    Ok(())
}

async fn handle_raw_tls_connection<S>(
    stream: S,
    acceptor: TlsAcceptor,
    context: MitmProxyContext,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut tls_stream = acceptor.accept(stream).await.context("accept MITM TLS")?;
    if let (Some(tunnel_host), Some(sni)) = (
        context.tunnel_host.as_deref(),
        tls_stream.get_ref().1.server_name(),
    ) {
        if normalize_host(sni) != tunnel_host {
            bail!("TLS SNI {sni} does not match the tunnel's CONNECT host {tunnel_host}");
        }
    }
    let alpn_protocol = tls_stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
    if let Err(error) =
        handle_tls_connection(&mut tls_stream, alpn_protocol.as_deref(), context).await
    {
        if alpn_protocol.as_deref() != Some(b"h2") {
            let _ = write_error_response(&mut tls_stream, 502, "Bad Gateway").await;
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn connect_authority_host(target: &str) -> Option<String> {
    let authority = target.trim();
    if authority.is_empty() {
        return None;
    }

    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?;
        if host.is_empty() || port.is_empty() {
            return None;
        }
        return Some(normalize_authority_host(host));
    }

    let (host, port) = authority.rsplit_once(':')?;
    if host.is_empty() || port.is_empty() || host.contains(':') {
        return None;
    }
    Some(normalize_authority_host(host))
}

fn normalize_authority_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Generate a process/test-scoped local CA.
pub fn generate_ca(common_name: &str) -> Result<GeneratedCa> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.distinguished_name = DistinguishedName::new();
    params.distinguished_name.push(DnType::CommonName, common_name);

    let key_pair = KeyPair::generate().context("generate CA key pair")?;
    let cert = params.self_signed(&key_pair).context("self-sign CA")?;

    Ok(GeneratedCa {
        cert_pem: cert.pem(),
        key_pem: key_pair.serialize_pem(),
        cert_der: cert.der().to_vec(),
        key_der: key_pair.serialize_der(),
    })
}

/// Create `path` afresh with exactly `mode` and write `bytes` into it.
///
/// `create_new` is `O_CREAT | O_EXCL`, which never follows a symlink and never
/// adopts an existing inode's permissions, and the mode is supplied to the
/// creating `open(2)` so the file is never momentarily readable at the process
/// umask. A leftover *regular* file is unlinked first so a re-run can replace
/// it; anything else at the path (a symlink, a directory) is refused rather
/// than removed. See
/// <https://pubs.opengroup.org/onlinepubs/9699919799/functions/open.html>.
fn write_ca_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    use std::io::Write as _;

    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => std::fs::remove_file(path)
            .with_context(|| format!("replace existing CA file {}", path.display()))?,
        Ok(meta) => bail!(
            "refusing to write CA material to {}: it already exists and is {}",
            path.display(),
            if meta.file_type().is_symlink() {
                "a symlink"
            } else if meta.is_dir() {
                "a directory"
            } else {
                "not a regular file"
            }
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
    }

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options
        .open(path)
        .with_context(|| format!("exclusively create {}", path.display()))?;
    file.write_all(bytes).with_context(|| format!("write {}", path.display()))?;
    file.sync_all().with_context(|| format!("sync {}", path.display()))?;
    Ok(())
}

/// Write generated CA material to a directory as `ca.pem` and `ca-key.pem`.
///
/// `ca-key.pem` is an interception CA's **signing key**: whoever reads it can
/// mint a certificate that every client trusting this CA will accept. It is
/// therefore created with `0600` already in place, rather than written at the
/// process umask (commonly `0644`) and tightened afterwards — the caller in
/// `llm-api-proxy`'s own `main` did tighten it, but only after the bytes were
/// on disk, and `ah-cli`'s `spawn_session_mitm_proxy` never tightened it at
/// all.
///
/// The *directory* mode is deliberately left to the caller. `ca.pem` is
/// handed to the intercepted process through `SSL_CERT_FILE` /
/// `NODE_EXTRA_CA_CERTS`, which may run under a different uid, so this
/// function must not unilaterally make the directory owner-only; the `0600`
/// on the key is what keeps the signing material private either way.
pub fn write_ca_to_dir(ca: &GeneratedCa, dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let cert_path = write_ca_cert_to_dir(&ca.cert_pem, dir)?;
    let key_path = dir.join("ca-key.pem");
    write_ca_file(&key_path, ca.key_pem.as_bytes(), 0o600)?;
    Ok((cert_path, key_path))
}

/// Write only the CA **certificate** to `dir` as `ca.pem` (mode `0644`), for
/// a process that keeps the signing key in memory (`raw-tls-mitm-launch`,
/// RLP-AREQ3). The child's trust environment needs the certificate alone.
pub fn write_ca_cert_to_dir(cert_pem: &str, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let cert_path = dir.join("ca.pem");
    write_ca_file(&cert_path, cert_pem.as_bytes(), 0o644)?;
    Ok(cert_path)
}

#[derive(Clone)]
struct MitmProxyContext {
    routes: Arc<HashMap<String, MitmRoute>>,
    http_client: reqwest::Client,
    /// The configured upstream CA file. The WebSocket upstream trusts it as the
    /// HTTP client does (see [`websocket_connector`]).
    upstream_ca_cert_path: Option<PathBuf>,
    capture_tx: Option<broadcast::Sender<MitmCapture>>,
    event_tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    request_shield_runtime: Option<Arc<RequestShieldRuntime>>,
    response_rehydrator: Option<Arc<ResponseRehydrator>>,
    telemetry: Option<Arc<crate::otel::ProxyTelemetry>>,
    shield_event_tx: Option<broadcast::Sender<SecretShieldedEvent>>,
    pattern_event_tx: Option<broadcast::Sender<PatternDetectionEvent>>,
    expected_tools: Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: Arc<Mutex<HashSet<String>>>,
    consumed_codex_collaboration_messages: Arc<Mutex<HashMap<String, HashSet<String>>>>,
    allowlist: Option<ah_command_trace_server::SharedAllowlist>,
    plaintext_recorder: Option<Arc<PlaintextRecorder>>,
    credential_broker: Option<CredentialBrokerRelay>,
    request_record_tee: Option<RequestRecordTee>,
    cost_capture: Arc<CostCapture>,
    account_cache: AccountCacheCapture,
    monitor_bootstrap: Option<Arc<MonitorBootstrap>>,
    /// The Manager proxy-fed baseline's feed stage ([`crate::manager_feed`];
    /// `specs/Active-Proxy.md` § "Journal-feed turns"), when the launcher
    /// enabled it for this session ([`TlsMitmProxy::with_manager_feed`]).
    manager_feed: Option<Arc<crate::manager_feed::FeedStage>>,
    /// The Manager forks' prefix-normalization stage
    /// ([`crate::prefix_normalization`]; `specs/Active-Proxy.md` § "Prefix
    /// normalization"), when the launcher enabled it for this session
    /// ([`TlsMitmProxy::with_prefix_normalization`]).
    prefix_normalization: Option<Arc<crate::prefix_normalization::PrefixNormalizer>>,
    /// Refuse a request whose upstream URL leaves its route's origin (an
    /// absolute-form or scheme-relative target). Set only by the remote
    /// proxy, whose clients are other devices; the local listener keeps its
    /// historical behaviour.
    pin_upstream_origin: bool,
    /// The host an intercepted tunnel was opened for (the remote proxy's
    /// authenticated `CONNECT host:port`). When set, the TLS SNI and every
    /// request's `Host` / `:authority` inside the tunnel must name that host:
    /// a device authenticated for one `CONNECT` target must not reach another
    /// host through it. `None` (the local listener) routes each request by
    /// its own `Host`, as before.
    tunnel_host: Option<String>,
    notification_injector: Option<Arc<NoteInjector>>,
    /// The session's asynchronous question rewrite (AP-AREQ1;
    /// [`crate::question_rewrite`]). `None` (the default) rewrites nothing.
    question_rewriter: Option<Arc<crate::question_rewrite::QuestionRewriter>>,
    /// See [`TlsMitmConfig::spend_gate`].
    spend_gate: Option<Arc<ah_spend_gate::SpendGate>>,
    /// The session's ledger, read-only, for a proxy handed no note spec: the
    /// notes it records are folded out of a replayed model turn, and nothing
    /// else is (`notification_injection::prepare_request`). `None` folds
    /// nothing.
    recorded_notes: Option<Arc<LedgerNotes>>,
    /// The remote proxy's per-connection upstream rewriting (credential
    /// injection and capture-session logging; see [`UpstreamRequestHooks`]).
    /// When set it replaces the [`AccountCacheCapture`] rewrite. `None` (the
    /// local listener) keeps the local behaviour unchanged.
    upstream_hooks: Option<Arc<dyn UpstreamRequestHooks>>,
    /// Collection mode's allow-list ([`TlsMitmConfig::collection_mode`]).
    collection_mode: Option<Arc<crate::collection_mode::CollectionGuard>>,
    /// Provider overload absorption for OpenAI Responses inference requests
    /// ([`crate::overload`]; `specs/Halt-Discovery.md` § "Provider overload
    /// absorption").
    overload_policy: crate::overload::OverloadPolicy,
    /// The session's held overload sequences (`crate::overload_sequence`):
    /// the hand-offs this listener delivered and the answer that ends them,
    /// shared by every connection, since the agent re-sends a handed-back
    /// request on a new one.
    overload_sequences: crate::overload_sequence::OverloadHoldSequences,
    /// The session's agent overload timing, resolved by the launcher from
    /// the agent capability record (`--agent-overload-timing`,
    /// [`crate::overload::OverloadPolicy::for_agent`]): on the Responses
    /// WebSocket the hold's deadline follows the record's stream-idle timer
    /// for a version it measured. `None` keeps the configured deadline.
    agent_overload_timing: Option<Arc<ah_domain_types::overload_timing::AgentOverloadTimingSpec>>,
    /// What observes every exchange of this listener: the session's full LLM
    /// traffic capture (HD-AREQ5, `[monitoring] record-llm-traffic-in-ahr`)
    /// and the session-silence watch (HD-AREQ2,
    /// `[anti_halting.proxy_silence]`). Two independent opt-ins, so the
    /// monitors may hold either, both or neither.
    monitors: crate::traffic_capture::ExchangeMonitors,
    /// The holder of the latest request bodies of this listener's session, for
    /// the on-demand context breakdown (`crate::context_breakdown`, LRC-AREQ4):
    /// set by the local capture wrapper, which serves the channel the daemon and
    /// the recorder ask on. The remote proxy keeps its own through its hooks.
    context_holder: Option<Arc<crate::context_breakdown::ContextHolder>>,
    /// Shared Agent Configuration's proxy delivery for this listener's
    /// session ([`crate::agent_config_delivery`];
    /// `specs/Shared-Agent-Configuration/Proxy-Delivery.md`): Antigravity
    /// CLI's `listExperiments` answer with its rule flag turned on, and the
    /// read injection ([`crate::read_injection`]). `None` (the default)
    /// edits nothing.
    agent_config_delivery: Option<Arc<crate::agent_config_delivery::AgentConfigDelivery>>,
}

/// Per-connection rewriting of what an intercepted request presents upstream,
/// installed by the remote proxy (`crate::remote`) on every connection it
/// serves. The local listener installs none.
///
/// The hooks run at every request-forwarding site (HTTP/1.1, HTTP/2 and the
/// WebSocket upgrade), so no transport bypasses them.
pub(crate) trait UpstreamRequestHooks: Send + Sync {
    /// Rewrite the upstream URL before it is dialed (the remote proxy drops
    /// query-string credentials such as `?key=`).
    fn rewrite_upstream_url(&self, url: &mut reqwest::Url);

    /// Refuse a request by its method and the upstream URL it would be sent
    /// to (after [`UpstreamRequestHooks::rewrite_upstream_url`], so the path
    /// is the one the provider would see, its dot segments resolved):
    /// `Some(refusal)` is written to the agent and nothing is looked up or
    /// forwarded. Called before every other stage, with the request body
    /// unread. The remote proxy refuses here the paths of an injected host
    /// that are not on that host's allowlist (`crate::remote::path_policy`);
    /// the refusal's body must be secret-free. `None` (the default) refuses
    /// nothing.
    fn refuse_upstream_request(
        &self,
        _origin_host: &str,
        _method: &str,
        _upstream_url: &reqwest::Url,
    ) -> Option<UpstreamRefusal> {
        None
    }

    /// Observe a request the agent sent, once per request (HTTP/1.1, each
    /// HTTP/2 stream, a WebSocket upgrade), before anything is looked up or
    /// forwarded: never for an attempt the proxy itself sends again (a
    /// replay, a detour, an overload retry), which carries the agent's
    /// headers as they were before. The remote proxy checks here whether a
    /// switched session adopted its new login
    /// (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Sequence,
    /// step 4). The default observes nothing.
    fn observe_agent_request(
        &self,
        _origin_host: &str,
        _headers: &[(String, String)],
        _body: &[u8],
    ) {
    }

    /// The Manager proxy-fed baseline's feed stage of the connection's
    /// session (`specs/Active-Proxy.md` § "Journal-feed turns"), which the
    /// remote proxy keeps on its capture session. It is applied after
    /// [`UpstreamRequestHooks::observe_agent_request`], so an answered feed
    /// turn is still observed. The default has none.
    fn manager_feed(&self) -> Option<Arc<crate::manager_feed::FeedStage>> {
        None
    }

    /// The prefix-normalization stage of the connection's session
    /// (`specs/Active-Proxy.md` § "Prefix normalization"), which the remote
    /// proxy keeps on its capture session. Applied after secret shielding and
    /// before the Manager feed stage. The default has none.
    fn prefix_normalization(&self) -> Option<Arc<crate::prefix_normalization::PrefixNormalizer>> {
        None
    }

    /// Whether a gRPC request to `origin_host`'s `path` may be forwarded
    /// with its body streamed upstream as it arrives (RLP-AREQ9, a
    /// bidirectional call reads answers before it ends its request stream),
    /// instead of read whole first. A streamed request reaches
    /// [`UpstreamRequestHooks::observe_agent_request`] and
    /// [`UpstreamRequestHooks::answer_locally`] with an empty body, and is
    /// sent once: its answer cannot be replayed
    /// ([`UpstreamRequestHooks::replay_decision`]). So hooks answer `true`
    /// only for requests they decide on without the body. `false` (the
    /// default) reads every body whole.
    fn streams_request_body(&self, _origin_host: &str, _method: &str, _path: &str) -> bool {
        false
    }

    /// Answer a request without sending anything upstream: `Some(answer)` is
    /// written to the agent as the response and nothing is forwarded; `None`
    /// forwards the request as usual. Called once the whole request body has
    /// been read, before any other stage. The remote proxy answers the token
    /// endpoint hosts of held logins this way (`crate::remote::auth_host`);
    /// the answer's body must be secret-free.
    fn answer_locally<'a>(
        &'a self,
        _origin_host: &'a str,
        _method: &'a str,
        _target: &'a str,
        _headers: &'a [(String, String)],
        _body: &'a [u8],
    ) -> futures::future::BoxFuture<'a, Option<UpstreamRefusal>> {
        Box::pin(async { None })
    }

    /// The headers to send upstream for a request to `origin_host`, in place
    /// of the agent's `headers`, looked up for this request (a held login's
    /// access token can change while a tunnel is open). An `Err` refuses the
    /// request before anything is sent upstream; its body must be
    /// secret-free.
    fn rewrite_upstream_headers<'a>(
        &'a self,
        origin_host: &'a str,
        headers: &'a [(String, String)],
    ) -> futures::future::BoxFuture<'a, std::result::Result<UpstreamHeaders, UpstreamRefusal>>;

    /// The headers for one replay of a request on the account `detour`
    /// instead of the connection's own, after
    /// [`UpstreamRequestHooks::replay_decision`] answered
    /// [`ReplayDecision::Detour`]. Only hooks that answer `Detour` need it;
    /// the default looks the connection's headers up as usual.
    fn rewrite_upstream_headers_on_detour<'a>(
        &'a self,
        origin_host: &'a str,
        headers: &'a [(String, String)],
        _detour: &'a str,
    ) -> futures::future::BoxFuture<'a, std::result::Result<UpstreamHeaders, UpstreamRefusal>> {
        self.rewrite_upstream_headers(origin_host, headers)
    }

    /// Observe the status of the upstream answer to a request whose headers
    /// came from [`UpstreamRequestHooks::rewrite_upstream_headers`] (or, on
    /// a detour, [`UpstreamRequestHooks::rewrite_upstream_headers_on_detour`]);
    /// `attempt` says which credential version and account it carried and
    /// whether the answer can still be replayed. Awaited before the answer
    /// is passed on, so work it does (a held login's refresh after a `401`)
    /// is finished before the agent can retry. The answer itself is passed
    /// on unchanged.
    fn observe_upstream_status<'a>(
        &'a self,
        origin_host: &'a str,
        status: u16,
        attempt: UpstreamAttempt<'a>,
    ) -> futures::future::BoxFuture<'a, ()>;

    /// Observe the status and headers of every upstream answer, a replayed
    /// one's included (the remote proxy's limit book reads the limit
    /// headers here and reconciles per-window and windowless holds).
    /// Must not block.
    fn observe_upstream_response(
        &self,
        _ctx: UpstreamResponseContext<'_>,
        _headers: &[(String, String)],
    ) {
    }

    /// Whether an upstream answer with `status` may be replaced by a replay
    /// ([`UpstreamRequestHooks::replay_decision`]). `false` (the default)
    /// passes every answer on as it arrives.
    fn replays_on(&self, _status: u16) -> bool {
        false
    }

    /// Decide on an upstream fault answer before anything of it reaches the
    /// agent: replay the request (after a wait, with headers looked up
    /// again through [`UpstreamRequestHooks::rewrite_upstream_headers`]) or
    /// pass the answer on. `body` is the answer's whole body, decoded from its
    /// `Content-Encoding` (empty when it does not decode; decision Q116); `history` is
    /// what this request's earlier attempts did, and the hooks note in it
    /// what they must remember across them (the remote proxy: the accounts
    /// that answered a fault). The remote proxy's runtime switching and
    /// wait-out decide here (`specs/Remote-LLM-Proxy-Account-Selection.md`
    /// § Runtime switching and wait-out, decision Q94).
    fn replay_decision<'a>(
        &'a self,
        _origin_host: &'a str,
        _ctx: UpstreamResponseContext<'a>,
        _headers: &'a [(String, String)],
        _body: &'a [u8],
        _history: &'a mut ReplayHistory,
    ) -> futures::future::BoxFuture<'a, ReplayDecision> {
        Box::pin(async { ReplayDecision::PassOn })
    }

    /// Observe one finished exchange (for per-capture-session logs). `detour`
    /// is the account its last attempt was sent on when that was a detour
    /// ([`ReplayDecision::Detour`]), not the connection's own account.
    /// `login_rejected` is whether the answer passed on to the agent was the
    /// provider refusing its login
    /// ([`crate::notification_socket::passes_on_login_rejection`], NI-AREQ3).
    fn record_exchange(&self, capture: &MitmCapture, detour: Option<&str>, login_rejected: bool);

    /// Observe one finished inference exchange with its bodies, for its usage
    /// record (`specs/LLM-Request-Capture.md` LRC-AREQ1): the remote proxy
    /// emits a record with no body for each request of a capture session.
    /// `response_body` is the response's summary (its head and its end,
    /// where the usage events are). Called after
    /// [`UpstreamRequestHooks::record_exchange`]; must not block. The default
    /// records nothing.
    fn record_usage(
        &self,
        _capture: &MitmCapture,
        _request_body: &[u8],
        _response_body: &[u8],
        _detour: Option<&str>,
    ) {
    }

    /// The account an attempt is sent on (`detour`, else the connection's
    /// own), read before [`UpstreamRequestHooks::replay_decision`] runs: a
    /// decision can switch the connection to another account, and the fault
    /// is still the attempt's. The default has none.
    fn attempt_account(&self, _detour: Option<&str>) -> Option<AttemptAccount> {
        None
    }

    /// Observe one inference fault answer that
    /// [`UpstreamRequestHooks::replay_decision`] replayed, detoured or
    /// answered locally, so never reached the agent: an upstream response
    /// all the same, counted by the usage metrics under `attempt`, the
    /// account it was sent on ([`UpstreamRequestHooks::attempt_account`],
    /// `specs/Remote-LLM-Proxy-Usage-Metrics.md` RUM-AREQ2). Must not block.
    /// The default records nothing.
    fn record_replayed_fault(
        &self,
        _origin_host: &str,
        _path: &str,
        _status: u16,
        _request_body: &[u8],
        _attempt: Option<&AttemptAccount>,
    ) {
    }
}

/// The account one upstream attempt was sent on
/// ([`UpstreamRequestHooks::attempt_account`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptAccount {
    /// The account's agent (`cli_arg` spelling).
    pub agent: String,
    /// The account name.
    pub account: String,
}

/// Marks a [`reqwest::Response`] made by [`LocalAnswer::into_response`], so
/// the exchange's capture says it is not an upstream answer
/// ([`MitmCapture::local_answer`]).
#[derive(Debug, Clone, Copy)]
struct LocalAnswerMark;

/// Whether `response` is a local answer ([`LocalAnswerMark`]).
fn is_local_answer(response: &reqwest::Response) -> bool {
    response.extensions().get::<LocalAnswerMark>().is_some()
}

/// What one request's attempts so far did, for
/// [`UpstreamRequestHooks::replay_decision`]. One per request: concurrent
/// requests of a connection each have their own.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ReplayHistory {
    /// Replays sent so far (each one an upstream attempt after the first).
    pub(crate) replays: u32,
    /// The waits before them, in total.
    pub(crate) held: std::time::Duration,
    /// What the hooks noted about the attempts, each once, in order. The
    /// remote proxy notes the account each fault came from, so that one
    /// request tries every account at most once (decision Q94).
    pub(crate) tried: Vec<String>,
    /// The account the latest attempt was sent on when it was a detour
    /// ([`ReplayDecision::Detour`]), not the connection's own; `None` for the
    /// connection's account.
    pub(crate) detour: Option<String>,
    /// The request's retry fingerprint
    /// (`ah_credentials::switch_shim::retry_fingerprint`), set before the
    /// first replay decision: the remote proxy recognises by it the agent's
    /// retry of a request that M1′'s credential error answered.
    pub(crate) request_fingerprint: Option<String>,
}

/// Context of one upstream HTTP response delivered to
/// [`UpstreamRequestHooks::observe_upstream_response`] and
/// [`UpstreamRequestHooks::replay_decision`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct UpstreamResponseContext<'a> {
    /// Upstream HTTP status code.
    pub(crate) status: u16,
    /// Whether this request targeted a known LLM inference endpoint.
    pub(crate) is_inference: bool,
    /// Unix milliseconds when this upstream attempt started.
    pub(crate) started_at_ms: i64,
    /// Monotonic instant when this upstream attempt started.
    pub(crate) started_at_instant: std::time::Instant,
    /// Unix milliseconds when the upstream response headers arrived (captured
    /// before buffering any fault body).
    pub(crate) observed_at_ms: i64,
    /// Monotonic instant when the upstream response headers arrived.
    pub(crate) observed_at_instant: std::time::Instant,
    /// The account a detoured attempt was sent on ([`ReplayHistory::detour`]).
    pub(crate) detour: Option<&'a str>,
}

/// What an upstream attempt carried, for
/// [`UpstreamRequestHooks::observe_upstream_status`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct UpstreamAttempt<'a> {
    /// Which version of a refreshed credential the headers carried.
    pub(crate) credential_generation: Option<u64>,
    /// The account of a detoured attempt ([`ReplayHistory::detour`]).
    pub(crate) detour: Option<&'a str>,
    /// Whether a fault answer to it goes to
    /// [`UpstreamRequestHooks::replay_decision`] (an HTTP request), or is
    /// final (a WebSocket upgrade).
    pub(crate) replayable: bool,
}

impl ReplayHistory {
    /// Note `key`, unless it is noted already.
    pub(crate) fn note(&mut self, key: &str) {
        if !self.tried.iter().any(|tried| tried == key) {
            self.tried.push(key.to_string());
        }
    }
}

/// What [`UpstreamRequestHooks::replay_decision`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReplayDecision {
    /// Pass the upstream answer on to the agent.
    PassOn,
    /// Pass the upstream answer on, changed as the [`PassOnRewrite`] says:
    /// the remote proxy's `429` when every account it may use is limited
    /// names the earliest of their resets, not only the reset of the account
    /// that answered last (decision Q94).
    PassOnRewritten(PassOnRewrite),
    /// Send the request again after `after`.
    Replay {
        /// How long to wait first.
        after: std::time::Duration,
    },
    /// Send the request again at once on another account, for this request
    /// only: the connection's (and its session's) account is unchanged. The
    /// remote proxy detours a request whose account answered a `401` but is
    /// not (yet) unhealthy (decision Q95).
    Detour {
        /// The account to send it on.
        account: String,
    },
    /// Answer the agent with this instead of the upstream answer, which is
    /// dropped: the credential-switch coordinator's M1 or M1′ answer, a
    /// retryable error or the `401` after the agent's native login was
    /// rewritten (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`
    /// § Sequence). It is returned as is: it is not an upstream status, so
    /// no hook observes it (the `401` of M1′ is never evidence about an
    /// account's health, decision Q95).
    Answer(LocalAnswer),
}

/// A complete answer [`ReplayDecision::Answer`] gives the agent: its status,
/// `content-type` and body, and no other header (so no `Retry-After`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalAnswer {
    /// The HTTP status.
    pub(crate) status: u16,
    /// The `content-type`.
    pub(crate) content_type: &'static str,
    /// The body.
    pub(crate) body: Vec<u8>,
}

impl LocalAnswer {
    /// The answer as a response to pass on.
    fn into_response(self) -> Result<reqwest::Response> {
        let mut built = http::Response::new(reqwest::Body::from(self.body));
        *built.status_mut() = http::StatusCode::from_u16(self.status)
            .with_context(|| format!("local answer status {}", self.status))?;
        built.headers_mut().insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static(self.content_type),
        );
        built.extensions_mut().insert(LocalAnswerMark);
        Ok(reqwest::Response::from(built))
    }
}

#[cfg(test)]
mod local_answer_tests {
    use super::*;

    /// A local answer is marked as one, so its capture says it is not an
    /// upstream response (RUM-AREQ2); an upstream-shaped response is not.
    #[test]
    fn a_local_answer_is_marked_and_an_upstream_one_is_not() {
        let local = LocalAnswer {
            status: 503,
            content_type: "application/json",
            body: b"{}".to_vec(),
        }
        .into_response()
        .expect("response");
        assert!(is_local_answer(&local));
        let upstream = reqwest::Response::from(http::Response::new(reqwest::Body::from("{}")));
        assert!(!is_local_answer(&upstream));
    }

    /// The usage feed reads `MitmCapture`, and `local_answer` must not move it
    /// by a byte: the record it builds for an exchange is the same whether
    /// the answer was local or not (EWS12; the field is the usage metrics').
    #[test]
    fn the_usage_feed_record_ignores_local_answer() {
        let request = br#"{"model":"claude-sonnet-4-5","messages":[]}"#;
        let response = br#"{"id":"msg_1","usage":{"input_tokens":12,"output_tokens":7}}"#;
        let upstream = MitmCapture {
            origin_host: "api.anthropic.com".to_string(),
            upstream_url: "https://api.anthropic.com/v1/messages".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            status: 503,
            request_body_bytes: request.len(),
            response_body_bytes: response.len(),
            timing: RequestTiming::default(),
            usage_headers: UsageHeaders::default(),
            local_answer: false,
        };
        let local = MitmCapture {
            local_answer: true,
            ..upstream.clone()
        };
        // The record's receipt time is the clock's, not the capture's.
        let fed = |capture: &MitmCapture| LlmApiCallData {
            received_at_ns: 0,
            ..llm_api_call_data(capture, request, response)
        };
        assert_eq!(fed(&upstream), fed(&local));
        // Vacuity guard: the record does read the capture.
        let other_host = MitmCapture {
            origin_host: "api.openai.com".to_string(),
            ..upstream.clone()
        };
        assert_ne!(fed(&upstream), fed(&other_host));
    }

    /// The M1 answer reaches the agent exactly: its status, its body and a
    /// JSON content type, and no `Retry-After` (the agent's own back-off
    /// decides when it retries).
    #[tokio::test]
    async fn a_local_answer_is_passed_on_as_built() {
        let response = LocalAnswer {
            status: 503,
            content_type: "application/json",
            body: br#"{"error":{"code":"server_unavailable"}}"#.to_vec(),
        }
        .into_response()
        .expect("response");
        assert_eq!(response.status().as_u16(), 503);
        assert_eq!(
            response.headers().get(http::header::CONTENT_TYPE).map(HeaderValue::as_bytes),
            Some(&b"application/json"[..])
        );
        assert!(response.headers().get(http::header::RETRY_AFTER).is_none());
        assert_eq!(response.headers().len(), 1);
        assert_eq!(
            response.text().await.expect("body"),
            r#"{"error":{"code":"server_unavailable"}}"#
        );
        assert!(
            LocalAnswer {
                status: 42,
                content_type: "application/json",
                body: Vec::new(),
            }
            .into_response()
            .is_err()
        );
    }
}

/// The changes [`ReplayDecision::PassOnRewritten`] makes to an upstream
/// answer before it is passed on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PassOnRewrite {
    /// Headers set on the answer, each replacing every header of its name.
    pub(crate) headers: Vec<(HeaderName, HeaderValue)>,
    /// The answer's new body, when it changes, written from the fault body's
    /// decoded content: it is passed on without the provider's
    /// `content-encoding`. The agent's framing is not affected: an upstream
    /// `content-length` is never forwarded (`should_forward_response_header`).
    pub(crate) body: Option<Vec<u8>>,
}

impl PassOnRewrite {
    /// `response` with the rewrite applied.
    fn apply(self, mut response: reqwest::Response) -> reqwest::Response {
        for (name, value) in self.headers {
            response.headers_mut().insert(name, value);
        }
        let Some(body) = self.body else {
            return response;
        };
        let mut rebuilt = http::Response::new(reqwest::Body::from(body));
        *rebuilt.status_mut() = response.status();
        *rebuilt.version_mut() = response.version();
        *rebuilt.headers_mut() = response.headers().clone();
        // The new body is written from the fault body's decoded content
        // ([`fault_body_content`]), so it is sent without the provider's
        // coding (decision Q116).
        rebuilt.headers_mut().remove(http::header::CONTENT_ENCODING);
        reqwest::Response::from(rebuilt)
    }
}

/// Largest fault body read before [`UpstreamRequestHooks::replay_decision`];
/// a larger answer is passed on without a decision.
const MAX_REPLAY_INSPECTED_BODY_BYTES: usize = 64 * 1024;

/// An upstream request's outcome through [`send_upstream_with_replays`].
enum UpstreamSend {
    /// The answer to pass on, with the headers the last attempt carried.
    Response {
        response: reqwest::Response,
        forwarded_headers: Vec<(String, String)>,
        active_credential: Option<ActiveAccountCredential>,
        /// The account a detoured last attempt was sent on
        /// ([`ReplayDecision::Detour`]), not the connection's own: the
        /// exchange is logged against it.
        detour: Option<String>,
    },
    /// A replay's header rewrite refused the request.
    Refused(UpstreamRefusal),
}

/// Send a request upstream with the headers `first` (already rewritten),
/// and, while the connection's hooks replay a fault answer
/// ([`UpstreamRequestHooks::replay_decision`]), wait and send it again with
/// headers rewritten anew. The request body is the same on every attempt.
#[allow(clippy::too_many_arguments)]
async fn send_upstream_with_replays(
    context: &MitmProxyContext,
    origin_host: &str,
    method: &str,
    upstream_url: &reqwest::Url,
    agent_headers: &[(String, String)],
    request_body: &[u8],
    first: (RewrittenHeaders, Option<u64>),
    what: &'static str,
) -> Result<UpstreamSend> {
    let mut current = first;
    let mut history = ReplayHistory::default();
    loop {
        let ((forwarded_headers, active_credential), credential_generation) = current;
        let mut builder = upstream_request_builder(
            &context.http_client,
            method,
            upstream_url.clone(),
            forwarded_headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
            context.credential_broker.as_ref(),
        )?;
        if !request_body.is_empty() {
            builder = builder.body(request_body.to_vec());
        }
        let started_at_ms = chrono::Utc::now().timestamp_millis();
        let started_at_instant = std::time::Instant::now();
        let response = builder.send().await.context(what)?;
        let observed_at_ms = chrono::Utc::now().timestamp_millis();
        let observed_at_instant = std::time::Instant::now();
        let status = response.status().as_u16();
        observe_upstream_status(
            context,
            origin_host,
            status,
            UpstreamAttempt {
                credential_generation,
                detour: history.detour.as_deref(),
                replayable: true,
            },
        )
        .await;
        let Some(hooks) = &context.upstream_hooks else {
            return Ok(UpstreamSend::Response {
                response,
                forwarded_headers,
                active_credential,
                detour: history.detour.clone(),
            });
        };
        let answer_headers: Vec<(String, String)> = header_pairs(response.headers())
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let is_inference =
            is_known_llm_inference_endpoint(origin_host, method, upstream_url.path());
        let response_ctx = UpstreamResponseContext {
            status,
            is_inference,
            started_at_ms,
            started_at_instant,
            observed_at_ms,
            observed_at_instant,
            detour: history.detour.as_deref(),
        };
        hooks.observe_upstream_response(response_ctx, &answer_headers);
        if !hooks.replays_on(status) {
            return Ok(UpstreamSend::Response {
                response,
                forwarded_headers,
                active_credential,
                detour: history.detour.clone(),
            });
        }
        // The whole fault body is read before the decision, so nothing of an
        // answer that is replayed ever reaches the agent; an answer that is
        // not a fault (a streaming `200`) never gets here.
        let (response, body) = buffer_fault_body(response).await?;
        let attempt = hooks.attempt_account(history.detour.as_deref());
        let decision = match &body {
            Some(body) => {
                if history.request_fingerprint.is_none() {
                    history.request_fingerprint =
                        Some(ah_credentials::switch_shim::retry_fingerprint(request_body));
                }
                hooks
                    .replay_decision(
                        origin_host,
                        UpstreamResponseContext {
                            status,
                            is_inference,
                            started_at_ms,
                            started_at_instant,
                            observed_at_ms,
                            observed_at_instant,
                            detour: None,
                        },
                        &answer_headers,
                        body,
                        &mut history,
                    )
                    .await
            }
            None => ReplayDecision::PassOn,
        };
        // A fault that does not reach the agent (replayed, detoured, or
        // answered locally) is still one upstream response of the attempt's
        // account; an answer passed on is counted where it is relayed. Only
        // inference requests, as there (`publish_usage`).
        if matches!(
            decision,
            ReplayDecision::Replay { .. }
                | ReplayDecision::Detour { .. }
                | ReplayDecision::Answer(_)
        ) && is_known_llm_inference_endpoint(origin_host, method, upstream_url.path())
        {
            hooks.record_replayed_fault(
                origin_host,
                upstream_url.path(),
                status,
                request_body,
                attempt.as_ref(),
            );
        }
        let (after, detour) = match decision {
            ReplayDecision::Replay { after } => (after, None),
            ReplayDecision::Detour { account } => (std::time::Duration::ZERO, Some(account)),
            ReplayDecision::PassOn => {
                return Ok(UpstreamSend::Response {
                    response,
                    forwarded_headers,
                    active_credential,
                    detour: history.detour.clone(),
                });
            }
            ReplayDecision::PassOnRewritten(rewrite) => {
                let response = rewrite.apply(response);
                return Ok(UpstreamSend::Response {
                    response,
                    forwarded_headers,
                    active_credential,
                    detour: history.detour.clone(),
                });
            }
            ReplayDecision::Answer(answer) => {
                drop(response);
                return Ok(UpstreamSend::Response {
                    response: answer.into_response()?,
                    forwarded_headers,
                    active_credential,
                    detour: history.detour.clone(),
                });
            }
        };
        drop(response);
        tokio::time::sleep(after).await;
        history.held = history.held.saturating_add(after);
        history.replays = history.replays.saturating_add(1);
        history.detour = detour;
        current = match forwarded_request_headers_on(
            context,
            origin_host,
            agent_headers,
            history.detour.as_deref(),
        )
        .await
        {
            Ok(rewritten) => rewritten,
            Err(refusal) => return Ok(UpstreamSend::Refused(refusal)),
        };
    }
}

/// Read a fault answer's body, up to [`MAX_REPLAY_INSPECTED_BODY_BYTES`],
/// and return an equivalent response to pass on with it: the same status,
/// headers and (still encoded) bytes the HTTP client received (the
/// provider's own, except a `gzip` body, which `reqwest` already decoded). `None` for the body
/// when it is larger: the returned response then streams the part read
/// followed by the rest.
///
/// The body returned is the one to classify: its content decoded from the
/// answer's `Content-Encoding` ([`fault_body_content`]), because the agent's
/// `Accept-Encoding` was forwarded upstream and the provider answers errors
/// compressed (`specs/Remote-LLM-Proxy-Account-Selection.md` § Fault bodies
/// are read decoded, decision Q116).
async fn buffer_fault_body(
    response: reqwest::Response,
) -> Result<(reqwest::Response, Option<Vec<u8>>)> {
    use futures::StreamExt as _;
    let status = response.status();
    let version = response.version();
    let headers = response.headers().clone();
    let rebuild = |body: reqwest::Body| {
        let mut rebuilt = http::Response::new(body);
        *rebuilt.status_mut() = status;
        *rebuilt.version_mut() = version;
        *rebuilt.headers_mut() = headers.clone();
        reqwest::Response::from(rebuilt)
    };
    let mut stream = response.bytes_stream();
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("read an upstream fault body")?;
        body.extend_from_slice(&chunk);
        if body.len() > MAX_REPLAY_INSPECTED_BODY_BYTES {
            let prefix = Bytes::from(body);
            let rest = futures::stream::once(async move { Ok::<Bytes, reqwest::Error>(prefix) })
                .chain(stream);
            return Ok((rebuild(reqwest::Body::wrap_stream(rest)), None));
        }
    }
    let content = fault_body_content(&headers, &body);
    Ok((rebuild(reqwest::Body::from(body)), Some(content)))
}

/// The content of a buffered fault body `raw`, decoded from every coding
/// its `Content-Encoding` headers name (several header lines form one list,
/// RFC 9110 § 5.3) through [`crate::content_coding::decode_content_coding`],
/// to at most [`MAX_REPLAY_INSPECTED_BODY_BYTES`].
///
/// A body that does not decode (an unknown coding, a corrupt stream) or
/// decodes past the bound matches no classification rule: its content
/// is empty, so only the answer's status and headers inform the decision,
/// and the answer itself is still passed on unchanged (decision Q116).
fn fault_body_content(headers: &http::HeaderMap, raw: &[u8]) -> Vec<u8> {
    let codings: Vec<&str> = headers
        .get_all(http::header::CONTENT_ENCODING)
        .iter()
        // A value that is not text names no coding the proxy knows: it is
        // kept in the list as one, so the body is not read as identity.
        .map(|value| value.to_str().unwrap_or("?"))
        .collect();
    let content_encoding = (!codings.is_empty()).then(|| codings.join(","));
    match crate::content_coding::decode_content_coding(
        content_encoding.as_deref(),
        raw,
        MAX_REPLAY_INSPECTED_BODY_BYTES,
    ) {
        Some(content) => content.into_owned(),
        None => {
            tracing::debug!(
                content_encoding = content_encoding.as_deref().unwrap_or("identity"),
                encoded_bytes = raw.len(),
                "a fault body could not be decoded within the inspection bound; it is classified as unrecognised"
            );
            Vec::new()
        }
    }
}

/// Whether a request is an OpenAI Responses inference call (`POST
/// …/responses`, api.openai.com's `/v1/responses` and chatgpt.com's
/// `/backend-api/codex/responses`), the traffic whose provider overloads the
/// MITM absorbs. The unary `/responses/compact` call is not one.
fn is_responses_inference_request(method: &str, target: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
        && request_path(target).trim_end_matches('/').ends_with("/responses")
}

/// What overload absorption did for one MITM request (`specs/Halt-Discovery.md`
/// § "Provider overload absorption").
#[derive(Debug, Default, Clone)]
struct MitmOverloadOutcome {
    /// Transparent retries (each one an absorbed overload).
    retries: u32,
    /// Time spent waiting between them.
    waited: std::time::Duration,
    /// Each of those waits as a wall-clock interval: the exchange's
    /// `ah.proxy.rate_limit_wait` child spans.
    waits: Vec<crate::metrics::WaitInterval>,
    /// The overload was handed to the agent at the end of the budget: it
    /// reached the agent, so nothing of this request was a prevented halt.
    /// What was handed over, for the held sequence's notice
    /// (`crate::overload_sequence`).
    handoff: Option<crate::overload_sequence::HandOff>,
    /// The request is a Responses inference call, the traffic a held
    /// overload sequence is made of.
    responses_inference: bool,
    /// Overload failures rewritten after output was forwarded, so the agent
    /// retries itself. Shared with the response body stream, which counts
    /// them as it forwards, and read once the stream has ended.
    rewritten_after_output: Arc<std::sync::atomic::AtomicU32>,
    /// With [`Self::handoff`], the request to probe the provider with
    /// ([`mitm_probe_template`]), kept for the held sequence.
    probe: Option<crate::overload_probe::ProbeTemplate>,
}

impl MitmOverloadOutcome {
    /// Overloads absorbed for this request (prevented halts), read after the
    /// response stream ended. Retries count only when the request then
    /// succeeded (`status` is the answer forwarded to the agent) and the
    /// overload was not handed over in the end: the prevented-halts metric
    /// counts a throttle "retried transparently until success"
    /// (`specs/Prevented-Halts-Metric.md`), matching the request-rewriting
    /// path, which publishes nothing for a request that failed.
    fn absorbed(&self, status: u16) -> u32 {
        if self.handoff.is_some() || !(200..300).contains(&status) {
            return 0;
        }
        self.retries
            .saturating_add(self.rewritten_after_output.load(std::sync::atomic::Ordering::SeqCst))
    }
}

/// What to do with one upstream answer to a Responses inference request.
enum OverloadInspection {
    /// Forward this answer (possibly rebuilt around held or rewritten bytes).
    PassOn(reqwest::Response),
    /// Forward this answer: the overload the proxy stopped absorbing, recoded
    /// as a retryable error with a retry delay (the hand-off), and that
    /// delay in seconds.
    HandOff(reqwest::Response, u64),
    /// The answer was an overload nothing of which reached the agent: wait
    /// this long and send the request again.
    Retry(std::time::Duration),
}

/// [`send_upstream_with_replays`], absorbing provider overloads of an OpenAI
/// Responses inference request the way the request-rewriting path does
/// ([`crate::overload`]):
///
/// - a `503` naming `server_is_overloaded` is retried with exponential
///   backoff within the context's overload budget;
/// - a `200` event stream is held back until its first output event (or the
///   hold-back byte budget); an overload `response.failed` before that is
///   retried like the `503`;
/// - an overload `response.failed` after output is rewritten as it is
///   forwarded, adding a retry delay to its `error.headers`;
/// - when the budget runs out, the overload is forwarded with a
///   `Retry-After` (a header on the `503`, the rewritten event in a stream).
///
/// Every other answer is forwarded unchanged. Requests that are not Responses
/// inference calls take [`send_upstream_with_replays`] alone.
#[allow(clippy::too_many_arguments)]
async fn send_upstream_absorbing_overload(
    context: &MitmProxyContext,
    origin_host: &str,
    method: &str,
    upstream_url: &reqwest::Url,
    agent_headers: &[(String, String)],
    request_body: &[u8],
    first: (RewrittenHeaders, Option<u64>),
    what: &'static str,
    responses_inference: bool,
) -> Result<(UpstreamSend, MitmOverloadOutcome)> {
    let mut outcome = MitmOverloadOutcome {
        responses_inference,
        ..MitmOverloadOutcome::default()
    };
    let mut sent = send_upstream_with_replays(
        context,
        origin_host,
        method,
        upstream_url,
        agent_headers,
        request_body,
        first,
        what,
    )
    .await?;
    if !responses_inference {
        return Ok((sent, outcome));
    }
    // The request may be a re-send of a turn the proxy already handed back:
    // the cap on the turn's total hold counts from the turn's first
    // overload (HD-AREQ7).
    let mut retry = crate::overload::OverloadRetry::new(context.overload_policy)
        .in_turn_held_since(context.overload_sequences.held_since(
            context.cost_capture.attribution.ah_session_id.as_deref().unwrap_or_default(),
            agent_headers,
        ));
    loop {
        let UpstreamSend::Response {
            response,
            forwarded_headers,
            active_credential,
            detour,
        } = sent
        else {
            return Ok((sent, outcome));
        };
        let inspection = inspect_responses_answer(
            response,
            &context.overload_policy,
            &mut retry,
            &outcome.rewritten_after_output,
        )
        .await?;
        let wait = match inspection {
            OverloadInspection::PassOn(response) => {
                return Ok((
                    UpstreamSend::Response {
                        response,
                        forwarded_headers,
                        active_credential,
                        detour,
                    },
                    outcome,
                ));
            }
            OverloadInspection::HandOff(response, retry_after_secs) => {
                outcome.handoff = Some(crate::overload_sequence::HandOff::of(
                    &retry,
                    retry_after_secs,
                ));
                outcome.probe =
                    mitm_probe_template(context, upstream_url, &forwarded_headers, request_body);
                return Ok((
                    UpstreamSend::Response {
                        response,
                        forwarded_headers,
                        active_credential,
                        detour,
                    },
                    outcome,
                ));
            }
            OverloadInspection::Retry(wait) => wait,
        };
        tracing::warn!(
            origin_host,
            attempt = retry.attempts(),
            wait_ms = wait.as_millis(),
            cumulative_wait_ms = retry.waited().as_millis(),
            "Provider overloaded (server_is_overloaded); holding the request and retrying"
        );
        outcome.waits.push(crate::metrics::WaitInterval::starting_now(
            crate::metrics::WaitPhase::RateLimit,
            wait,
        ));
        tokio::time::sleep(wait).await;
        outcome.retries += 1;
        outcome.waited = outcome.waited.saturating_add(wait);
        let next = match forwarded_request_headers(context, origin_host, agent_headers).await {
            Ok(rewritten) => rewritten,
            Err(refusal) => return Ok((UpstreamSend::Refused(refusal), outcome)),
        };
        sent = send_upstream_with_replays(
            context,
            origin_host,
            method,
            upstream_url,
            agent_headers,
            request_body,
            next,
            what,
        )
        .await?;
    }
}

/// Inspect one upstream answer to a Responses inference request for the
/// overload signals (see [`send_upstream_absorbing_overload`]).
async fn inspect_responses_answer(
    response: reqwest::Response,
    policy: &crate::overload::OverloadPolicy,
    retry: &mut crate::overload::OverloadRetry,
    rewritten_after_output: &Arc<std::sync::atomic::AtomicU32>,
) -> Result<OverloadInspection> {
    use crate::overload::{HoldBackVerdict, StreamHoldBack};

    let status = response.status();
    if status.as_u16() == 503 {
        let (response, body) = buffer_fault_body(response).await?;
        let overloaded = body
            .as_deref()
            .is_some_and(|body| crate::overload::is_overload_error_response(503, body));
        if !overloaded {
            return Ok(OverloadInspection::PassOn(response));
        }
        if let Some(wait) = retry.next_wait() {
            return Ok(OverloadInspection::Retry(wait));
        }
        // Budget spent: hand the overload to the agent as a retryable server
        // error with a delay (keeping one the provider supplied), so its own
        // bounded retries apply ([`crate::overload::RETRYABLE_HANDOFF_CODE`]).
        let secs = response
            .headers()
            .get(http::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|secs| *secs > 0)
            .unwrap_or_else(|| retry.handoff_retry_after_secs());
        let body = body
            .as_deref()
            .and_then(|body| crate::overload::retryable_overload_error_body(body, secs))
            .unwrap_or_default();
        let mut headers = response.headers().clone();
        headers.insert(http::header::RETRY_AFTER, HeaderValue::from(secs));
        headers.insert(http::header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        // The hand-off body is written from the decoded content, so it goes
        // out without the provider's coding (decision Q116).
        headers.remove(http::header::CONTENT_ENCODING);
        let mut handed = http::Response::new(reqwest::Body::from(body));
        *handed.status_mut() = response.status();
        *handed.version_mut() = response.version();
        *handed.headers_mut() = headers;
        tracing::warn!(
            attempts = retry.attempts(),
            retry_after_secs = secs,
            "Overload retry budget exhausted; handing the overload to the agent as a retryable error with Retry-After"
        );
        return Ok(OverloadInspection::HandOff(
            reqwest::Response::from(handed),
            secs,
        ));
    }
    if !status.is_success() || !response_is_event_stream(response.headers()) {
        return Ok(OverloadInspection::PassOn(response));
    }

    let version = response.version();
    let mut headers = response.headers().clone();
    let mut upstream = Box::pin(response.bytes_stream());
    let mut hold_back = StreamHoldBack::new(policy.hold_back_bytes);
    let mut verdict = HoldBackVerdict::Holding;
    while verdict == HoldBackVerdict::Holding {
        match upstream.next().await {
            Some(chunk) => {
                let chunk = chunk.context("read a held-back upstream Responses stream")?;
                verdict = hold_back.push(&chunk);
            }
            None => verdict = hold_back.finish(),
        }
    }
    // The delay handed over by a rewrite: the backoff the proxy would have
    // waited next.
    let retry_after_secs = retry.handoff_retry_after_secs();
    let handoff = verdict == HoldBackVerdict::OverloadBeforeOutput;
    if handoff {
        if let Some(wait) = retry.next_wait() {
            return Ok(OverloadInspection::Retry(wait));
        }
        tracing::warn!(
            attempts = retry.attempts(),
            "Overload retry budget exhausted; handing the stream's overload to the agent with a retry delay"
        );
    }

    // Forward the held bytes and the rest of the stream through the rewrite.
    // A rewrite after a hand-off is the hand-off itself, not an absorbed
    // overload, so only post-output rewrites are counted.
    let rewriter = crate::overload::OverloadFailedRewriter::new(retry_after_secs);
    let counter = (!handoff).then(|| rewritten_after_output.clone());
    let body = rewritten_stream_body(hold_back.into_held(), upstream, rewriter, counter);
    // The rewrite can change the body's length.
    headers.remove(http::header::CONTENT_LENGTH);
    let mut rebuilt = http::Response::new(body);
    *rebuilt.status_mut() = status;
    *rebuilt.version_mut() = version;
    *rebuilt.headers_mut() = headers;
    let rebuilt = reqwest::Response::from(rebuilt);
    Ok(if handoff {
        OverloadInspection::HandOff(rebuilt, retry_after_secs)
    } else {
        OverloadInspection::PassOn(rebuilt)
    })
}

/// A response body forwarding `held` and then `upstream`, both through
/// `rewriter`; `counter`, when given, accumulates the rewrites made.
fn rewritten_stream_body<S>(
    held: Vec<u8>,
    upstream: std::pin::Pin<Box<S>>,
    rewriter: crate::overload::OverloadFailedRewriter,
    counter: Option<Arc<std::sync::atomic::AtomicU32>>,
) -> reqwest::Body
where
    S: futures::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
{
    struct State<S: futures::Stream> {
        held: Option<Vec<u8>>,
        upstream: std::pin::Pin<Box<S>>,
        rewriter: crate::overload::OverloadFailedRewriter,
        counter: Option<Arc<std::sync::atomic::AtomicU32>>,
        counted: u32,
        done: bool,
    }
    impl<S: futures::Stream> State<S> {
        fn count(&mut self) {
            let rewritten = self.rewriter.rewritten();
            if let Some(counter) = &self.counter {
                counter.fetch_add(
                    rewritten - self.counted,
                    std::sync::atomic::Ordering::SeqCst,
                );
            }
            self.counted = rewritten;
        }
    }
    let state = State {
        held: Some(held),
        upstream,
        rewriter,
        counter,
        counted: 0,
        done: false,
    };
    let stream = futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(held) = state.held.take() {
                let out = state.rewriter.push(&held);
                state.count();
                if !out.is_empty() {
                    return Some((Ok::<Bytes, reqwest::Error>(Bytes::from(out)), state));
                }
                continue;
            }
            if state.done {
                return None;
            }
            match state.upstream.next().await {
                Some(Ok(chunk)) => {
                    let out = state.rewriter.push(&chunk);
                    state.count();
                    if !out.is_empty() {
                        return Some((Ok(Bytes::from(out)), state));
                    }
                }
                Some(Err(error)) => {
                    state.done = true;
                    return Some((Err(error), state));
                }
                None => {
                    state.done = true;
                    let out = state.rewriter.finish();
                    state.count();
                    if !out.is_empty() {
                        return Some((Ok(Bytes::from(out)), state));
                    }
                }
            }
        }
    });
    reqwest::Body::wrap_stream(stream)
}

/// Publish the prevented-halt evidence of one MITM request whose provider
/// overloads were absorbed, for the recorder to write as an AHR
/// `ProxyRateLimitAbsorbed` event.
fn emit_overload_absorbed(
    context: &MitmProxyContext,
    capture: &MitmCapture,
    outcome: &MitmOverloadOutcome,
) {
    emit_overload_absorbed_event(
        context,
        format!(
            "{}{}@{}",
            capture.origin_host, capture.path, capture.timing.request_started_at_ns
        ),
        outcome.absorbed(capture.status),
        outcome.waited,
    );
}

/// Report what one MITM HTTP Responses inference request delivered to the
/// session's held overload sequence (`crate::overload_sequence`), once its
/// answer was written to the agent: a hand-off, an answer, or an overload the
/// agent re-sends itself.
fn emit_overload_hold(
    context: &MitmProxyContext,
    capture: &MitmCapture,
    outcome: &MitmOverloadOutcome,
) {
    if !outcome.responses_inference {
        return;
    }
    use crate::overload_sequence::Delivered;
    let session = context.cost_capture.attribution.ah_session_id.as_deref().unwrap_or_default();
    if let (Some(_), Some(template)) = (outcome.handoff, outcome.probe.clone()) {
        context.overload_sequences.refresh_probe_template(
            session,
            &capture.usage_headers.request,
            template,
        );
    }
    let delivered = if let Some(handoff) = outcome.handoff {
        Delivered::HandOff(handoff)
    } else if outcome.rewritten_after_output.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        Delivered::RewrittenAfterOutput
    } else if (200..300).contains(&capture.status) {
        Delivered::Answered
    } else {
        Delivered::Failed
    };
    context.overload_sequences.publish(
        context.event_tx.as_ref(),
        session,
        &capture.usage_headers.request,
        crate::notification_socket::overload_hold_transports::MITM_HTTP,
        delivered,
    );
}

/// The largest request body (decoded) a probe template is made from: the
/// whole conversation is read to keep its model and instructions.
const MAX_PROBE_SOURCE_BYTES: usize = 64 * 1024 * 1024;

/// The probe template (`crate::overload_probe`) of a Responses request whose
/// overload is handed back to the agent: `request_body` (decoded from the
/// `Content-Encoding` it went with), reduced to a probe, to be sent to
/// `upstream_url` with `forwarded_headers`, the headers it went upstream
/// with (the session's own credential among them), through the credential
/// broker when the session has one, as [`upstream_request_builder`] sends
/// it. For a WebSocket turn, `request_body` is its `response.create` and
/// `forwarded_headers` the upgrade's: the probe is an HTTPS request to the
/// same URL, so the handshake's own headers, the Responses WebSocket's beta
/// among them, are dropped
/// ([`crate::proxy::http_header_from_websocket_handshake`]). `None` when the
/// body is not a JSON request naming a model, or the broker refuses the URL.
fn mitm_probe_template(
    context: &MitmProxyContext,
    upstream_url: &reqwest::Url,
    forwarded_headers: &[(String, String)],
    request_body: &[u8],
) -> Option<crate::overload_probe::ProbeTemplate> {
    let coding = forwarded_headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, value)| value.as_str());
    let decoded =
        crate::content_coding::decode_content_coding(coding, request_body, MAX_PROBE_SOURCE_BYTES)?;
    let request: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    let (target, relay_headers) = match context.credential_broker.as_ref() {
        None => (upstream_url.clone(), Vec::new()),
        Some(relay) => relay.rewrite(upstream_url).ok()?,
    };
    let mut headers = reqwest::header::HeaderMap::new();
    let header = |name: &str, value: &str| {
        Some((
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).ok()?,
            reqwest::header::HeaderValue::from_str(value).ok()?,
        ))
    };
    for (name, value) in forwarded_headers {
        if !should_forward_request_header(name) {
            continue;
        }
        let Some(value) = crate::proxy::http_header_from_websocket_handshake(name, value) else {
            continue;
        };
        if let Some((name, value)) = header(name, &value) {
            headers.append(name, value);
        }
    }
    // Last, as `upstream_request_builder` adds them.
    for (name, value) in relay_headers {
        if let Some((name, value)) = header(name, &value) {
            headers.insert(name, value);
        }
    }
    crate::overload_probe::ProbeTemplate::new(
        context.http_client.clone(),
        target,
        headers,
        &request,
    )
}

/// Publish the provider refusing the agent's login (NI-AREQ3,
/// `specs/Session-Activity-States.md` § An expired login): `capture` is an
/// answer the MITM passed on, and `body` as much of its body as it kept.
/// Nothing is sent for any other answer
/// ([`crate::notification_socket::passes_on_login_rejection`]: the
/// provider's own `401`, not a local answer, not the organization refusal)
/// or without a listener. Returns whether the answer was one, for the
/// capture session's log (remote mode, [`publish_capture`]).
fn emit_login_rejected(context: &MitmProxyContext, capture: &MitmCapture, body: &[u8]) -> bool {
    if !crate::notification_socket::passes_on_login_rejection(
        capture.status,
        capture.local_answer,
        body,
    ) {
        return false;
    }
    let Some(tx) = context.event_tx.as_ref() else {
        return true;
    };
    let session_id = context.cost_capture.attribution.ah_session_id.clone().unwrap_or_default();
    let event = crate::notification_socket::LoginRejectedData {
        session_id: session_id.into_bytes(),
        upstream_request_id: format!(
            "{}{}@{}",
            capture.origin_host, capture.path, capture.timing.request_started_at_ns
        )
        .into_bytes(),
        provider_host: capture.origin_host.clone().into_bytes(),
        received_at_ns: now_unix_nanos(),
    };
    if let Err(error) = crate::notification_socket::send_login_rejected_event(tx, event) {
        tracing::warn!(%error, "Could not publish the login-rejected notification");
    }
    true
}

/// Publish one request's (or WebSocket turn's) absorbed-overload episode:
/// `attempts` overloads absorbed, `waited` spent retrying. Nothing is sent
/// for an episode without absorbed overloads or without a listener.
fn emit_overload_absorbed_event(
    context: &MitmProxyContext,
    upstream_request_id: String,
    attempts: u32,
    waited: std::time::Duration,
) {
    let Some(tx) = context.event_tx.as_ref().filter(|_| attempts > 0) else {
        return;
    };
    let session_id = context.cost_capture.attribution.ah_session_id.clone().unwrap_or_default();
    let event = crate::notification_socket::RateLimitAbsorbedData {
        session_id: session_id.into_bytes(),
        upstream_request_id: upstream_request_id.into_bytes(),
        attempts,
        cumulative_wait_ms: waited.as_millis() as u64,
        received_at_ns: now_unix_nanos(),
        // The MITM absorbs only OpenAI's `server_is_overloaded` (the `503`
        // and the `response.failed` event): an overload (Session-Analytics M7
        // D2).
        reason: crate::notification_socket::hold_reason_code(
            ah_rest_api_contract::ProxyHoldReason::Overload,
        ),
    };
    if let Err(error) = crate::notification_socket::send_rate_limit_absorbed_event(tx, event) {
        tracing::warn!(%error, "Could not publish the absorbed-overload notification");
    }
}

/// The frame with a retry delay added, when it is a Responses overload event
/// (see [`crate::overload::make_overload_event_retryable`]); `None` for
/// every other frame, which is forwarded as received.
fn websocket_overload_with_retry_after(
    message: &WsMessage,
    retry_after_secs: u64,
) -> Option<WsMessage> {
    let mut value = websocket_payload_json(message)?;
    crate::overload::make_overload_event_retryable(&mut value, retry_after_secs)
        .then(|| WsMessage::Text(value.to_string()))
}

/// What [`UpstreamRequestHooks::rewrite_upstream_headers`] presents upstream.
pub(crate) struct UpstreamHeaders {
    /// The headers to send.
    pub(crate) headers: Vec<(String, String)>,
    /// Which version of a refreshed credential the headers carry, handed
    /// back to [`UpstreamRequestHooks::observe_upstream_status`].
    pub(crate) credential_generation: Option<u64>,
}

/// A request refused (or answered by the proxy itself, see
/// [`UpstreamRequestHooks::answer_locally`]) before anything was sent
/// upstream: the status, an optional `Retry-After` (seconds) and a
/// secret-free body.
#[derive(Debug, Clone)]
pub(crate) struct UpstreamRefusal {
    pub(crate) status: u16,
    pub(crate) retry_after_secs: Option<u64>,
    pub(crate) content_type: &'static str,
    pub(crate) body: String,
}

impl UpstreamRefusal {
    /// The local listener's refusal of a failed account rewrite (`502`).
    fn rewrite_failed(error: &anyhow::Error) -> Self {
        Self {
            status: 502,
            retry_after_secs: None,
            content_type: "text/plain; charset=utf-8",
            body: format!("Account Credential Rewrite Failed: {error}"),
        }
    }

    /// The response headers (besides `content-length`).
    fn headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = vec![("content-type", self.content_type.to_string())];
        if let Some(seconds) = self.retry_after_secs {
            headers.push(("retry-after", seconds.to_string()));
        }
        headers
    }

    /// Write the refusal as an HTTP/1.1 response and close the stream.
    async fn write_http11<W>(&self, writer: &mut W) -> Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let reason = http::StatusCode::from_u16(self.status)
            .ok()
            .and_then(|status| status.canonical_reason())
            .unwrap_or("Refused");
        let mut head = format!(
            "HTTP/1.1 {} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n",
            self.status,
            self.body.len()
        );
        for (name, value) in self.headers() {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        writer.write_all(head.as_bytes()).await?;
        writer.write_all(self.body.as_bytes()).await?;
        writer.shutdown().await?;
        Ok(())
    }

    /// Send the refusal as an HTTP/2 response.
    fn send_h2(&self, respond: &mut h2::server::SendResponse<Bytes>) -> Result<()> {
        let mut builder = http::Response::builder()
            .status(self.status)
            .header(http::header::CONTENT_LENGTH, self.body.len());
        for (name, value) in self.headers() {
            builder = builder.header(name, value);
        }
        let head = builder.body(()).context("build h2 refusal response head")?;
        let mut send_stream =
            respond.send_response(head, false).context("send h2 refusal response head")?;
        send_stream
            .send_data(Bytes::from(self.body.clone().into_bytes()), true)
            .context("send h2 refusal response body")?;
        Ok(())
    }
}

/// Collection mode's answer to a request off its allow-list (AL19): a `403`
/// with a fixed body, counted by host and path template; `None` when the
/// request may be forwarded (or collection mode is off). Applied before any
/// other stage, a WebSocket upgrade included, so nothing of a refused
/// request reaches the provider.
fn collection_refusal(
    context: &MitmProxyContext,
    origin_host: &str,
    method: &str,
    target: &str,
) -> Option<UpstreamRefusal> {
    let guard = context.collection_mode.as_ref()?;
    if guard.allows(origin_host, method, target) {
        return None;
    }
    guard.refuse_request(origin_host, target);
    Some(UpstreamRefusal {
        status: 403,
        retry_after_secs: None,
        content_type: "application/json",
        body: crate::collection_mode::REFUSAL_BODY.to_string(),
    })
}

/// The headers a request is forwarded with: the remote proxy's injection
/// when it installed one, else the local account-cache rewrite (RAR1).
/// Returns the headers, the local active credential (RAR1) and the remote
/// injection's credential generation.
async fn forwarded_request_headers(
    context: &MitmProxyContext,
    origin_host: &str,
    headers: &[(String, String)],
) -> std::result::Result<(RewrittenHeaders, Option<u64>), UpstreamRefusal> {
    forwarded_request_headers_on(context, origin_host, headers, None).await
}

/// [`forwarded_request_headers`] for an attempt sent on the account
/// `detour` instead of the connection's own ([`ReplayDecision::Detour`]),
/// when given.
async fn forwarded_request_headers_on(
    context: &MitmProxyContext,
    origin_host: &str,
    headers: &[(String, String)],
    detour: Option<&str>,
) -> std::result::Result<(RewrittenHeaders, Option<u64>), UpstreamRefusal> {
    // Collection mode (AL19) runs an agent only so that Agent Harbor can read
    // its usage screen: a passive read, which must never opt the account in
    // to a provider feature. The Codex TUI's `/status` asks with Luna
    // Reserve's opt-in set, so the driven agent's usage GET carries
    // `x-openai-codex-luna-reserve`; it is removed here, on every forwarding
    // path (HTTP/1.1, HTTP/2, WebSocket, a replay), before any rewrite
    // (`MAS-INV22`; milestone AL27). An ordinary session, outside collection
    // mode, keeps the header: there the agent applies the reserve.
    let stripped;
    let headers = if context.collection_mode.is_some() {
        stripped = headers
            .iter()
            .filter(|(name, _)| !ah_account_limits::screens::is_passive_read_opt_in(name))
            .cloned()
            .collect::<Vec<_>>();
        stripped.as_slice()
    } else {
        headers
    };
    match &context.upstream_hooks {
        Some(hooks) => match detour {
            Some(account) => {
                hooks.rewrite_upstream_headers_on_detour(origin_host, headers, account)
            }
            None => hooks.rewrite_upstream_headers(origin_host, headers),
        }
        .await
        .map(|rewritten| ((rewritten.headers, None), rewritten.credential_generation)),
        None => context
            .account_cache
            .rewrite(headers)
            .map(|rewritten| (rewritten, None))
            .map_err(|error| UpstreamRefusal::rewrite_failed(&error)),
    }
}

/// Hand the status of an upstream answer to the connection's upstream hooks
/// (see [`UpstreamRequestHooks::observe_upstream_status`]).
async fn observe_upstream_status(
    context: &MitmProxyContext,
    origin_host: &str,
    status: u16,
    attempt: UpstreamAttempt<'_>,
) {
    if let Some(hooks) = &context.upstream_hooks {
        hooks.observe_upstream_status(origin_host, status, attempt).await;
    }
}

/// Open the observation of one exchange — the AHR traffic capture (HD-AREQ5)
/// and the session-silence watch (HD-AREQ2) — when either is on for this
/// session and a recorder can be told. `body` is the request as it goes
/// upstream, after the proxy's own request stages (a shielded body is
/// captured shielded).
#[allow(clippy::too_many_arguments)]
fn begin_traffic_exchange(
    context: &MitmProxyContext,
    transport: crate::traffic_capture::TrafficTransport,
    method: &str,
    host: &str,
    path: &str,
    inference: bool,
    headers: &[(String, String)],
    body: &[u8],
) -> Option<crate::traffic_capture::ObservedExchange> {
    let tx = context.event_tx.as_ref()?;
    context.monitors.begin(
        tx,
        crate::traffic_capture::ExchangeStart {
            transport,
            method,
            host,
            path,
            inference,
            request_headers: headers.to_vec(),
            request_body: body.to_vec(),
        },
    )
}

/// The response head of a reqwest response, for the traffic capture.
fn traffic_response_head(
    traffic: &mut Option<crate::traffic_capture::ObservedExchange>,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) {
    if let Some(traffic) = traffic.as_mut() {
        traffic.set_response_head(status.as_u16(), header_pairs(headers));
    }
}

/// Hand a finished exchange to the capture channel and to the connection's
/// upstream hooks; `detour` is the account a detoured last attempt was
/// sent on ([`ReplayDecision::Detour`]), which the hooks log it against.
fn publish_capture(
    context: &MitmProxyContext,
    capture: &MitmCapture,
    detour: Option<&str>,
    login_rejected: bool,
) {
    if let Some(tx) = &context.capture_tx {
        let _ = tx.send(capture.clone());
    }
    if let Some(hooks) = &context.upstream_hooks {
        hooks.record_exchange(capture, detour, login_rejected);
    }
}

/// Hand a finished inference exchange to the connection's upstream hooks for
/// its usage record (LRC-AREQ1); nothing for any other request.
fn publish_usage(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
    detour: Option<&str>,
) {
    if !inference_endpoint {
        return;
    }
    if let Some(hooks) = &context.upstream_hooks {
        hooks.record_usage(capture, request_body, response_body, detour);
    }
    if let Some(holder) = &context.context_holder {
        hold_for_context_breakdown(holder, capture, request_body, response_body);
    }
}

/// LRC-AREQ4: a local capture's completed `main` request with usage is the one
/// a context breakdown describes; its body stays in this process's memory.
/// Reads the exchange exactly as the usage record of the recorder's feed does
/// (`llm_api_call_data_with`, [`ah_llm_usage::usage_event`]), so the request id,
/// role, usage and window are the record's own.
fn hold_for_context_breakdown(
    holder: &crate::context_breakdown::ContextHolder,
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
) {
    let call = llm_api_call_data_with(capture, request_body, response_body, None);
    let event = ah_llm_usage::usage_event(
        &ah_llm_usage::CapturedUsage {
            request_id: &call.usage_facts.request_id,
            role: &call.usage_facts.role,
            model: &call.model,
            raw_usage_json: &call.raw_usage_json,
            input_tokens: call.input_tokens,
            output_tokens: call.output_tokens,
            estimated: call.usage_facts.estimated,
            started_at_ns: call.request_started_at_ns,
            completed_at_ns: call.received_at_ns,
            context_window_tokens: effective_window_of(
                capture,
                &String::from_utf8_lossy(&call.model),
            ),
            ..Default::default()
        },
        ah_llm_usage::UsageSource::LocalProxy,
    );
    let user_agent = capture
        .usage_headers
        .request
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        .map_or("", |(_, value)| value.as_str());
    holder.hold_completed(&crate::context_breakdown::HoldCompleted {
        session: ah_context_channel::LOCAL_SESSION_KEY,
        record: &event,
        body: request_body,
        path: &capture.path,
        user_agent,
    });
}

/// Whether a request for `origin_host` may be served on this connection
/// (see [`MitmProxyContext::tunnel_host`]). A request for another host is
/// answered `421 Misdirected Request`, which tells a client that coalesced
/// it onto this connection to retry on a new one (RFC 9110 §15.5.20,
/// <https://www.rfc-editor.org/rfc/rfc9110#section-15.5.20>).
fn request_host_matches_tunnel(context: &MitmProxyContext, origin_host: &str) -> bool {
    context
        .tunnel_host
        .as_deref()
        .is_none_or(|tunnel_host| tunnel_host == origin_host)
}

/// A TLS certificate resolver that picks its answer by the ClientHello's
/// SNI, among certified keys already bound to the host sets their own CAs
/// permit (decision Q113, "per-host CA selection").
///
/// [`Self::resolve`] returns `None` — aborting the handshake — for an SNI
/// matching no entry, so a host none of the configured CAs permits fails
/// closed rather than falling through to any of them.
struct MultiCaCertResolver {
    /// `(hosts this entry's CA permits, its certified leaf key)`, in the
    /// priority order [`multi_ca_server_config`] built them in.
    entries: Vec<(HashSet<String>, Arc<CertifiedKey>)>,
}

impl std::fmt::Debug for MultiCaCertResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiCaCertResolver")
            .field(
                "hosts",
                &self.entries.iter().map(|(hosts, _)| hosts).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ResolvesServerCert for MultiCaCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let host = normalize_host(client_hello.server_name()?);
        self.entries
            .iter()
            .find(|(hosts, _)| hosts.contains(&host))
            .map(|(_, key)| Arc::clone(key))
    }
}

/// Build a TLS server config that resolves its leaf certificate per
/// connection by SNI among `cas`, instead of signing one certificate for
/// every one of `subject_names` under a single CA (decision Q113, "per-host
/// CA selection"; `specs/Remote-LLM-Proxy-Trust.md` § Per-host CA
/// selection).
///
/// `cas` is `(cert_pem, key_pem)`, highest priority first. For each one this
/// reads its own name-constraints extension ([`crate::remote::ca::inspect`])
/// and issues a leaf naming exactly the subset of `subject_names` it
/// permits and no earlier entry already claimed — so the first CA in order
/// that permits a host signs for it, exactly like
/// [`crate::remote::state::dns_name_permitted`] is used elsewhere to pick a
/// CA for a host. A CA that permits none of `subject_names` contributes no
/// certificate. A `subject_names` entry no `cas` permits gets no certificate
/// from this config at all: [`MultiCaCertResolver::resolve`] then returns
/// `None` for it and the handshake fails closed — never falling back to an
/// unconstrained or wider CA. A caller that wants a catch-all adds it to
/// `cas` explicitly, as the last entry.
fn multi_ca_server_config(
    subject_names: &[String],
    cas: &[(String, String)],
    enable_http2: bool,
) -> Result<ServerConfig> {
    if cas.is_empty() {
        bail!("multi-CA MITM requires at least one CA");
    }
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut covered: HashSet<String> = HashSet::new();
    let mut entries: Vec<(HashSet<String>, Arc<CertifiedKey>)> = Vec::new();
    for (cert_pem, key_pem) in cas {
        let inspected = crate::remote::ca::inspect(cert_pem).context("inspect MITM CA")?;
        let constraints = inspected
            .name_constraints
            .as_ref()
            .map(|extension| extension.constraints.clone())
            .unwrap_or_default();
        let hosts: Vec<String> = subject_names
            .iter()
            .filter(|host| {
                !covered.contains(*host)
                    && crate::remote::state::dns_name_permitted(&constraints, host)
            })
            .cloned()
            .collect();
        if hosts.is_empty() {
            continue;
        }
        let leaf = issue_server_certificate(cert_pem, key_pem, &hosts)
            .context("issue MITM listener certificate")?;
        let ca_der = first_pem_cert_der(cert_pem).context("decode CA cert PEM")?;
        let certified_key = CertifiedKey::from_der(
            vec![
                CertificateDer::from(leaf.cert_der),
                CertificateDer::from(ca_der),
            ],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            &provider,
        )
        .context("build MITM leaf certified key")?;
        covered.extend(hosts.iter().cloned());
        entries.push((hosts.into_iter().collect(), Arc::new(certified_key)));
    }
    if entries.is_empty() {
        bail!("none of the configured CAs permit any routed host");
    }

    let mut tls_config = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .context("configure MITM TLS protocol versions")?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(MultiCaCertResolver { entries }));
    // Same ALPN policy as the single-CA config.
    tls_config.alpn_protocols = if enable_http2 {
        vec![b"h2".to_vec(), b"http/1.1".to_vec()]
    } else {
        vec![b"http/1.1".to_vec()]
    };
    Ok(tls_config)
}

/// The interception TLS server config of a listener whose hosts are all
/// signed under one CA: one leaf naming every one of `subject_names`, served
/// with the CA certificate as its chain.
///
/// Shared by the LLM capture listener ([`MitmInterceptor`]) and the SaaS
/// connector egress broker (`crate::connector_broker`), so both present the
/// same certificate shape to the clients that trust their CA.
pub(crate) fn single_ca_server_config(
    ca_cert_pem: &str,
    ca_key_pem: &str,
    subject_names: &[String],
    enable_http2: bool,
) -> Result<ServerConfig> {
    let server_cert = issue_server_certificate(ca_cert_pem, ca_key_pem, subject_names)
        .context("issue MITM listener certificate")?;
    let ca_der = first_pem_cert_der(ca_cert_pem).context("decode CA cert PEM")?;

    let mut tls_config =
        ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .context("configure MITM TLS protocol versions")?
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(server_cert.cert_der),
                    CertificateDer::from(ca_der),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_cert.key_der)),
            )
            .context("build MITM TLS server config")?;
    // Advertise both protocols by default. Some provider clients, especially
    // modern Node and Rust stacks, request h2 explicitly and will fail the TLS
    // handshake if the MITM endpoint does not negotiate it. The launcher can
    // opt specific agents down to HTTP/1.1-only when their h2 streaming path
    // does not complete cleanly through the raw MITM.
    tls_config.alpn_protocols = if enable_http2 {
        vec![b"h2".to_vec(), b"http/1.1".to_vec()]
    } else {
        vec![b"http/1.1".to_vec()]
    };
    Ok(tls_config)
}

/// Issue a server certificate from local CA PEM material.
pub fn issue_server_certificate(
    ca_cert_pem: &str,
    ca_key_pem: &str,
    subject_names: &[String],
) -> Result<GeneratedServerCertificate> {
    if subject_names.is_empty() {
        bail!("server certificate requires at least one subject name");
    }

    let ca_params =
        CertificateParams::from_ca_cert_pem(ca_cert_pem).context("parse CA certificate")?;
    let ca_key = KeyPair::from_pem(ca_key_pem).context("parse CA key")?;
    let ca_cert = ca_params.self_signed(&ca_key).context("reconstruct CA issuer")?;

    let leaf_key = KeyPair::generate().context("generate leaf key")?;
    let mut leaf_params =
        CertificateParams::new(subject_names.to_vec()).context("build leaf params")?;
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // OpenSSL 3's strict verifier requires the leaf to identify its issuer by
    // key, not only by distinguished name. This is also the normal RFC 5280
    // chain-building signal for a CA-signed certificate.
    // https://www.rfc-editor.org/rfc/rfc5280#section-4.2.1.1
    leaf_params.use_authority_key_identifier_extension = true;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .context("sign leaf certificate")?;

    Ok(GeneratedServerCertificate {
        cert_pem: leaf_cert.pem(),
        key_pem: leaf_key.serialize_pem(),
        cert_der: leaf_cert.der().to_vec(),
        key_der: leaf_key.serialize_der(),
    })
}

async fn handle_tls_connection<S>(
    stream: &mut S,
    alpn_protocol: Option<&[u8]>,
    context: MitmProxyContext,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if alpn_protocol == Some(b"h2") {
        return handle_h2_connection(stream, context).await;
    }

    handle_http11_connection(stream, context).await
}

async fn handle_http11_connection<S>(stream: &mut S, context: MitmProxyContext) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = read_http11_request(stream).await?;
    handle_http11_request(stream, request, context).await
}

async fn handle_http11_request<S>(
    stream: &mut S,
    mut request: RawHttpRequest,
    context: MitmProxyContext,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let origin_host = normalize_host(&request.host);
    if !request_host_matches_tunnel(&context, &origin_host) {
        write_error_response(stream, 421, "Misdirected Request").await?;
        return Ok(());
    }
    let route = lookup_route(
        &context.routes,
        &origin_host,
        authority_host_and_port(&request.host).1,
    )
    .ok_or_else(|| anyhow!("no MITM route configured for host {}", origin_host))?;
    let (mut upstream_url, inference_endpoint) =
        upstream_url_for_request(route, &origin_host, &request.method, &request.target)?;
    if let Some(hooks) = &context.upstream_hooks {
        hooks.rewrite_upstream_url(&mut upstream_url);
    }
    if context.pin_upstream_origin {
        ensure_route_origin(route, &upstream_url)?;
    }
    if let Some(refusal) = context.upstream_hooks.as_ref().and_then(|hooks| {
        hooks.refuse_upstream_request(&origin_host, &request.method, &upstream_url)
    }) {
        refusal.write_http11(stream).await?;
        return Ok(());
    }
    if let Some(refusal) =
        collection_refusal(&context, &origin_host, &request.method, &request.target)
    {
        refusal.write_http11(stream).await?;
        return Ok(());
    }
    // Shared Agent Configuration's proxy delivery reads the request (it never
    // changes one, SAC-AREQ10): agy's first model request is checked for a
    // recognised `listExperiments` exchange before it.
    if let Some(delivery) = &context.agent_config_delivery {
        delivery.observe_request(&origin_host, &request.method, &request.target);
    }
    // LRC-AREQ4: the request in flight is kept aside, in memory only, until its
    // usage completes.
    if let Some(holder) = &context.context_holder {
        holder.hold_in_flight(ah_context_channel::LOCAL_SESSION_KEY, &request.body);
    }
    if let Some(hooks) = &context.upstream_hooks {
        hooks.observe_agent_request(&origin_host, &request.headers, &request.body);
        if let Some(answer) = hooks
            .answer_locally(
                &origin_host,
                &request.method,
                &request.target,
                &request.headers,
                &request.body,
            )
            .await
        {
            answer.write_http11(stream).await?;
            return Ok(());
        }
    }

    if is_websocket_upgrade(&request) {
        return proxy_http11_websocket(
            stream,
            request,
            origin_host,
            upstream_url,
            inference_endpoint,
            context,
        )
        .await;
    }

    // SAC-M16 phase 2c, Shared Agent Configuration's read injection: decided
    // from the request as the agent sent it, which is only read (SAC-AREQ10;
    // `crate::read_injection`). A request answered below without a provider
    // response (the bootstrap, a refusal) drops the plan, so the next trigger
    // fires again.
    let read_plan = read_injection_plan_for(
        &context,
        inference_endpoint,
        &request.method,
        &request.target,
        &request.headers,
        &request.body,
    );
    // Agent Notification Channel M9: the session's first qualifying request is
    // answered with the synthesized `ah agent notifications` launch turn and never
    // forwarded; every later request has that turn folded out before it goes
    // upstream (and before shielding and recording, which see what the
    // provider is sent).
    let request_body = match apply_monitor_bootstrap(
        &context,
        &request.method,
        &request.target,
        &request.headers,
        request.body,
    )
    .await
    {
        BootstrapStage::Respond(response) => {
            write_http11_synthetic_response(stream, &response).await?;
            return Ok(());
        }
        BootstrapStage::Forward(body) => body,
    };
    // Agent Notification Channel M5: fold delivered notes out of the history
    // the agent replays, and decide whether this response may carry one.
    let (request_body, note_wire) = apply_note_stage(
        &context,
        &request.method,
        &request.target,
        &request.headers,
        request_body,
    );
    // Asynchronous question rewrite (AP-AREQ1): read the request's live tool
    // catalog for the shell tool a question call may become.
    let question_plan = question_plan_for(
        &context,
        &request.method,
        &request.target,
        &request.headers,
        &request_body,
    );

    // Secret shielding (M1 known values + M3 backstop): tokenize secret values in
    // the parsed inference request body before it leaves the trust boundary. The
    // shielded body is what we relay upstream AND what we record downstream, so
    // the real secret never reaches the provider nor an AHR record. In `strict`
    // mode an unscannable body is blocked here rather than relayed unshielded.
    let request_body = match shield_outbound_request_body(
        &context,
        inference_endpoint,
        &origin_host,
        &request_body,
        header_value(&request.headers, "content-encoding"),
    ) {
        OutboundShieldResult::Forward(bytes) => bytes,
        OutboundShieldResult::ForwardDecoded(bytes) => {
            declare_uncoded_request_body(&mut request.headers, bytes.len());
            bytes
        }
        OutboundShieldResult::Blocked(reason) => {
            write_error_response(stream, 400, &format!("Secret Shielding Blocked: {reason}"))
                .await?;
            return Ok(());
        }
    };
    // FM-AREQ37: a Manager fork's unstable prefix details are rewritten back
    // to its baseline's, after shielding so the ledger and the provider see
    // the same bytes, and before the feed stage reads the body.
    let request_body = apply_prefix_normalization(
        &context,
        &request.method,
        &request.target,
        &request.headers,
        request_body,
    );
    // FM-AREQ36: a Manager baseline's journal-feed turn is answered here,
    // after shielding so that a warm call sends the provider exactly what a
    // forwarded request would carry.
    let request_body = match apply_manager_feed_stage(
        &context,
        &origin_host,
        &upstream_url,
        &request.method,
        &request.target,
        &request.headers,
        request_body,
    )
    .await
    {
        FeedStageOutcome::Respond(response) => {
            write_http11_synthetic_response(stream, &response).await?;
            return Ok(());
        }
        FeedStageOutcome::Refuse(status, reason) => {
            write_error_response(stream, status, reason).await?;
            return Ok(());
        }
        FeedStageOutcome::Forward(body) => body,
    };

    // The body as the proxy's own readers see it (the span, the semantic
    // events, the usage record, the account cache, `requests.jsonl`): decoded
    // from its `Content-Encoding`. What goes upstream stays `request_body`.
    let readable = readable_request_body(&request.headers, &request_body);

    // OpenTelemetry (M1): the exchange's LLM span, started on the shielded body.
    let (otel_span, mut content_tap) = start_mitm_llm_span(
        &context,
        inference_endpoint,
        &request.headers,
        &request.method,
        &request.target,
        &readable.bytes,
    );

    // RAR1: present the active account's credential material in place of the
    // agent's account-bound headers. A rewrite that cannot be applied (an
    // active-account file naming an unknown profile) fails the request closed
    // rather than forwarding the agent's own credential.
    let first_headers =
        match forwarded_request_headers(&context, &origin_host, &request.headers).await {
            Ok(rewritten) => rewritten,
            Err(refusal) => {
                refusal.write_http11(stream).await?;
                return Ok(());
            }
        };
    // HD-AREQ5: the exchange as the agent made it, for the session's AHR file.
    let mut traffic = begin_traffic_exchange(
        &context,
        crate::traffic_capture::TrafficTransport::Http,
        &request.method,
        &origin_host,
        &request.target,
        inference_endpoint,
        &request.headers,
        &request_body,
    );
    let plaintext_exchange = match &context.plaintext_recorder {
        Some(recorder) => Some(
            recorder
                .start(
                    "HTTP/1.1",
                    &request.method,
                    &request.target,
                    Some(&request.host),
                    request.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
                    &request_body,
                )
                .await
                .context("write plaintext HTTP/1.1 request artifact")?,
        ),
        None => None,
    };

    // Spend circuit-breaker (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"):
    // a refused turn is answered on this connection, and nothing is sent
    // upstream.
    if let Some(gate) = context.spend_gate.as_ref().filter(|_| inference_endpoint) {
        let model = mitm_request_model(&readable.bytes);
        if let Some(refusal) = crate::spend_gate::admit(gate, &model).await? {
            if let Some(tx) = context.event_tx.as_ref() {
                crate::spend_gate::send_signals(tx, &refusal.signals);
            }
            crate::spend_gate::write_http11_refusal(stream, &refusal).await?;
            return Ok(());
        }
    }

    // Tool results are carried by the next request, so record that evidence
    // before forwarding upstream. Codex may reset an HTTP/2 response stream
    // after it has received enough output to continue; tying request evidence
    // to response completion would then leave the preceding tool unresolved.
    let deferred_tool_results =
        context.event_tx.as_ref().filter(|_| inference_endpoint).map(|tx| {
            let tool_use_ids = emit_mitm_request_events_with_state(
                tx,
                &context.expected_tools,
                &context.completed_tools,
                &context.consumed_codex_collaboration_messages,
                &request.target,
                &readable.bytes,
            );
            DeferredRequestToolResultsGuard::new(
                tx.clone(),
                context.expected_tools.clone(),
                context.completed_tools.clone(),
                tool_use_ids,
            )
        });

    // Session-Analytics M0 agent-wait-time capture: measure the live request
    // window (wall-clock start + total latency) around the upstream forward so
    // the emitted `LlmApiCallData` carries real timing, not zeros.
    let request_started_at_ns = now_unix_nanos();
    let request_started = std::time::Instant::now();
    let (sent, overload) = send_upstream_absorbing_overload(
        &context,
        &origin_host,
        &request.method,
        &upstream_url,
        &request.headers,
        &request_body,
        first_headers,
        "forward upstream request",
        inference_endpoint && is_responses_inference_request(&request.method, &request.target),
    )
    .await?;
    if let Some(deferred_tool_results) = deferred_tool_results {
        deferred_tool_results.emit();
    }
    let (response, forwarded_headers, active_credential, detour) = match sent {
        UpstreamSend::Response {
            response,
            forwarded_headers,
            active_credential,
            detour,
        } => (response, forwarded_headers, active_credential, detour),
        UpstreamSend::Refused(refusal) => {
            refusal.write_http11(stream).await?;
            return Ok(());
        }
    };
    // A proxy-made answer is not an upstream response (RUM-AREQ2).
    let local_answer = is_local_answer(&response);
    let status = response.status();
    let headers = response.headers().clone();
    // Account Limits Dashboard AL2: the limit headers of every response,
    // successful or not, attributed to the credential this request carried.
    record_account_limit_headers(
        &context,
        inference_endpoint,
        status.as_u16(),
        active_credential.as_ref(),
        header_pairs(&headers),
    );
    let retry_after = retry_after_header(&headers);
    let mut plaintext_response_body = match &plaintext_exchange {
        Some(exchange) => Some(
            exchange
                .begin_response("HTTP/1.1", status, &headers)
                .await
                .context("write plaintext HTTP/1.1 response artifact")?,
        ),
        None => None,
    };
    traffic_response_head(&mut traffic, status, &headers);
    // SAC-M16 phase 2c: a response whose model turn the read injection
    // replaces carries no note and no question rewrite (the turn they would
    // edit is withheld), and is marked `x-agent-harbor-synthesized:
    // read-injection`.
    let mut read_stream = read_injection_stream_for(read_plan, status, &headers);
    let (note_stage, question_stage) = if read_stream.is_some() {
        (None, None)
    } else {
        (
            note_stage_for(&context, note_wire, status, &headers),
            question_stage_for(question_plan, status, &headers),
        )
    };
    let marked_headers;
    let agent_headers = if read_stream.is_some() {
        marked_headers = read_injection_response_headers(&headers);
        &marked_headers
    } else {
        &headers
    };
    // SAC-AREQ8: Antigravity CLI's `listExperiments` answer is read whole and
    // relayed with its rule flag turned on (`crate::agent_config_delivery`).
    let flag_stage = context
        .agent_config_delivery
        .as_deref()
        .filter(|stage| stage.edits(&origin_host, &request.method, &request.target));
    let StreamedResponse {
        body_bytes: response_body_bytes,
        summary: response_summary,
        first_usage_at_ns,
        cut,
    } = match flag_stage {
        Some(stage) => {
            write_http11_held_answer(
                stream,
                status,
                &headers,
                response,
                plaintext_response_body.as_mut(),
                traffic.as_mut(),
                stage,
                &origin_host,
            )
            .await?
        }
        None => {
            write_http11_upstream_response_stream(
                stream,
                status,
                agent_headers,
                response,
                plaintext_response_body.as_mut(),
                traffic.as_mut(),
                note_stage,
                question_stage,
                read_stream.as_mut(),
                inference_endpoint && response_is_event_stream(&headers),
                rehydrator_for(&context, inference_endpoint),
                context.allowlist.as_ref().filter(|_| inference_endpoint),
                &context,
                &origin_host,
                content_tap.as_mut(),
            )
            .await?
        }
    };
    let latency_ms = request_started.elapsed().as_millis() as u64;

    let capture = MitmCapture {
        origin_host,
        upstream_url: upstream_url.to_string(),
        method: request.method,
        path: request.target,
        status: status.as_u16(),
        request_body_bytes: request_body.len(),
        response_body_bytes,
        timing: RequestTiming {
            request_started_at_ns,
            latency_ms,
            // No credential recovery happens on this path; the only
            // proxy-attributable wait is overload absorption's.
            credential_wait_ms: 0,
            rate_limit_wait_ms: overload.waited.as_millis() as u64,
            first_usage_at_ns,
        },
        usage_headers: UsageHeaders::keep(&request.headers, &owned_header_pairs(&headers)),
        local_answer,
    };
    finish_mitm_llm_span(
        &context,
        otel_span,
        content_tap,
        MitmSpanExchange {
            capture: &capture,
            request_body: &readable.bytes,
            response_body: &response_summary,
            waits: &overload.waits,
            active_credential: active_credential.as_ref(),
        },
    );
    emit_overload_absorbed(&context, &capture, &overload);
    emit_overload_hold(&context, &capture, &overload);
    let login_rejected = emit_login_rejected(&context, &capture, &response_summary);
    // Account Limits Dashboard AL8: an agent's own usage call.
    record_account_usage_body(
        &context,
        active_credential.as_ref(),
        &capture,
        &headers,
        &response_summary,
    );
    publish_capture(&context, &capture, detour.as_deref(), login_rejected);
    publish_usage(
        &context,
        inference_endpoint,
        &capture,
        &readable.bytes,
        &response_summary,
        detour.as_deref(),
    );
    // Spend settlement (`specs/Spend-Circuit-Breakers.md` §"Boundary 1",
    // item 3): the completed turn's usage is recorded, and the signals it
    // raised go to the session's recorder.
    if let Some(gate) = context.spend_gate.as_ref().filter(|_| inference_endpoint) {
        let dialect = ah_llm_cost::UsageDialect::from_path(&capture.path);
        let model = mitm_request_model(&readable.bytes);
        let request_id = uuid::Uuid::now_v7().to_string();
        let turn = crate::spend_gate::WireTurn {
            request_id: &request_id,
            dialect,
            provider: dialect.provider().unwrap_or("unknown"),
            model: &model,
            credential_account: None,
            body: &response_summary,
        };
        let signals = crate::spend_gate::settle(gate, &turn, status.as_u16()).await;
        if let Some(tx) = context.event_tx.as_ref() {
            crate::spend_gate::send_signals(tx, &signals);
        }
    }
    if let Some(tx) = context.event_tx.as_ref().filter(|_| inference_endpoint) {
        emit_mitm_events_with_state(
            tx,
            &context.expected_tools,
            &context.completed_tools,
            &context.consumed_codex_collaboration_messages,
            &capture,
            &readable.bytes,
            &response_summary,
            read_stream
                .as_ref()
                .and_then(crate::read_injection::ReadInjectionStream::delivered_when_injected),
            Some(&context.cost_capture),
            traffic
                .as_ref()
                .and_then(crate::traffic_capture::ObservedExchange::captured_exchange_id),
        );
    }
    record_account_cache_exchange(
        &context,
        inference_endpoint,
        AccountCacheExchange {
            capture: &capture,
            active: active_credential.as_ref(),
            forwarded_headers: &forwarded_headers,
            request_body: &readable.bytes,
            response_body: &response_summary,
            retry_after: retry_after.as_deref(),
        },
    );

    // Tee the shielded request into the single consolidated RequestRecorder so
    // this transparent path refreshes the same corpus the mock path does.
    tee_request_record(
        context.request_record_tee.as_ref(),
        inference_endpoint,
        &capture.origin_host,
        &readable.bytes,
        readable.undecoded_coding.as_deref(),
    );
    release_plaintext_exchange(&context, plaintext_exchange.as_ref()).await;
    // A cut stream was published above as the exchange it was; its traffic
    // capture is left to publish itself incomplete, and the error ends the
    // connection as it always did.
    if let Some(cut) = cut {
        return Err(cut);
    }
    if let Some(traffic) = traffic {
        traffic.complete();
    }

    Ok(())
}

async fn handle_h2_connection<S>(stream: &mut S, context: MitmProxyContext) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut connection = h2::server::handshake(stream).await.context("accept h2 connection")?;

    while let Some(request) = connection.accept().await {
        let (request, respond) = match request {
            Ok(request) => request,
            Err(error) => {
                tracing::warn!(%error, "raw TLS MITM HTTP/2 stream accept failed");
                break;
            }
        };
        let context = context.clone();

        tokio::spawn(async move {
            if let Err(error) = handle_h2_request(request, respond, context).await {
                tracing::warn!(%error, "raw TLS MITM HTTP/2 stream failed");
            }
        });
    }

    Ok(())
}

async fn handle_h2_request(
    request: http::Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    context: MitmProxyContext,
) -> Result<()> {
    let (parts, body_stream) = request.into_parts();
    let method = parts.method.to_string();
    let target = parts.uri.path_and_query().map(|path| path.as_str()).unwrap_or("/");
    let authority = parts
        .uri
        .authority()
        .map(|authority| authority.as_str())
        .or_else(|| parts.headers.get(http::header::HOST).and_then(|value| value.to_str().ok()))
        .ok_or_else(|| anyhow!("HTTP/2 request is missing :authority"))?;
    let origin_host = normalize_host(authority);
    let mut request_headers = parts
        .headers
        .iter()
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect::<Vec<_>>();
    if !request_host_matches_tunnel(&context, &origin_host) {
        let head = http::Response::builder()
            .status(http::StatusCode::MISDIRECTED_REQUEST)
            .body(())
            .context("build h2 misdirected-request response")?;
        respond
            .send_response(head, true)
            .context("send h2 misdirected-request response")?;
        return Ok(());
    }
    let route = lookup_route(
        &context.routes,
        &origin_host,
        authority_host_and_port(authority).1,
    )
    .ok_or_else(|| anyhow!("no MITM route configured for host {}", origin_host))?;
    let (mut upstream_url, inference_endpoint) =
        upstream_url_for_request(route, &origin_host, &method, target)?;
    if let Some(hooks) = &context.upstream_hooks {
        hooks.rewrite_upstream_url(&mut upstream_url);
    }
    if context.pin_upstream_origin {
        ensure_route_origin(route, &upstream_url)?;
    }
    if let Some(refusal) = context
        .upstream_hooks
        .as_ref()
        .and_then(|hooks| hooks.refuse_upstream_request(&origin_host, &method, &upstream_url))
    {
        refusal.send_h2(&mut respond)?;
        return Ok(());
    }
    if let Some(refusal) = collection_refusal(&context, &origin_host, &method, target) {
        refusal.send_h2(&mut respond)?;
        return Ok(());
    }
    // Shared Agent Configuration's proxy delivery: see the HTTP/1.1 path.
    if let Some(delivery) = &context.agent_config_delivery {
        delivery.observe_request(&origin_host, &method, target);
    }

    // RLP-AREQ9: a gRPC call's request body is streamed upstream as it
    // arrives, so a client-streaming or bidirectional call (agy's voice
    // methods) is served full duplex instead of waiting for a request stream
    // that ends only after the answers it reads. Only where no stage needs
    // the whole body: inference requests (secret shielding, the Manager feed,
    // prefix normalization, the notes and the bootstrap, usage and the
    // spend gate read it) and the requests the connection's hooks decide by
    // their body ([`UpstreamRequestHooks::streams_request_body`]) are read
    // whole, as every other request is. Every check above, on the request
    // head, has run, and the headers are rewritten (credential injection,
    // its refusals) below before anything is sent upstream.
    let streams_body = !inference_endpoint
        && is_grpc_request(&request_headers)
        && context.upstream_hooks.as_ref().is_none_or(|hooks| {
            hooks.streams_request_body(&origin_host, &method, upstream_url.path())
        });
    let (request_body, mut streamed_body) = if streams_body {
        (Vec::new(), Some(body_stream))
    } else {
        let mut body_stream = body_stream;
        (read_h2_request_body(&mut body_stream).await?, None)
    };
    if let Some(holder) = &context.context_holder {
        holder.hold_in_flight(ah_context_channel::LOCAL_SESSION_KEY, &request_body);
    }
    if let Some(hooks) = &context.upstream_hooks {
        hooks.observe_agent_request(&origin_host, &request_headers, &request_body);
        if let Some(answer) = hooks
            .answer_locally(
                &origin_host,
                &method,
                target,
                &request_headers,
                &request_body,
            )
            .await
        {
            answer.send_h2(&mut respond)?;
            return Ok(());
        }
    }

    // SAC-M16 phase 2c: see the HTTP/1.1 path.
    let read_plan = read_injection_plan_for(
        &context,
        inference_endpoint,
        &method,
        target,
        &request_headers,
        &request_body,
    );
    // Agent Notification Channel M9: see the HTTP/1.1 path.
    let request_body =
        match apply_monitor_bootstrap(&context, &method, target, &request_headers, request_body)
            .await
        {
            BootstrapStage::Respond(response) => {
                send_h2_synthetic_response(respond, &response).await?;
                return Ok(());
            }
            BootstrapStage::Forward(body) => body,
        };
    // Agent Notification Channel M5: see the HTTP/1.1 path.
    let (request_body, note_wire) =
        apply_note_stage(&context, &method, target, &request_headers, request_body);
    let question_plan =
        question_plan_for(&context, &method, target, &request_headers, &request_body);

    // Secret shielding (M1 known values + M3 backstop): tokenize secret values in
    // the parsed inference request body before relay. The shielded body is
    // relayed upstream and recorded downstream, so the real secret reaches
    // neither the provider nor an AHR record. In `strict` mode an unscannable
    // body is blocked here rather than relayed unshielded.
    let request_body = match shield_outbound_request_body(
        &context,
        inference_endpoint,
        &origin_host,
        &request_body,
        header_value(&request_headers, "content-encoding"),
    ) {
        OutboundShieldResult::Forward(bytes) => bytes,
        OutboundShieldResult::ForwardDecoded(bytes) => {
            declare_uncoded_request_body(&mut request_headers, bytes.len());
            bytes
        }
        OutboundShieldResult::Blocked(reason) => {
            let body = format!("Secret Shielding Blocked: {reason}");
            let response_head = http::Response::builder()
                .status(400)
                .header(http::header::CONTENT_LENGTH, body.len())
                .body(())
                .context("build h2 block response head")?;
            let mut send_stream = respond
                .send_response(response_head, false)
                .context("send h2 block response head")?;
            send_stream
                .send_data(Bytes::from(body.into_bytes()), true)
                .context("send h2 block response body")?;
            return Ok(());
        }
    };
    // FM-AREQ37: see the HTTP/1.1 path.
    let request_body =
        apply_prefix_normalization(&context, &method, target, &request_headers, request_body);
    // FM-AREQ36: see the HTTP/1.1 path.
    let request_body = match apply_manager_feed_stage(
        &context,
        &origin_host,
        &upstream_url,
        &method,
        target,
        &feed_stage_headers(&parts.headers, &request_headers),
        request_body,
    )
    .await
    {
        FeedStageOutcome::Respond(response) => {
            send_h2_synthetic_response(respond, &response).await?;
            return Ok(());
        }
        FeedStageOutcome::Refuse(status, reason) => {
            let head = http::Response::builder()
                .status(status)
                .header(http::header::CONTENT_LENGTH, reason.len())
                .body(())
                .context("build h2 feed refusal head")?;
            let mut send_stream =
                respond.send_response(head, false).context("send h2 feed refusal head")?;
            send_h2_data(
                &mut send_stream,
                Bytes::from_static(reason.as_bytes()),
                true,
            )
            .await?;
            return Ok(());
        }
        FeedStageOutcome::Forward(body) => body,
    };

    // The body as the proxy's own readers see it: see the HTTP/1.1 path.
    let readable = readable_request_body(&request_headers, &request_body);

    // OpenTelemetry (M1): see the HTTP/1.1 path.
    let (otel_span, mut content_tap) = start_mitm_llm_span(
        &context,
        inference_endpoint,
        &request_headers,
        &method,
        target,
        &readable.bytes,
    );

    // RAR1: see the HTTP/1.1 path.
    let first_headers =
        match forwarded_request_headers(&context, &origin_host, &request_headers).await {
            Ok(rewritten) => rewritten,
            Err(refusal) => {
                refusal.send_h2(&mut respond)?;
                return Ok(());
            }
        };
    // HD-AREQ5: see the HTTP/1.1 path.
    let mut traffic = begin_traffic_exchange(
        &context,
        crate::traffic_capture::TrafficTransport::Http,
        &method,
        &origin_host,
        target,
        inference_endpoint,
        &request_headers,
        &request_body,
    );
    let plaintext_exchange = match &context.plaintext_recorder {
        Some(recorder) => Some(
            recorder
                .start(
                    "HTTP/2",
                    &method,
                    target,
                    Some(authority),
                    request_headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
                    &request_body,
                )
                .await
                .context("write plaintext HTTP/2 request artifact")?,
        ),
        None => None,
    };

    // Spend circuit-breaker (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"):
    // a refused turn is answered on this stream, and nothing is sent upstream.
    if let Some(gate) = context.spend_gate.as_ref().filter(|_| inference_endpoint) {
        let model = mitm_request_model(&readable.bytes);
        if let Some(refusal) = crate::spend_gate::admit(gate, &model).await? {
            if let Some(tx) = context.event_tx.as_ref() {
                crate::spend_gate::send_signals(tx, &refusal.signals);
            }
            send_h2_spend_refusal(respond, &refusal).await?;
            return Ok(());
        }
    }

    // Request-side tool-result evidence must not depend on the lifetime of the
    // response stream. In particular, Codex legitimately resets completed SSE
    // streams while moving on to its next turn.
    let deferred_tool_results =
        context.event_tx.as_ref().filter(|_| inference_endpoint).map(|tx| {
            let tool_use_ids = emit_mitm_request_events_with_state(
                tx,
                &context.expected_tools,
                &context.completed_tools,
                &context.consumed_codex_collaboration_messages,
                target,
                &readable.bytes,
            );
            DeferredRequestToolResultsGuard::new(
                tx.clone(),
                context.expected_tools.clone(),
                context.completed_tools.clone(),
                tool_use_ids,
            )
        });

    // Session-Analytics M0 agent-wait-time capture (see the HTTP/1.1 path).
    let request_started_at_ns = now_unix_nanos();
    let request_started = std::time::Instant::now();
    // A streamed body's pump runs until the exchange ends (it is aborted
    // when `request_pump` drops), so the request and the answer flow at
    // once.
    let mut request_pump = None;
    let (sent, overload) = match streamed_body.take() {
        Some(body) => {
            let (sent, pump) = send_upstream_streaming(
                &context,
                &origin_host,
                &method,
                &upstream_url,
                body,
                first_headers,
                "forward upstream h2 streamed request",
            )
            .await?;
            request_pump = Some(pump);
            (sent, MitmOverloadOutcome::default())
        }
        None => {
            send_upstream_absorbing_overload(
                &context,
                &origin_host,
                &method,
                &upstream_url,
                &request_headers,
                &request_body,
                first_headers,
                "forward upstream h2 request",
                inference_endpoint && is_responses_inference_request(&method, target),
            )
            .await?
        }
    };
    if let Some(deferred_tool_results) = deferred_tool_results {
        deferred_tool_results.emit();
    }
    let (response, forwarded_headers, active_credential, detour) = match sent {
        UpstreamSend::Response {
            response,
            forwarded_headers,
            active_credential,
            detour,
        } => (response, forwarded_headers, active_credential, detour),
        UpstreamSend::Refused(refusal) => {
            refusal.send_h2(&mut respond)?;
            return Ok(());
        }
    };
    // A proxy-made answer is not an upstream response (RUM-AREQ2).
    let local_answer = is_local_answer(&response);
    let status = response.status();
    let headers = response.headers().clone();
    // Account Limits Dashboard AL2: the limit headers of every response,
    // successful or not, attributed to the credential this request carried.
    record_account_limit_headers(
        &context,
        inference_endpoint,
        status.as_u16(),
        active_credential.as_ref(),
        header_pairs(&headers),
    );
    let retry_after = retry_after_header(&headers);
    // SAC-AREQ8: see the HTTP/1.1 path. The held answer's head is sent once
    // its body is known, without content coding when it is edited.
    let flag_stage = context
        .agent_config_delivery
        .as_deref()
        .filter(|stage| stage.edits(&origin_host, &method, target));
    let mut plaintext_response_body = match &plaintext_exchange {
        Some(exchange) => Some(
            exchange
                .begin_response("HTTP/2", status, &headers)
                .await
                .context("write plaintext HTTP/2 response artifact")?,
        ),
        None => None,
    };
    traffic_response_head(&mut traffic, status, &headers);
    // SAC-M16 phase 2c: see the HTTP/1.1 path.
    let mut read_stream = read_injection_stream_for(read_plan, status, &headers);
    let (note_stage, question_stage) = if read_stream.is_some() {
        (None, None)
    } else {
        (
            note_stage_for(&context, note_wire, status, &headers),
            question_stage_for(question_plan, status, &headers),
        )
    };
    let StreamedResponse {
        body_bytes: response_body_bytes,
        summary: response_summary,
        first_usage_at_ns,
        cut,
    } = match flag_stage {
        Some(stage) => {
            send_h2_held_answer(
                &mut respond,
                status,
                &headers,
                response,
                plaintext_response_body.as_mut(),
                traffic.as_mut(),
                stage,
                &origin_host,
            )
            .await?
        }
        None => {
            let mut response_builder = http::Response::builder().status(status.as_u16());
            for (name, value) in &headers {
                if should_forward_response_header(name.as_str()) {
                    response_builder = response_builder.header(name.as_str(), value);
                }
            }
            if read_stream.is_some() {
                response_builder = response_builder.header(
                    ah_domain_types::monitor_bootstrap::SYNTHESIZED_RESPONSE_HEADER,
                    ah_domain_types::agent_config_delivery::SYNTHESIZED_READ_INJECTION,
                );
            }
            let response_head = response_builder.body(()).context("build h2 response head")?;
            let mut send_stream =
                respond.send_response(response_head, false).context("send h2 response head")?;
            send_h2_upstream_response_stream(
                &mut send_stream,
                response,
                plaintext_response_body.as_mut(),
                traffic.as_mut(),
                note_stage,
                question_stage,
                read_stream.as_mut(),
                inference_endpoint && response_is_event_stream(&headers),
                rehydrator_for(&context, inference_endpoint),
                context.allowlist.as_ref().filter(|_| inference_endpoint),
                &context,
                &origin_host,
                content_tap.as_mut(),
            )
            .await?
        }
    };
    let latency_ms = request_started.elapsed().as_millis() as u64;

    let capture = MitmCapture {
        origin_host,
        upstream_url: upstream_url.to_string(),
        method,
        path: target.to_string(),
        status: status.as_u16(),
        request_body_bytes: request_pump
            .as_ref()
            .map_or(request_body.len(), StreamedRequestBody::forwarded_bytes),
        response_body_bytes,
        timing: RequestTiming {
            request_started_at_ns,
            latency_ms,
            credential_wait_ms: 0,
            rate_limit_wait_ms: overload.waited.as_millis() as u64,
            first_usage_at_ns,
        },
        usage_headers: UsageHeaders::keep(&request_headers, &owned_header_pairs(&headers)),
        local_answer,
    };
    finish_mitm_llm_span(
        &context,
        otel_span,
        content_tap,
        MitmSpanExchange {
            capture: &capture,
            request_body: &readable.bytes,
            response_body: &response_summary,
            waits: &overload.waits,
            active_credential: active_credential.as_ref(),
        },
    );
    emit_overload_absorbed(&context, &capture, &overload);
    emit_overload_hold(&context, &capture, &overload);
    let login_rejected = emit_login_rejected(&context, &capture, &response_summary);
    // Account Limits Dashboard AL8: an agent's own usage call.
    record_account_usage_body(
        &context,
        active_credential.as_ref(),
        &capture,
        &headers,
        &response_summary,
    );
    publish_capture(&context, &capture, detour.as_deref(), login_rejected);
    publish_usage(
        &context,
        inference_endpoint,
        &capture,
        &readable.bytes,
        &response_summary,
        detour.as_deref(),
    );
    // Spend settlement (`specs/Spend-Circuit-Breakers.md` §"Boundary 1",
    // item 3): the completed turn's usage is recorded, and the signals it
    // raised go to the session's recorder.
    if let Some(gate) = context.spend_gate.as_ref().filter(|_| inference_endpoint) {
        let dialect = ah_llm_cost::UsageDialect::from_path(&capture.path);
        let model = mitm_request_model(&readable.bytes);
        let request_id = uuid::Uuid::now_v7().to_string();
        let turn = crate::spend_gate::WireTurn {
            request_id: &request_id,
            dialect,
            provider: dialect.provider().unwrap_or("unknown"),
            model: &model,
            credential_account: None,
            body: &response_summary,
        };
        let signals = crate::spend_gate::settle(gate, &turn, status.as_u16()).await;
        if let Some(tx) = context.event_tx.as_ref() {
            crate::spend_gate::send_signals(tx, &signals);
        }
    }
    if let Some(tx) = context.event_tx.as_ref().filter(|_| inference_endpoint) {
        emit_mitm_events_with_state(
            tx,
            &context.expected_tools,
            &context.completed_tools,
            &context.consumed_codex_collaboration_messages,
            &capture,
            &readable.bytes,
            &response_summary,
            read_stream
                .as_ref()
                .and_then(crate::read_injection::ReadInjectionStream::delivered_when_injected),
            Some(&context.cost_capture),
            traffic
                .as_ref()
                .and_then(crate::traffic_capture::ObservedExchange::captured_exchange_id),
        );
    }
    record_account_cache_exchange(
        &context,
        inference_endpoint,
        AccountCacheExchange {
            capture: &capture,
            active: active_credential.as_ref(),
            forwarded_headers: &forwarded_headers,
            request_body: &readable.bytes,
            response_body: &response_summary,
            retry_after: retry_after.as_deref(),
        },
    );

    // Tee the shielded request into the single consolidated RequestRecorder. This
    // handler runs in a per-stream task; the recorder's internal write-lock
    // serialises concurrent appends so records never interleave.
    tee_request_record(
        context.request_record_tee.as_ref(),
        inference_endpoint,
        &capture.origin_host,
        &readable.bytes,
        readable.undecoded_coding.as_deref(),
    );
    release_plaintext_exchange(&context, plaintext_exchange.as_ref()).await;
    // A cut stream was published above as the exchange it was; its traffic
    // capture is left to publish itself incomplete, and the error ends the
    // connection as it always did.
    if let Some(cut) = cut {
        return Err(cut);
    }
    if let Some(traffic) = traffic {
        traffic.complete();
    }

    Ok(())
}

/// Read an HTTP/2 request body whole, up to [`MAX_BODY_BYTES`].
async fn read_h2_request_body(body_stream: &mut h2::RecvStream) -> Result<Vec<u8>> {
    let mut request_body = Vec::new();
    while let Some(chunk) = body_stream.data().await {
        let chunk = chunk.context("read h2 request body")?;
        if request_body.len() + chunk.len() > MAX_BODY_BYTES {
            bail!("HTTP body exceeds {} bytes", MAX_BODY_BYTES);
        }
        request_body.extend_from_slice(&chunk);
        // h2 leaves flow control to the application: received DATA consumes
        // the stream and connection windows and WINDOW_UPDATEs go out only
        // for explicitly released capacity (RFC 9113 §6.9). Without this
        // release the peer stalls after the 64 KiB initial window, so any
        // request body larger than that hangs forever with both sides idle.
        body_stream
            .flow_control()
            .release_capacity(chunk.len())
            .context("release h2 flow-control window")?;
    }
    Ok(request_body)
}

/// Whether a request is a gRPC call: its `content-type` is
/// `application/grpc`, alone or with a `+<format>` suffix or parameters
/// (<https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md>,
/// "Content-Type"). gRPC-Web (`application/grpc-web…`) is another
/// protocol and is not one.
fn is_grpc_request(headers: &[(String, String)]) -> bool {
    header_value(headers, "content-type").is_some_and(|value| {
        let value = value.trim().to_ascii_lowercase();
        value
            .strip_prefix("application/grpc")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('+') || rest.starts_with(';'))
    })
}

/// DATA frames of a streamed request held between the agent and the
/// upstream request: a few, so the agent's flow-control window, released as
/// frames enter this queue, is what holds a fast sender back.
const STREAMED_REQUEST_QUEUE_FRAMES: usize = 4;

/// The pump of a request body streamed upstream as it arrives (RLP-AREQ9):
/// a task reading the agent's HTTP/2 request stream into the upstream
/// request's body. The pump is aborted when this is dropped, at the end of
/// the exchange.
struct StreamedRequestBody {
    pump: tokio::task::JoinHandle<()>,
    forwarded: Arc<std::sync::atomic::AtomicUsize>,
}

impl StreamedRequestBody {
    /// Start pumping `recv` into the returned upstream body. Each DATA frame
    /// is forwarded as it arrives, and its flow-control capacity released
    /// once it is queued for the upstream (RFC 9113 §6.9), so the agent can
    /// send the next one. The agent's end of stream ends the upstream body;
    /// its reset, or a failed read, fails the upstream body, which resets
    /// the upstream stream. The pump stops when the upstream request no
    /// longer reads the body (its stream ended or was reset). Request
    /// trailers, which gRPC clients do not send (a call's request ends with
    /// its last DATA frame), are not forwarded: the upstream body ends
    /// without them.
    fn start(mut recv: h2::RecvStream) -> (Self, reqwest::Body) {
        let (tx, mut rx) =
            tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(STREAMED_REQUEST_QUEUE_FRAMES);
        let forwarded = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = forwarded.clone();
        // Set when the agent's request stream ended and every frame was
        // queued. A pump aborted before (the exchange ended first) drops its
        // sender all the same; the upstream body then fails rather than
        // ending, so a cut request never reaches the upstream as a whole one.
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ended_by_agent = ended.clone();
        let pump = tokio::spawn(async move {
            loop {
                // `RecvStream::data` is cancel safe: a frame not taken stays
                // in the stream's buffer.
                let next = tokio::select! {
                    next = recv.data() => next,
                    () = tx.closed() => return,
                };
                match next {
                    Some(Ok(chunk)) => {
                        let len = chunk.len();
                        if tx.send(Ok(chunk)).await.is_err() {
                            return;
                        }
                        counted.fetch_add(len, std::sync::atomic::Ordering::SeqCst);
                        if let Err(error) = recv.flow_control().release_capacity(len) {
                            tracing::debug!(%error, "release a streamed h2 request's window");
                            let _ = tx.send(Err(std::io::Error::other(error))).await;
                            return;
                        }
                    }
                    Some(Err(error)) => {
                        let _ = tx.send(Err(std::io::Error::other(error))).await;
                        return;
                    }
                    None => break,
                }
            }
            match recv.trailers().await {
                Ok(None) => {}
                Ok(Some(trailers)) => tracing::debug!(
                    count = trailers.len(),
                    "a streamed h2 request's trailers are not forwarded"
                ),
                Err(error) => {
                    let _ = tx.send(Err(std::io::Error::other(error))).await;
                }
            }
            ended_by_agent.store(true, std::sync::atomic::Ordering::SeqCst);
            // `tx` drops here: the upstream body ends.
        });
        let mut failed = false;
        let body = reqwest::Body::wrap_stream(futures::stream::poll_fn(move |cx| {
            match rx.poll_recv(cx) {
                std::task::Poll::Ready(None)
                    if !failed && !ended.load(std::sync::atomic::Ordering::SeqCst) =>
                {
                    failed = true;
                    std::task::Poll::Ready(Some(Err(std::io::Error::other(
                        "the agent's request stream was cut before its end",
                    ))))
                }
                polled => polled,
            }
        }));
        (Self { pump, forwarded }, body)
    }

    /// The request body bytes forwarded so far.
    fn forwarded_bytes(&self) -> usize {
        self.forwarded.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for StreamedRequestBody {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

/// Send a request whose body is streamed from the agent's `body` as it
/// arrives (see [`StreamedRequestBody`]) upstream with the headers `first`
/// (already rewritten), once. The answer is returned when its head arrives,
/// while the body may still be streaming. It cannot be replayed (the body
/// is gone): its status is observed as final, as a WebSocket upgrade's is,
/// and it is passed on.
async fn send_upstream_streaming(
    context: &MitmProxyContext,
    origin_host: &str,
    method: &str,
    upstream_url: &reqwest::Url,
    body: h2::RecvStream,
    first: (RewrittenHeaders, Option<u64>),
    what: &'static str,
) -> Result<(UpstreamSend, StreamedRequestBody)> {
    let ((forwarded_headers, active_credential), credential_generation) = first;
    let builder = upstream_request_builder(
        &context.http_client,
        method,
        upstream_url.clone(),
        forwarded_headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
        context.credential_broker.as_ref(),
    )?;
    let (pump, upstream_body) = StreamedRequestBody::start(body);
    let started_at_ms = chrono::Utc::now().timestamp_millis();
    let started_at_instant = std::time::Instant::now();
    let response = builder.body(upstream_body).send().await.context(what)?;
    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    let observed_at_instant = std::time::Instant::now();
    let status = response.status().as_u16();
    observe_upstream_status(
        context,
        origin_host,
        status,
        UpstreamAttempt {
            credential_generation,
            detour: None,
            replayable: false,
        },
    )
    .await;
    if let Some(hooks) = &context.upstream_hooks {
        let answer_headers: Vec<(String, String)> = header_pairs(response.headers())
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        hooks.observe_upstream_response(
            UpstreamResponseContext {
                status,
                is_inference: is_known_llm_inference_endpoint(
                    origin_host,
                    method,
                    upstream_url.path(),
                ),
                started_at_ms,
                started_at_instant,
                observed_at_ms,
                observed_at_instant,
                detour: None,
            },
            &answer_headers,
        );
    }
    Ok((
        UpstreamSend::Response {
            response,
            forwarded_headers,
            active_credential,
            detour: None,
        },
        pump,
    ))
}

/// Tee one intercepted request body into the consolidated
/// [`RequestRecorder`](crate::request_recorder::RequestRecorder), so the
/// transparent MITM path refreshes the change-point `agent-requests/` corpus
/// through the SAME single mechanism the mock path uses.
///
/// Gated on `inference_endpoint` — mirroring the semantic-event path — so
/// non-LLM probe traffic is never recorded. The body is parsed once and its
/// declared tools extracted via the shared [`declared_tool_definitions`]
/// extractor (no new canonicalizer). `Chat` and `Cursor` are the only wires the
/// MITM carries; Cursor bodies are Connect/protobuf, so `from_slice` fails,
/// yielding empty tools and a `Null` body — which stays corpus-exempt purely AS
/// DATA (`first_tool_bearing_body` skips empty-tools records), with no special
/// case. The SHIELDED body is what we record (placeholders in place of secrets);
/// tool schemas themselves are not secrets.
///
/// `request_body` is the body decoded from its `Content-Encoding`
/// ([`readable_request_body`]). A body that could not be decoded is recorded
/// with a `null` body and its coding as `content_encoding`
/// (`undecoded_coding`), so the record says why it holds no body.
fn tee_request_record(
    tee: Option<&RequestRecordTee>,
    inference_endpoint: bool,
    origin_host: &str,
    request_body: &[u8],
    undecoded_coding: Option<&str>,
) {
    let Some(tee) = tee.filter(|_| inference_endpoint) else {
        return;
    };
    let wire = if normalize_host(origin_host).contains("cursor") {
        WireProtocol::Cursor
    } else {
        WireProtocol::Chat
    };
    // Bytes in a coding that did not decode are not the request, whatever
    // they parse as.
    let parsed = match undecoded_coding {
        Some(_) => None,
        None => serde_json::from_slice::<serde_json::Value>(request_body).ok(),
    };
    let (tools, full_body) = match parsed {
        Some(value) => {
            let tools =
                crate::scenario::declared_tool_definitions(&value).cloned().unwrap_or_default();
            (tools, value)
        }
        // Cursor protobuf (or any non-JSON body): record an empty, corpus-exempt
        // entry rather than a special case.
        None => (Vec::new(), serde_json::Value::Null),
    };
    let mut captured = CapturedRequest::new(
        tee.agent.clone(),
        tee.version.clone(),
        wire,
        tools,
        full_body,
        "",
    );
    if let Some(coding) = undecoded_coding {
        captured.extra.insert(
            "content_encoding".to_string(),
            serde_json::Value::String(coding.to_string()),
        );
    }
    if let Err(error) = tee.recorder.record(&captured) {
        tracing::warn!(error = %error, "failed to tee MITM request into RequestRecorder");
    }
}

/// One parsed HTTP/1.1 request (headers in arrival order, body de-chunked).
#[derive(Debug)]
pub(crate) struct RawHttpRequest {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) host: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

async fn proxy_http11_websocket<S>(
    stream: &mut S,
    request: RawHttpRequest,
    origin_host: String,
    upstream_url: reqwest::Url,
    inference_endpoint: bool,
    context: MitmProxyContext,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let path = request.target.clone();
    let ws_url = websocket_url_for_upstream(upstream_url.clone())?;
    // RAR1: the upgrade request carries the account identity for the whole
    // socket, so the rewrite applies here exactly as on the HTTP paths.
    let ((forwarded_headers, active_credential), credential_generation) =
        match forwarded_request_headers(&context, &origin_host, &request.headers).await {
            Ok(rewritten) => rewritten,
            Err(refusal) => {
                refusal.write_http11(stream).await?;
                return Ok(());
            }
        };
    let client_request = upstream_websocket_request(&ws_url, &forwarded_headers)?;
    ensure_rustls_crypto_provider();
    let connector = websocket_connector(context.upstream_ca_cert_path.as_deref())?;
    let (mut upstream_ws, upstream_response) =
        match connect_async_tls_with_config(client_request, None, false, connector).await {
            Ok(connected) => connected,
            Err(error) => {
                // A refused upgrade (for example a `401` for an expired access
                // token) is still an upstream answer to the injected credential.
                if let tokio_tungstenite::tungstenite::Error::Http(response) = &error {
                    observe_upstream_status(
                        &context,
                        &origin_host,
                        response.status().as_u16(),
                        UpstreamAttempt {
                            credential_generation,
                            detour: None,
                            replayable: false,
                        },
                    )
                    .await;
                }
                return Err(anyhow::Error::new(error).context("connect upstream websocket"));
            }
        };
    observe_upstream_status(
        &context,
        &origin_host,
        upstream_response.status().as_u16(),
        UpstreamAttempt {
            credential_generation,
            detour: None,
            replayable: false,
        },
    )
    .await;
    // LRC-AREQ1: what each turn's usage record reads from the headers: the
    // agent's role hints of the upgrade request, which hold for the socket.
    // None of the upgrade answer's: its request id would name every turn of
    // the socket alike (the hub drops a repeated request id as a duplicate),
    // so each turn is named by its own `response.completed` id
    // (`ah_llm_cost::live_usage::provider_request_id`); and its usage-window
    // headers (`x-codex-*`) are the windows as the socket opened, which a
    // later turn's record must not report as its own (Codex is sent fresh
    // ones as `codex.rate_limits` events, which this relay does not read).
    let ws_usage_headers = UsageHeaders::keep(&request.headers, &[]);
    // Account Limits Dashboard AL2: a provider that answers over a WebSocket
    // sends its limit headers once, on the upgrade response.
    record_account_limit_headers(
        &context,
        inference_endpoint,
        upstream_response.status().as_u16(),
        active_credential.as_ref(),
        header_pairs(upstream_response.headers()),
    );

    let mut response = create_response(&websocket_server_request(&request)?)
        .context("create websocket accept response")?;
    // The subprotocol the upstream selected is the client's answer too: a
    // client that offered subprotocols must find one of them in the 101, and
    // fails the handshake when none comes back (Amp's thread socket offers
    // `rivet, …`; RFC 6455 § 4.1 and § 11.3.4,
    // <https://www.rfc-editor.org/rfc/rfc6455#section-11.3.4>). `create_response`
    // builds the accept from the client's request alone, so it is copied over.
    copy_selected_websocket_subprotocol(
        &request.headers,
        upstream_response.headers(),
        &mut response,
    );
    write_http_response_head(stream, &response).await?;

    let plaintext_exchange = match &context.plaintext_recorder {
        Some(recorder) => Some(
            recorder
                .start(
                    "HTTP/1.1",
                    &request.method,
                    &request.target,
                    Some(&request.host),
                    request.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
                    &[],
                )
                .await
                .context("write plaintext WebSocket request artifact")?,
        ),
        None => None,
    };
    let mut plaintext_request_body = match &plaintext_exchange {
        Some(exchange) => Some(
            exchange
                .begin_request_body_append()
                .await
                .context("open plaintext WebSocket request body artifact")?,
        ),
        None => None,
    };
    let mut plaintext_response_body = match &plaintext_exchange {
        Some(exchange) => Some(
            exchange
                .begin_response(
                    "HTTP/1.1",
                    reqwest::StatusCode::SWITCHING_PROTOCOLS,
                    response.headers(),
                )
                .await
                .context("write plaintext WebSocket response artifact")?,
        ),
        None => None,
    };

    let mut downstream_ws = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
    let mut request_summary = Vec::new();
    let mut latest_request_payload = Vec::new();
    let mut response_summary = Vec::new();
    let mut request_body_bytes = 0_usize;
    let mut response_body_bytes = 0_usize;
    // Agent Notification Channel M5: the note of the response the last
    // `response.create` armed, if any (`WebSocketNoter`).
    let mut ws_note: Option<WebSocketNoter> = None;
    // Overload absorption state of the turn in flight (see the upstream arm).
    // The socket's agent names its version in the upgrade's `User-Agent`;
    // the hold's deadline follows the session's agent overload timing record
    // for a version the record measured, and the configured deadline
    // otherwise (`specs/Halt-Discovery.md` → "The deadline").
    let ws_overload_policy = context.overload_policy.for_agent(
        context.agent_overload_timing.as_deref(),
        request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
            .map(|(_, value)| value.as_str()),
    );
    let mut ws_hold_back = crate::overload::FrameHoldBack::idle(ws_overload_policy.hold_back_bytes);
    let mut ws_retry = crate::overload::OverloadRetry::new(ws_overload_policy);
    let mut ws_turn_create: Option<WsMessage> = None;
    // The overload whose `response.create` the proxy re-sent and whose answer
    // it is still waiting for: what Codex is handed if the agent deadline
    // comes first (see the upstream arm).
    let mut ws_resent_overload: Option<WsMessage> = None;
    let mut ws_absorbed: u32 = 0;
    let mut ws_waited = std::time::Duration::ZERO;
    // HD-AREQ5: the turn in flight, captured as one exchange (its
    // `response.create` and the server frames up to its terminal event).
    let mut ws_traffic: Option<crate::traffic_capture::ObservedExchange> = None;
    // OpenTelemetry: the `gen_ai.responses` span of the turn in flight,
    // started at its `response.create` and finished at its
    // `response.completed`.
    let mut ws_otel: Option<WsTurnSpan> = None;
    // LRC-AREQ1: when the turn in flight's `response.create` was relayed,
    // for its usage record's timing.
    let mut ws_turn_started_at_ns: u64 = 0;
    // RUM-AREQ2: the frames of the turn in flight, each as one SSE `data:`
    // event (the form the Responses stream has over HTTP), for the usage
    // record of a turn the socket ends on before its billed frame.
    let mut ws_turn_frames: Vec<u8> = Vec::new();
    // One turn of this socket as a `200` exchange, timed from its
    // `response.create` (`started_at_ns`; one the relay did not see is timed
    // as instantaneous, not from 1970) to now. A billed turn's usage arrives
    // whole in its last frame, so `usage_seen` dates the first usage now; a
    // cut turn saw none (0, as `ResponseSummary::first_usage_at_ns`).
    let turn_capture_of = |started_at_ns: u64,
                           request_body_bytes: usize,
                           response_body_bytes: usize,
                           waited: std::time::Duration,
                           usage_seen: bool| {
        let finished_at_ns = now_unix_nanos();
        let started_at_ns = if started_at_ns == 0 {
            finished_at_ns
        } else {
            started_at_ns
        };
        MitmCapture {
            origin_host: origin_host.clone(),
            upstream_url: ws_url.clone(),
            method: request.method.clone(),
            path: path.clone(),
            status: reqwest::StatusCode::OK.as_u16(),
            request_body_bytes,
            response_body_bytes,
            timing: RequestTiming {
                request_started_at_ns: started_at_ns,
                latency_ms: finished_at_ns.saturating_sub(started_at_ns) / 1_000_000,
                credential_wait_ms: 0,
                // The turn's overload absorption, as the HTTP paths report
                // theirs.
                rate_limit_wait_ms: waited.as_millis() as u64,
                first_usage_at_ns: if usage_seen { finished_at_ns } else { 0 },
            },
            usage_headers: ws_usage_headers.clone(),
            local_answer: false,
        }
    };

    'relay: loop {
        tokio::select! {
            downstream = downstream_ws.next() => {
                let message = match downstream {
                    Some(Ok(message)) => message,
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "downstream websocket read ended");
                        let _ = upstream_ws.close(None).await;
                        break;
                    }
                    None => {
                        let _ = upstream_ws.close(None).await;
                        break;
                    }
                };
                if let Err(error) =
                    write_websocket_plaintext_payload(&mut plaintext_request_body, &message).await
                {
                    // The relay ends on this error: the turn in flight still
                    // exports its span, unfinished.
                    if let Some(turn) = ws_otel.take() {
                        abandon_websocket_llm_span(&context, turn);
                    }
                    return Err(error.context("write plaintext WebSocket request frame"));
                }
                // Agent Notification Channel M5: fold delivered notes out of
                // (and carry a continued response's note into) the request,
                // and arm the note for its response.
                let message = if websocket_response_create(&message) {
                    let (message, armed) = apply_websocket_note_stage(&context, &path, message);
                    ws_note = armed.then(WebSocketNoter::default);
                    message
                } else {
                    message
                };
                // Spend circuit-breaker (`specs/Spend-Circuit-Breakers.md`
                // §"Boundary 1"): a turn the gate refuses is answered on this
                // socket and nothing is sent upstream. The refusal is a wrapped
                // `error` event with status 429, the form the Responses
                // WebSocket protocol uses for an HTTP error (see
                // `wrapped_websocket_error_event` in `main.rs`). The upgrade is
                // already accepted, so admission is per turn, not per upgrade.
                if let Some(gate) = context.spend_gate.as_ref().filter(|_| inference_endpoint) {
                    if websocket_response_create(&message) {
                        let model = mitm_request_model(&websocket_payload_bytes(&message));
                        if let Some(refusal) = crate::spend_gate::admit(gate, &model).await? {
                            if let Some(tx) = context.event_tx.as_ref() {
                                crate::spend_gate::send_signals(tx, &refusal.signals);
                            }
                            let error = refusal
                                .body
                                .get("error")
                                .cloned()
                                .unwrap_or_else(|| refusal.body.clone());
                            let event = serde_json::json!({
                                "type": "error",
                                "status": refusal.status,
                                "error": error,
                            });
                            if let Err(err) =
                                downstream_ws.send(WsMessage::Text(event.to_string())).await
                            {
                                tracing::debug!(error = %err, "downstream websocket write ended");
                                break 'relay;
                            }
                            continue 'relay;
                        }
                    }
                }
                track_websocket_payload(
                    &message,
                    &mut request_body_bytes,
                    &mut request_summary,
                );
                if websocket_response_create(&message) {
                    ws_turn_started_at_ns = now_unix_nanos();
                    ws_turn_frames.clear();
                    latest_request_payload = websocket_payload_bytes(&message);
                    // Each turn of a Responses WebSocket is an inference
                    // request, so it gets its line in the request log as an
                    // HTTP one does: the whole `response.create` when request
                    // fixtures are asked for, its metadata otherwise
                    // (`specs/LLM-Request-Capture.md` LRC-AREQ8). Codex's
                    // warm-up (`generate: false`) is no inference request.
                    if !websocket_create_is_warmup(&latest_request_payload) {
                        tee_request_record(
                            context.request_record_tee.as_ref(),
                            inference_endpoint,
                            &origin_host,
                            &latest_request_payload,
                            None,
                        );
                    }
                    // A turn the socket moved past without completing ends
                    // its span unfinished.
                    if let Some(turn) = ws_otel.take() {
                        abandon_websocket_llm_span(&context, turn);
                    }
                    ws_otel = start_websocket_llm_span(
                        &context,
                        inference_endpoint,
                        &request.headers,
                        &latest_request_payload,
                    );
                    // A turn that never reached its terminal event is published
                    // incomplete when the next one starts.
                    drop(ws_traffic.take());
                    ws_traffic = begin_traffic_exchange(
                        &context,
                        crate::traffic_capture::TrafficTransport::WebSocket,
                        &request.method,
                        &origin_host,
                        &path,
                        inference_endpoint,
                        &request.headers,
                        &latest_request_payload,
                    );
                    if let Some(traffic) = ws_traffic.as_mut() {
                        traffic.set_response_head(
                            reqwest::StatusCode::SWITCHING_PROTOCOLS.as_u16(),
                            std::iter::empty(),
                        );
                    }
                    if inference_endpoint {
                        ws_turn_create = Some(message.clone());
                        ws_hold_back.start_turn();
                        // Codex's stream-idle timer for this turn starts as
                        // it sends `response.create`, and nothing of the turn
                        // reaches it while the turn is held back, so the
                        // overload hold is bounded by the agent's deadline
                        // from now (`specs/Halt-Discovery.md` § "The proxy
                        // gives up before the agent does").
                        // A `response.create` re-sent after a hand-off
                        // belongs to the turn already held: the cap on the
                        // turn's total hold counts from its first overload
                        // (HD-AREQ7).
                        ws_retry = crate::overload::OverloadRetry::with_agent_timer(
                            ws_overload_policy,
                            std::time::Instant::now(),
                        )
                        .in_turn_held_since(context.overload_sequences.held_since(
                            context
                                .cost_capture
                                .attribution
                                .ah_session_id
                                .as_deref()
                                .unwrap_or_default(),
                            &request.headers,
                        ));
                        ws_resent_overload = None;
                        // A new turn: retries of an earlier turn that never
                        // completed (handed over, or abandoned) are not
                        // carried into this one's episode.
                        ws_absorbed = 0;
                        ws_waited = std::time::Duration::ZERO;
                    }
                }
                if inference_endpoint {
                    emit_websocket_tool_results(
                        context.event_tx.as_ref(),
                        &context.expected_tools,
                        &message,
                        &path,
                    );
                }
                let is_close = message.is_close();
                if let Err(err) = upstream_ws.send(message).await {
                    tracing::debug!(error = %err, "upstream websocket write ended");
                    break;
                }
                if is_close {
                    break;
                }
            }
            upstream = next_frame_before(
                &mut upstream_ws,
                // The agent deadline bounds a re-sent `response.create` still
                // awaiting the provider's answer, not only the backoff before
                // it: the hold ends by the deadline however slowly the
                // provider answers (`specs/Halt-Discovery.md` § "The proxy
                // gives up before the agent does").
                ws_resent_overload
                    .as_ref()
                    .filter(|_| ws_hold_back.is_holding())
                    .and_then(|_| ws_retry.agent_deadline_at()),
            ) => {
                let message = match upstream {
                    Ok(Some(Ok(message))) => Some(message),
                    Ok(Some(Err(err))) => {
                        tracing::debug!(error = %err, "upstream websocket read ended");
                        let _ = downstream_ws.close(None).await;
                        break;
                    }
                    Ok(None) => {
                        let _ = downstream_ws.close(None).await;
                        break;
                    }
                    Err(_deadline) => None,
                };
                // The agent deadline passed before the provider answered the
                // re-sent `response.create`: hand Codex the overload that
                // re-send answered, as the budget's hand-off does, and then
                // end the relay. The abandoned attempt's answer must not reach
                // Codex as part of a later turn, and Codex retires a socket on
                // a stream error anyway (`responses_websocket.rs` drops the
                // socket when the response stream fails), so closing the
                // upstream socket also stops the provider generating an
                // answer nobody reads.
                let deadline_handoff = message.is_none();
                // Overload absorption on the Responses-over-WebSocket
                // transport (`specs/Halt-Discovery.md` § "Provider overload
                // absorption"): hold the turn's frames until its first output,
                // re-send its `response.create` on an overload before that,
                // and give a later overload a retry delay.
                let mut ws_rewrites: u32 = 0;
                // What this batch delivers to the session's held overload
                // sequence (`crate::overload_sequence`), published once the
                // batch has reached Codex.
                let mut ws_delivered: Option<crate::overload_sequence::Delivered> = None;
                let frames: Vec<WsMessage> = match message {
                    // The deadline is armed only while a re-sent overload is
                    // held, so there is always one to hand over.
                    None => match ws_resent_overload.take() {
                        None => Vec::new(),
                        Some(overload) => {
                            tracing::warn!(
                                origin_host = %origin_host,
                                attempts = ws_retry.attempts(),
                                waited_ms = ws_retry.waited().as_millis(),
                                "Overload hold reached the agent's stream-idle deadline before the provider answered the re-sent response.create; handing the WebSocket overload to the agent with a retry delay"
                            );
                            // Nothing of the abandoned attempt goes to Codex.
                            ws_hold_back.discard();
                            ws_absorbed = 0;
                            ws_waited = std::time::Duration::ZERO;
                            ws_delivered = Some(websocket_handoff_delivered(&ws_retry));
                            websocket_overload_handoff(&mut ws_hold_back, overload, &ws_retry)
                        }
                    },
                    Some(message) if !inference_endpoint => vec![message],
                    Some(message) => {
                        let kind = websocket_payload_json(&message)
                            .as_ref()
                            .map(crate::overload::classify_responses_event_value)
                            .unwrap_or(crate::overload::ResponsesEventKind::Other);
                        let len = websocket_payload_bytes(&message).len();
                        match ws_hold_back.push(message, len, kind) {
                            crate::overload::FrameDecision::Hold => Vec::new(),
                            crate::overload::FrameDecision::Forward(frames) => frames
                                .into_iter()
                                .map(|frame| {
                                    match websocket_overload_with_retry_after(
                                        &frame,
                                        ws_retry.handoff_retry_after_secs(),
                                    ) {
                                        Some(rewritten) => {
                                            ws_rewrites += 1;
                                            rewritten
                                        }
                                        None => frame,
                                    }
                                })
                                .collect(),
                            crate::overload::FrameDecision::OverloadBeforeOutput(frame) => {
                                match (ws_turn_create.clone(), ws_retry.next_wait()) {
                                    (Some(create), Some(wait)) => {
                                        ws_hold_back.discard();
                                        tracing::warn!(
                                            origin_host = %origin_host,
                                            attempt = ws_retry.attempts(),
                                            wait_ms = wait.as_millis(),
                                            "Provider overloaded (server_is_overloaded) on the WebSocket; re-sending response.create"
                                        );
                                        if let Some(turn) = ws_otel.as_mut() {
                                            turn.waits.push(crate::metrics::WaitInterval::starting_now(
                                                crate::metrics::WaitPhase::RateLimit,
                                                wait,
                                            ));
                                        }
                                        tokio::time::sleep(wait).await;
                                        ws_absorbed += 1;
                                        ws_waited = ws_waited.saturating_add(wait);
                                        if let Err(err) = upstream_ws.send(create).await {
                                            tracing::debug!(error = %err, "upstream websocket write ended");
                                            break 'relay;
                                        }
                                        ws_resent_overload = Some(frame);
                                        Vec::new()
                                    }
                                    _ => {
                                        tracing::warn!(
                                            origin_host = %origin_host,
                                            attempts = ws_retry.attempts(),
                                            waited_ms = ws_retry.waited().as_millis(),
                                            "Overload hold ended (retry budget, attempt cap or the agent's stream-idle deadline); handing the WebSocket overload to the agent with a retry delay"
                                        );
                                        // The overload reaches the agent: this turn's
                                        // retries prevented no halt.
                                        ws_absorbed = 0;
                                        ws_waited = std::time::Duration::ZERO;
                                        ws_delivered = Some(websocket_handoff_delivered(&ws_retry));
                                        websocket_overload_handoff(&mut ws_hold_back, frame, &ws_retry)
                                    }
                                }
                            }
                        }
                    }
                };
                // An overload rewritten after output is its own episode: Codex
                // re-sends the request, possibly on a new socket.
                if ws_rewrites > 0 {
                    emit_overload_absorbed_event(
                        &context,
                        format!("{origin_host}{path}@{}", now_unix_nanos()),
                        ws_rewrites,
                        std::time::Duration::ZERO,
                    );
                }
                for message in frames {
                    if let Some(traffic) = ws_traffic.as_mut() {
                        traffic.push_response_frame(&websocket_payload_bytes(&message));
                    }
                    if let Err(error) =
                        write_websocket_plaintext_payload(&mut plaintext_response_body, &message)
                            .await
                    {
                        // The relay ends on this error: the turn in flight
                        // still exports its span, unfinished.
                        if let Some(turn) = ws_otel.take() {
                            abandon_websocket_llm_span(&context, turn);
                        }
                        return Err(error.context("write plaintext WebSocket response frame"));
                    }
                    // Agent Notification Channel M5: the note's own messages go
                    // before the event its boundary precedes.
                    if let (Some(noter), Some(injector), Ok(text)) =
                        (ws_note.as_mut(), context.notification_injector.as_ref(), message.to_text())
                    {
                        if let Some(boundary) = noter.observe(text) {
                            ws_note = None;
                            for event in injector.websocket_note_at(&boundary).await.unwrap_or_default() {
                                if let Err(err) = downstream_ws.send(WsMessage::Text(event)).await {
                                    tracing::debug!(error = %err, "downstream websocket write ended");
                                    break;
                                }
                            }
                        }
                    }
                    track_websocket_payload(
                        &message,
                        &mut response_body_bytes,
                        &mut response_summary,
                    );
                    if inference_endpoint && ws_turn_started_at_ns != 0 {
                        append_websocket_turn_frame(&mut ws_turn_frames, &message);
                    }
                    if inference_endpoint {
                        emit_websocket_response_events(
                            context.event_tx.as_ref(),
                            &context.expected_tools,
                            &message,
                            &origin_host,
                            &path,
                        );
                        let turn_request: &[u8] = if latest_request_payload.is_empty() {
                            &request_summary
                        } else {
                            &latest_request_payload
                        };
                        // One finished turn — completed, or cut short
                        // (`response.incomplete`) and still billed — is one 200
                        // exchange of this socket, timed from its
                        // `response.create`. Its usage arrives whole in this
                        // frame, so that is also when usage was first seen.
                        let turn_capture = websocket_response_billed(&message).then(|| {
                            turn_capture_of(
                                ws_turn_started_at_ns,
                                turn_request.len(),
                                websocket_payload_bytes(&message).len(),
                                ws_waited,
                                true,
                            )
                        });
                        if let Some(capture) = &turn_capture {
                            ws_turn_started_at_ns = 0;
                            ws_turn_frames.clear();
                            // LRC-AREQ1: the turn's usage record, as the HTTP
                            // paths publish theirs; none for Codex's connection
                            // warm-up, which is no inference request.
                            if !websocket_create_is_warmup(turn_request) {
                                publish_usage(
                                    &context,
                                    inference_endpoint,
                                    capture,
                                    turn_request,
                                    &websocket_payload_bytes(&message),
                                    None,
                                );
                            }
                        }
                        if websocket_response_completed(&message) {
                            if ws_absorbed > 0 {
                                emit_overload_absorbed_event(
                                    &context,
                                    format!("{origin_host}{path}@{}", now_unix_nanos()),
                                    ws_absorbed,
                                    ws_waited,
                                );
                                ws_absorbed = 0;
                                ws_waited = std::time::Duration::ZERO;
                            }
                            let completed_payload = websocket_payload_bytes(&message);
                            // Spend settlement (`specs/Spend-Circuit-Breakers.md`
                            // §"Boundary 1", item 3): one `response.completed` is
                            // one served turn, settled on its own usage.
                            if let Some(gate) = context.spend_gate.as_ref().filter(|_| inference_endpoint) {
                                let dialect = ah_llm_cost::UsageDialect::from_path(&path);
                                let model = mitm_request_model(turn_request);
                                let request_id = uuid::Uuid::now_v7().to_string();
                                let turn = crate::spend_gate::WireTurn {
                                    request_id: &request_id,
                                    dialect,
                                    provider: dialect.provider().unwrap_or("unknown"),
                                    model: &model,
                                    credential_account: None,
                                    body: &completed_payload,
                                };
                                let signals = crate::spend_gate::settle(gate, &turn, 200).await;
                                if let Some(tx) = context.event_tx.as_ref() {
                                    crate::spend_gate::send_signals(tx, &signals);
                                }
                            }
                            if let Some(turn) = ws_otel.take() {
                                finish_websocket_llm_span(
                                    &context,
                                    turn,
                                    WsTurnExchange {
                                        origin_host: &origin_host,
                                        request_payload: turn_request,
                                        completed_payload: &completed_payload,
                                        active_credential: active_credential.as_ref(),
                                    },
                                );
                            }
                            emit_websocket_llm_api_call(
                                context.event_tx.as_ref(),
                                &origin_host,
                                &ws_url,
                                &path,
                                request_body_bytes,
                                response_body_bytes,
                                turn_request,
                                &completed_payload,
                                Some(&context.cost_capture),
                                ws_traffic
                                    .as_ref()
                                    .and_then(crate::traffic_capture::ObservedExchange::captured_exchange_id),
                            );
                            // One `response.completed` is one served turn:
                            // ledger it as a 200 exchange of this socket.
                            if let Some(capture) = &turn_capture {
                                record_account_cache_exchange(
                                    &context,
                                    inference_endpoint,
                                    AccountCacheExchange {
                                        capture,
                                        active: active_credential.as_ref(),
                                        forwarded_headers: &forwarded_headers,
                                        request_body: turn_request,
                                        response_body: &completed_payload,
                                        retry_after: None,
                                    },
                                );
                            }
                        }
                    }
                    // The answer that ends a held sequence: a billed turn
                    // (not Codex's warm-up), or another turn-ending error. A
                    // hand-off, or an overload rewritten after output, is
                    // already this batch's delivery.
                    if inference_endpoint && ws_delivered.is_none() && ws_rewrites == 0 {
                        let turn_request: &[u8] = if latest_request_payload.is_empty() {
                            &request_summary
                        } else {
                            &latest_request_payload
                        };
                        if websocket_response_billed(&message) {
                            if !websocket_create_is_warmup(turn_request) {
                                ws_delivered = Some(crate::overload_sequence::Delivered::Answered);
                            }
                        } else if websocket_turn_ended(&message) {
                            ws_delivered = Some(crate::overload_sequence::Delivered::Failed);
                        }
                    }
                    let turn_ended = ws_traffic.is_some() && websocket_turn_ended(&message);
                    let is_close = message.is_close();
                    if let Err(err) = downstream_ws.send(message).await {
                        tracing::debug!(error = %err, "downstream websocket write ended");
                        break 'relay;
                    }
                    if turn_ended {
                        if let Some(traffic) = ws_traffic.take() {
                            traffic.complete();
                        }
                    }
                    if is_close {
                        break 'relay;
                    }
                }
                // Every frame of the batch reached Codex.
                if ws_rewrites > 0 {
                    ws_delivered = Some(crate::overload_sequence::Delivered::RewrittenAfterOutput);
                }
                if let Some(delivered) = ws_delivered {
                    if matches!(delivered, crate::overload_sequence::Delivered::HandOff(_)) {
                        if let Some(template) = mitm_probe_template(
                            &context,
                            &upstream_url,
                            &forwarded_headers,
                            &latest_request_payload,
                        ) {
                            context.overload_sequences.refresh_probe_template(
                                context
                                    .cost_capture
                                    .attribution
                                    .ah_session_id
                                    .as_deref()
                                    .unwrap_or_default(),
                                &ws_usage_headers.request,
                                template,
                            );
                        }
                    }
                    context.overload_sequences.publish(
                        context.event_tx.as_ref(),
                        context.cost_capture.attribution.ah_session_id.as_deref().unwrap_or_default(),
                        &ws_usage_headers.request,
                        crate::notification_socket::overload_hold_transports::MITM_WEBSOCKET,
                        delivered,
                    );
                }
                if deadline_handoff {
                    let _ = upstream_ws.close(None).await;
                    let _ = downstream_ws.close(None).await;
                    break 'relay;
                }
            }
        }
    }

    // RUM-AREQ2: a turn the socket ended on before its billed frame (the
    // agent closed it, or the provider did) still was an exchange: the
    // provider billed what it generated. Its usage record carries the frames
    // the turn had, so it reads as a cut stream; none for Codex's connection
    // warm-up, which is no inference request.
    if inference_endpoint
        && ws_turn_started_at_ns != 0
        && !websocket_create_is_warmup(&latest_request_payload)
    {
        let capture = turn_capture_of(
            ws_turn_started_at_ns,
            latest_request_payload.len(),
            ws_turn_frames.len(),
            ws_waited,
            false,
        );
        publish_usage(
            &context,
            inference_endpoint,
            &capture,
            &latest_request_payload,
            &ws_turn_frames,
            None,
        );
    }
    // A turn the socket closed on before it completed ends its span
    // unfinished.
    if let Some(turn) = ws_otel.take() {
        abandon_websocket_llm_span(&context, turn);
    }
    // Retries of a turn the socket closed on before it completed are not
    // published: the turn never succeeded, so no halt was prevented
    // (`specs/Prevented-Halts-Metric.md`, "retried transparently until
    // success").
    if ws_absorbed > 0 {
        tracing::debug!(
            absorbed = ws_absorbed,
            "WebSocket closed before the retried turn completed; no prevented halt recorded"
        );
    }

    let capture = MitmCapture {
        origin_host,
        upstream_url: ws_url,
        method: request.method,
        path,
        status: reqwest::StatusCode::SWITCHING_PROTOCOLS.as_u16(),
        request_body_bytes,
        response_body_bytes,
        // Long-lived WebSocket tunnel: no discrete request/response latency
        // window, so timing defaults to zero.
        timing: RequestTiming::default(),
        usage_headers: UsageHeaders::default(),
        local_answer: false,
    };
    publish_capture(&context, &capture, None, false);
    drop(plaintext_request_body);
    drop(plaintext_response_body);
    release_plaintext_exchange(&context, plaintext_exchange.as_ref()).await;
    Ok(())
}

/// The next frame of `upstream`, or `Err` once `deadline`, when given, passes
/// first. Cancel-safe, as `StreamExt::next` is, so it can be a `select!` arm.
async fn next_frame_before<S>(
    upstream: &mut S,
    deadline: Option<std::time::Instant>,
) -> std::result::Result<Option<S::Item>, tokio::time::error::Elapsed>
where
    S: futures::Stream + Unpin,
{
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline.into(), upstream.next()).await,
        None => Ok(upstream.next().await),
    }
}

/// The held-sequence delivery of a WebSocket turn's overload hand-off, with
/// the retry delay [`websocket_overload_handoff`] gives it.
fn websocket_handoff_delivered(
    retry: &crate::overload::OverloadRetry,
) -> crate::overload_sequence::Delivered {
    crate::overload_sequence::Delivered::HandOff(crate::overload_sequence::HandOff::of(
        retry,
        retry.handoff_retry_after_secs(),
    ))
}

/// Hand a WebSocket turn's overload to the agent once the proxy stops
/// absorbing it: the frames `hold_back` still holds, then `overload` with the
/// retry delay [`crate::overload::OverloadRetry::handoff_retry_after_secs`]
/// names (`specs/Halt-Discovery.md` § "Provider overload absorption").
fn websocket_overload_handoff(
    hold_back: &mut crate::overload::FrameHoldBack<WsMessage>,
    overload: WsMessage,
    retry: &crate::overload::OverloadRetry,
) -> Vec<WsMessage> {
    let handed = websocket_overload_with_retry_after(&overload, retry.handoff_retry_after_secs())
        .unwrap_or(overload);
    hold_back.release(handed)
}

async fn write_websocket_plaintext_payload(
    body: &mut Option<PlaintextBody>,
    message: &WsMessage,
) -> Result<()> {
    let Some(body) = body.as_mut() else {
        return Ok(());
    };
    match message {
        WsMessage::Text(text) => {
            body.write(text.as_bytes()).await?;
            body.write(b"\n").await?;
        }
        WsMessage::Binary(bytes) => {
            body.write(bytes).await?;
            body.write(b"\n").await?;
        }
        _ => {}
    }
    Ok(())
}

/// The TLS connector of an upstream WebSocket. Without a configured CA it is the
/// default (`None`). With one, it trusts the public roots, as reqwest's rustls
/// client does, plus every certificate of that file, the same trust
/// [`build_upstream_client`] gives the HTTP path.
fn websocket_connector(
    upstream_ca_cert_path: Option<&Path>,
) -> Result<Option<tokio_tungstenite::Connector>> {
    let Some(path) = upstream_ca_cert_path else {
        return Ok(None);
    };
    ensure_rustls_crypto_provider();
    let pem =
        std::fs::read(path).with_context(|| format!("read upstream CA cert {}", path.display()))?;
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut added = 0_usize;
    for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
        let cert = cert.with_context(|| format!("parse upstream CA cert {}", path.display()))?;
        roots
            .add(cert)
            .with_context(|| format!("add upstream CA cert {}", path.display()))?;
        added += 1;
    }
    if added == 0 {
        bail!("no certificate in upstream CA cert {}", path.display());
    }
    let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("upstream websocket TLS versions")?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Some(tokio_tungstenite::Connector::Rustls(Arc::new(config))))
}

fn ensure_rustls_crypto_provider() {
    // The MITM server side builds its rustls configuration with an explicit
    // provider, but tokio-tungstenite's rustls client path asks rustls for the
    // process default provider. Install the same aws-lc-rs provider here so
    // redirected `wss://` traffic does not panic when both rustls providers are
    // present in the unified workspace dependency graph.
    let _ = aws_lc_rs::default_provider().install_default();
}

fn is_websocket_upgrade(request: &RawHttpRequest) -> bool {
    request.method.eq_ignore_ascii_case("GET")
        && header_contains_token(&request.headers, "connection", "upgrade")
        && header_value(&request.headers, "upgrade")
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
}

fn websocket_url_for_upstream(mut upstream_url: reqwest::Url) -> Result<String> {
    let scheme = match upstream_url.scheme() {
        "http" => "ws",
        "https" => "wss",
        other => bail!("unsupported websocket upstream URL scheme {other}"),
    };
    upstream_url
        .set_scheme(scheme)
        .map_err(|_| anyhow!("failed to rewrite upstream URL scheme to websocket"))?;
    Ok(upstream_url.to_string())
}

fn websocket_server_request(request: &RawHttpRequest) -> Result<http::Request<()>> {
    let mut builder = http::Request::builder().method(request.method.as_str()).uri(&request.target);
    for (name, value) in &request.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .with_context(|| format!("invalid websocket request header name {name:?}"))?;
        let value = HeaderValue::from_str(value)
            .with_context(|| format!("invalid websocket request header value for {name}"))?;
        builder = builder.header(name, value);
    }
    builder.body(()).context("build websocket server request")
}

fn upstream_websocket_request(
    ws_url: &str,
    headers: &[(String, String)],
) -> Result<http::Request<()>> {
    let mut request = ws_url
        .into_client_request()
        .with_context(|| format!("build upstream websocket request for {ws_url}"))?;
    for (name, value) in headers {
        if !should_forward_websocket_request_header(name) {
            continue;
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .with_context(|| format!("invalid websocket upstream header name {name:?}"))?;
        let value = HeaderValue::from_str(value)
            .with_context(|| format!("invalid websocket upstream header value for {name}"))?;
        request.headers_mut().insert(name, value);
    }
    Ok(request)
}

/// Copy the `Sec-WebSocket-Protocol` the upstream selected in its 101 into the
/// 101 the relay answers its client with (see [`proxy_http11_websocket`]),
/// only when it is one of the subprotocols the client offered in
/// `client_headers` (RFC 6455 § 4.2.2: the server selects one of the
/// client's values, <https://www.rfc-editor.org/rfc/rfc6455#section-4.2.2>).
/// Anything else is left out, and a client that offered subprotocols then
/// fails the handshake rather than speak one it never asked for.
fn copy_selected_websocket_subprotocol(
    client_headers: &[(String, String)],
    upstream: &http::HeaderMap,
    response: &mut http::Response<()>,
) {
    let Some(selected) = upstream.get(http::header::SEC_WEBSOCKET_PROTOCOL) else {
        return;
    };
    let Ok(selected_text) = selected.to_str() else {
        return;
    };
    let selected_text = selected_text.trim();
    let offered = client_headers
        .iter()
        .filter(|(name, _)| {
            name.eq_ignore_ascii_case(http::header::SEC_WEBSOCKET_PROTOCOL.as_str())
        })
        .flat_map(|(_, value)| value.split(','))
        .any(|protocol| protocol.trim() == selected_text);
    if offered {
        response
            .headers_mut()
            .insert(http::header::SEC_WEBSOCKET_PROTOCOL, selected.clone());
    }
}

fn should_forward_websocket_request_header(name: &str) -> bool {
    if ah_otel::trace_context::is_trace_context_header(name) {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "host"
            | "upgrade"
            | "sec-websocket-accept"
            | "sec-websocket-extensions"
            | "sec-websocket-key"
            | "sec-websocket-version"
    )
}

async fn write_http_response_head<W>(writer: &mut W, response: &http::Response<()>) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let reason = response.status().canonical_reason().unwrap_or("");
    writer
        .write_all(format!("HTTP/1.1 {} {reason}\r\n", response.status().as_u16()).as_bytes())
        .await?;
    for (name, value) in response.headers() {
        writer.write_all(name.as_str().as_bytes()).await?;
        writer.write_all(b": ").await?;
        writer.write_all(value.as_bytes()).await?;
        writer.write_all(b"\r\n").await?;
    }
    writer.write_all(b"\r\n").await?;
    writer.flush().await?;
    Ok(())
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn header_contains_token(headers: &[(String, String)], name: &str, token: &str) -> bool {
    header_value(headers, name).is_some_and(|value| {
        value.split(',').any(|candidate| candidate.trim().eq_ignore_ascii_case(token))
    })
}

fn track_websocket_payload(message: &WsMessage, total_bytes: &mut usize, summary: &mut Vec<u8>) {
    match message {
        WsMessage::Text(text) => {
            *total_bytes += text.len();
            append_response_summary(summary, text.as_bytes());
        }
        WsMessage::Binary(bytes) => {
            *total_bytes += bytes.len();
            append_response_summary(summary, bytes);
        }
        _ => {}
    }
}

/// Append a server frame of a Responses WebSocket turn to `frames` as one
/// SSE event (`data: <frame>` and a blank line,
/// <https://html.spec.whatwg.org/multipage/server-sent-events.html#parsing-an-event-stream>),
/// the form the same events have on the HTTP transport, which the usage
/// readers parse. A non-data frame (ping, close) adds nothing.
fn append_websocket_turn_frame(frames: &mut Vec<u8>, message: &WsMessage) {
    let payload: &[u8] = match message {
        WsMessage::Text(text) => text.as_bytes(),
        WsMessage::Binary(bytes) => bytes,
        _ => return,
    };
    frames.extend_from_slice(b"data: ");
    frames.extend_from_slice(payload);
    frames.extend_from_slice(b"\n\n");
}

fn websocket_payload_json(message: &WsMessage) -> Option<serde_json::Value> {
    match message {
        WsMessage::Text(text) => serde_json::from_str(text).ok(),
        WsMessage::Binary(bytes) => serde_json::from_slice(bytes).ok(),
        _ => None,
    }
}

fn websocket_payload_bytes(message: &WsMessage) -> Vec<u8> {
    match message {
        WsMessage::Text(text) => text.as_bytes().to_vec(),
        WsMessage::Binary(bytes) => bytes.to_vec(),
        _ => Vec::new(),
    }
}

fn websocket_response_create(message: &WsMessage) -> bool {
    websocket_payload_json(message)
        .as_ref()
        .and_then(|payload| payload.get("type"))
        .and_then(|value| value.as_str())
        .is_some_and(|event_type| event_type == "response.create")
}

fn emit_websocket_tool_results(
    tx: Option<&broadcast::Sender<ExpectedEventRequest>>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    message: &WsMessage,
    path: &str,
) {
    let Some(tx) = tx else {
        return;
    };
    let Some(payload) = websocket_payload_json(message) else {
        return;
    };
    let request = payload.get("response").unwrap_or(&payload);
    for tool_use_id in tool_result_ids_from_request(request, path) {
        let event = expected_tools.lock().ok().and_then(|tools| tools.get(&tool_use_id).cloned());
        if let Some(event) = event {
            let _ = tx.send(ExpectedEventRequest::ToolResult(event));
        }
    }
}

fn emit_websocket_response_events(
    tx: Option<&broadcast::Sender<ExpectedEventRequest>>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    message: &WsMessage,
    session_id: &str,
    path: &str,
) {
    let Some(tx) = tx else {
        return;
    };
    let Some(payload) = websocket_payload_json(message) else {
        return;
    };
    for event in expected_events_from_json(&payload, session_id, path, 0) {
        if let Ok(tool_use_id) = event.tool_use_id_str() {
            if let Ok(mut tools) = expected_tools.lock() {
                tools.insert(tool_use_id.to_string(), event.clone());
            }
        }
        let _ = tx.send(ExpectedEventRequest::Event(event));
    }
}

/// Whether `message` is the event a Responses WebSocket turn ends on: the
/// turn's response completed, failed or was cut short, or the server sent an
/// error. The traffic capture closes the turn's exchange on it.
fn websocket_turn_ended(message: &WsMessage) -> bool {
    websocket_payload_json(message)
        .as_ref()
        .and_then(|payload| payload.get("type"))
        .and_then(|value| value.as_str())
        .is_some_and(|event_type| {
            matches!(
                event_type,
                "response.completed"
                    | "response.done"
                    | "response.failed"
                    | "response.incomplete"
                    | "error"
            )
        })
}

/// Whether `message` ends a turn the provider billed: a completed one, or one
/// cut short by a limit (`response.incomplete`, whose `response.usage` is
/// still charged; <https://platform.openai.com/docs/api-reference/responses-streaming/response/incomplete>).
/// A failed turn (`response.failed`, `error`) is not.
fn websocket_response_billed(message: &WsMessage) -> bool {
    websocket_response_completed(message)
        || websocket_payload_json(message)
            .as_ref()
            .and_then(|payload| payload.get("type"))
            .and_then(|value| value.as_str())
            == Some("response.incomplete")
}

/// Whether a `response.create` is Codex's connection warm-up: `generate`
/// false asks the provider to set the socket up without generating, and
/// Codex calls it "connection setup, not an inference request"
/// (`codex-rs/core/src/client.rs`, `ResponseCreateWsRequest::generate`).
fn websocket_create_is_warmup(create: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(create).is_ok_and(|create| {
        create.get("generate").or_else(|| create.pointer("/response/generate"))
            == Some(&serde_json::Value::Bool(false))
    })
}

fn websocket_response_completed(message: &WsMessage) -> bool {
    websocket_payload_json(message)
        .as_ref()
        .and_then(|payload| payload.get("type"))
        .and_then(|value| value.as_str())
        .is_some_and(|event_type| matches!(event_type, "response.completed" | "response.done"))
}

#[allow(clippy::too_many_arguments)]
fn emit_websocket_llm_api_call(
    tx: Option<&broadcast::Sender<ExpectedEventRequest>>,
    origin_host: &str,
    upstream_url: &str,
    path: &str,
    request_body_bytes: usize,
    response_body_bytes: usize,
    request_summary: &[u8],
    response_summary: &[u8],
    cost_capture: Option<&CostCapture>,
    exchange_id: Option<&str>,
) {
    let Some(tx) = tx else {
        return;
    };
    let capture = MitmCapture {
        origin_host: origin_host.to_string(),
        upstream_url: upstream_url.to_string(),
        method: "GET".to_string(),
        path: path.to_string(),
        status: reqwest::StatusCode::SWITCHING_PROTOCOLS.as_u16(),
        request_body_bytes,
        response_body_bytes,
        // WebSocket summary emit: no discrete live-forward timing window here
        // (the exchange is a long-lived stream), so timing defaults to zero.
        timing: RequestTiming::default(),
        usage_headers: UsageHeaders::default(),
        local_answer: false,
    };
    let mut call =
        llm_api_call_data_with(&capture, request_summary, response_summary, cost_capture);
    // HD-AREQ5: link the AHR `LlmRequest` to the captured turn.
    call.exchange_id = exchange_id.map(|id| id.as_bytes().to_vec()).unwrap_or_default();
    let _ = tx.send(ExpectedEventRequest::LlmApiCall(call));
}

pub(crate) async fn read_http11_request<R>(reader: &mut R) -> Result<RawHttpRequest>
where
    R: AsyncRead + Unpin,
{
    let head = read_http11_head(reader).await?;
    read_http11_body(reader, head).await
}

/// The head of an HTTP/1.1 request, read by [`read_http11_head`] before its
/// body. A listener that must refuse a request early (the remote proxy, which
/// authenticates on the headers) decides on this, so it never buffers the
/// body of a request it is going to refuse.
#[derive(Debug)]
pub(crate) struct Http11RequestHead {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) headers: Vec<(String, String)>,
    host: Option<String>,
    content_length: usize,
    is_chunked: bool,
    /// Bytes read past the end of the head (the start of the body).
    body_prefix: Vec<u8>,
}

/// Read an HTTP/1.1 request line and headers, leaving the body unread.
pub(crate) async fn read_http11_head<R>(reader: &mut R) -> Result<Http11RequestHead>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if buffer.len() > MAX_HEADER_BYTES {
            bail!("HTTP headers exceed {} bytes", MAX_HEADER_BYTES);
        }
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            bail!("connection closed before HTTP request headers");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = find_header_end(&buffer) {
            break pos;
        }
    };

    let header_bytes = &buffer[..header_end];
    let header_text = std::str::from_utf8(header_bytes).context("HTTP headers are not UTF-8")?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or_else(|| anyhow!("missing request line"))?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts
        .next()
        .ok_or_else(|| anyhow!("missing request method"))?
        .to_string();
    let target = request_parts
        .next()
        .ok_or_else(|| anyhow!("missing request target"))?
        .to_string();
    let version = request_parts.next().ok_or_else(|| anyhow!("missing request version"))?;
    if version != "HTTP/1.1" {
        bail!("raw TLS MITM supports HTTP/1.1 only, got {}", version);
    }

    let mut headers = Vec::new();
    let mut host = None;
    let mut content_length = 0_usize;
    let mut transfer_encoding = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) =
            line.split_once(':').ok_or_else(|| anyhow!("malformed HTTP header line"))?;
        let name = name.trim().to_string();
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("host") {
            host = Some(value.clone());
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value
                .parse::<usize>()
                .with_context(|| format!("invalid content-length {}", value))?;
            if content_length > MAX_BODY_BYTES {
                bail!("HTTP body exceeds {} bytes", MAX_BODY_BYTES);
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            transfer_encoding = Some(value.clone());
        }
        headers.push((name, value));
    }
    let is_chunked = transfer_encoding
        .as_deref()
        .map(|encoding| encoding.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    Ok(Http11RequestHead {
        method,
        target,
        headers,
        host,
        content_length,
        is_chunked,
        body_prefix: buffer[header_end + 4..].to_vec(),
    })
}

/// Read the body that follows `head` and complete the request.
pub(crate) async fn read_http11_body<R>(
    reader: &mut R,
    head: Http11RequestHead,
) -> Result<RawHttpRequest>
where
    R: AsyncRead + Unpin,
{
    let Http11RequestHead {
        method,
        target,
        headers,
        host,
        content_length,
        is_chunked,
        body_prefix,
    } = head;
    let body = if is_chunked {
        read_chunked_http11_body(reader, body_prefix).await?
    } else {
        let mut body = body_prefix;
        let already_read = body.len();
        if already_read < content_length {
            body.resize(content_length, 0);
            reader
                .read_exact(&mut body[already_read..])
                .await
                .context("read HTTP request body")?;
        } else {
            body.truncate(content_length);
        }
        body
    };

    let host = host
        .or_else(|| host_from_absolute_target(&target))
        .ok_or_else(|| anyhow!("HTTP/1.1 request is missing Host header"))?;

    Ok(RawHttpRequest {
        method,
        target,
        host,
        headers,
        body,
    })
}

async fn read_chunked_http11_body<R>(reader: &mut R, mut buffer: Vec<u8>) -> Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    let mut body = Vec::new();
    loop {
        let line_end = read_until_crlf(reader, &mut buffer).await?;
        let line = buffer[..line_end].to_vec();
        buffer.drain(..line_end + 2);
        let line = std::str::from_utf8(&line).context("chunk size line is not UTF-8")?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .with_context(|| format!("invalid chunk size {size_text:?}"))?;

        if size == 0 {
            loop {
                let trailer_end = read_until_crlf(reader, &mut buffer).await?;
                buffer.drain(..trailer_end + 2);
                if trailer_end == 0 {
                    return Ok(body);
                }
            }
        }

        if body.len().saturating_add(size) > MAX_BODY_BYTES {
            bail!("HTTP body exceeds {} bytes", MAX_BODY_BYTES);
        }
        ensure_buffered(reader, &mut buffer, size + 2).await?;
        if &buffer[size..size + 2] != b"\r\n" {
            bail!("chunk data is not followed by CRLF");
        }
        body.extend_from_slice(&buffer[..size]);
        buffer.drain(..size + 2);
    }
}

async fn read_until_crlf<R>(reader: &mut R, buffer: &mut Vec<u8>) -> Result<usize>
where
    R: AsyncRead + Unpin,
{
    loop {
        if let Some(pos) = buffer.windows(2).position(|window| window == b"\r\n") {
            return Ok(pos);
        }
        if buffer.len() > MAX_BODY_BYTES {
            bail!(
                "chunked HTTP request metadata exceeds {} bytes",
                MAX_BODY_BYTES
            );
        }
        let mut chunk = [0_u8; 4096];
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            bail!("connection closed while reading chunked HTTP request body");
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

async fn ensure_buffered<R>(reader: &mut R, buffer: &mut Vec<u8>, needed: usize) -> Result<()>
where
    R: AsyncRead + Unpin,
{
    while buffer.len() < needed {
        let mut chunk = [0_u8; 4096];
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            bail!("connection closed while reading chunked HTTP request body");
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Ok(())
}

fn upstream_url(base_url: &str, target: &str) -> Result<reqwest::Url> {
    if target.starts_with("http://") || target.starts_with("https://") {
        if let Ok(url) = reqwest::Url::parse(target) {
            return Ok(url);
        }
    }

    let base = reqwest::Url::parse(base_url)
        .with_context(|| format!("invalid upstream base URL {}", base_url))?;
    base.join(target)
        .with_context(|| format!("join upstream base {} and target {}", base_url, target))
}

fn upstream_url_for_request(
    route: &MitmRoute,
    origin_host: &str,
    method: &str,
    target: &str,
) -> Result<(reqwest::Url, bool)> {
    let inference_endpoint = is_known_llm_inference_endpoint(origin_host, method, target);
    let backend_endpoint =
        inference_endpoint || is_known_llm_backend_support_endpoint(origin_host, method, target);
    let custom_backend_selected = backend_endpoint && route.custom_backend_base_url.is_some();
    let base_url = if backend_endpoint {
        route.custom_backend_base_url.as_deref().unwrap_or(&route.upstream_base_url)
    } else {
        &route.upstream_base_url
    };
    let target = if custom_backend_selected {
        origin_form_target(target)
    } else {
        target.to_string()
    };
    Ok((upstream_url(base_url, &target)?, inference_endpoint))
}

/// Fail unless `upstream_url` is on the origin (scheme, host, port) of
/// `route`'s upstream or custom backend.
///
/// [`upstream_url`] honours an absolute-form request target and resolves a
/// scheme-relative one (`//host/path`) against the route, so either can name
/// a host outside the route table. A proxy that injects credentials must not
/// forward those (WHATWG URL origin: <https://url.spec.whatwg.org/#origin>).
pub(crate) fn ensure_route_origin(route: &MitmRoute, upstream_url: &reqwest::Url) -> Result<()> {
    let allowed = std::iter::once(route.upstream_base_url.as_str())
        .chain(route.custom_backend_base_url.as_deref())
        .filter_map(|base| reqwest::Url::parse(base).ok())
        .any(|base| base.origin() == upstream_url.origin());
    if !allowed {
        bail!("request target leaves its route's origin; refusing to forward it");
    }
    Ok(())
}

fn request_path(target: &str) -> String {
    reqwest::Url::parse(target)
        .ok()
        .map(|url| url.path().to_string())
        .unwrap_or_else(|| target.split('?').next().unwrap_or(target).to_string())
}

/// Provider control-plane calls that a deterministic backend must answer before
/// the client can issue an inference request. These are routed to the custom
/// backend but deliberately are not recorded as inference calls.
fn is_known_llm_backend_support_endpoint(origin_host: &str, method: &str, target: &str) -> bool {
    let host = normalize_host(origin_host);
    let path = request_path(target);

    if method.eq_ignore_ascii_case("POST")
        && matches!(
            host.as_str(),
            "cloudcode-pa.googleapis.com"
                | "daily-cloudcode-pa.googleapis.com"
                | "businessaicode.googleapis.com"
        )
    {
        return matches!(
            path.as_str(),
            "/v1internal:loadCodeAssist"
                | "/v1internal:retrieveUserQuotaSummary"
                | "/v1internal:fetchAvailableModels"
                | "/v1internal:fetchUserInfo"
                | "/v1internal:fetchAdminControls"
                | "/v1internal:setUserSettings"
                | "/v1internal:listExperiments"
                | "/v1internal:writeTrajectoryAcls"
                | "/v1internal:recordCodeAssistMetrics"
        );
    }

    // These endpoints remain upstream-only unless the selected MITM route has
    // an explicit custom backend. Hermetic tests attach one so synthetic OAuth
    // material and feature-catalog requests never leave the machine.
    let is_get = method.eq_ignore_ascii_case("GET");
    let is_post = method.eq_ignore_ascii_case("POST");
    match host.as_str() {
        "oauth2.googleapis.com" => is_post && path == "/token",
        "www.googleapis.com" => is_get && path == "/oauth2/v2/userinfo",
        "antigravity-unleash.goog" => {
            is_get && path == "/api/client/features"
                || is_post
                    && matches!(
                        path.as_str(),
                        "/api/client/register" | "/api/client/metrics"
                    )
        }
        _ => false,
    }
}

fn is_known_llm_inference_endpoint(origin_host: &str, method: &str, target: &str) -> bool {
    let path = request_path(target);
    let host = normalize_host(origin_host);
    let grok_inference_host = matches!(host.as_str(), "cli-chat-proxy.grok.com" | "api.x.ai");

    if method.eq_ignore_ascii_case("GET") {
        return matches!(path.as_str(), "/v1/responses")
            || path.starts_with("/v1/responses/") && path.ends_with("/events")
            || host == "chatgpt.com" && path.contains("/backend-api/codex/responses")
            || grok_inference_host && grok_responses_event_path(&path);
    }

    if !method.eq_ignore_ascii_case("POST") {
        return false;
    }

    if path == "/v1/messages" {
        return true;
    }
    if matches!(
        path.as_str(),
        "/v1/responses" | "/v1/chat/completions" | "/v1/completions" | "/chat/completions"
    ) {
        return true;
    }
    // EP16: Codex's remote compaction endpoint (v1) is inference too — the
    // provider summarises the conversation — and must reach the scripted
    // backend and the capture like any turn.
    if path == crate::compaction::RESPONSES_COMPACT_PATH {
        return true;
    }
    // OpenAI-compatible providers that mount the standard routes under a vendor
    // prefix. qwen-code's default provider is Alibaba DashScope, whose
    // OpenAI-compatible endpoint is `/compatible-mode/v1/chat/completions` (host
    // `dashscope.aliyuncs.com` / `coding[-intl].dashscope.aliyuncs.com`). Match the
    // OpenAI-compatible suffix so the MITM treats it as an inference endpoint
    // (routes to the scripted backend AND runs the tool_use allowlist populator);
    // otherwise qwen-native's declared shell command is never inserted into the
    // per-command allowlist and its self-exec'd marker runs local instead of
    // routing to the remote command-exec service.
    // @spec specs/Proxy-Driven-Command-Routing.md
    if path.ends_with("/compatible-mode/v1/chat/completions")
        || path.ends_with("/compatible-mode/v1/completions")
        || path.ends_with("/compatible-mode/v1/responses")
    {
        return true;
    }
    if grok_inference_host && grok_openai_compatible_inference_path(&path) {
        return true;
    }
    // MiniMax's Anthropic-compatible API mounts the Messages route under
    // `/anthropic` (base URL `https://api.minimax.io/anthropic`, China
    // `https://api.minimaxi.com/anthropic`), so MiniMax Code's Token Plan turns
    // POST `/anthropic/v1/messages`; its OpenAI-compatible `/v1` routes already
    // match above. specs/3rd-Party-Agents/MiniMax-Code.md § Credential
    // switching; https://platform.minimax.io/docs/token-plan/claude-code
    if minimax_api_host(&host) && path == "/anthropic/v1/messages" {
        return true;
    }
    if host == "chatgpt.com" && path.contains("/backend-api/codex/responses") {
        return true;
    }
    if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
        return true;
    }
    if host.contains("cursor") {
        // The inference/tool wire: StreamChat / RunSSE (agent turns) and
        // BidiAppend (tool results). These MUST reach the scripted cursor_proto
        // backend so the mock can serve the agent turn + tool frames.
        if path.contains("StreamChat") || path.contains("BidiAppend") || path.contains("RunSSE") {
            return true;
        }
        // ACP-mode bootstrap: `cursor-agent acp`'s `session/new` eagerly runs
        // `initSharedServices()`, which calls the Dashboard/ServerConfig/AiService/
        // Analytics Connect-RPC services (GetMe, GetUserPrivacyMode,
        // GetServerConfig, GetUsableModels, GetDefaultModelForCli,
        // BootstrapStatsig, TrackEvents, …). Routed to the REAL api2.cursor.sh
        // upstream these 401 under a mock auth token, so `session/new` fails with
        // "Failed to initialize session services" and no permission surface is
        // ever reached (verified first-hand). The mock's `add_cursor_routes`
        // serves faithful 200 protobuf for these, so route every cursor
        // `aiserver.v1.*` / `agent.v1.*` Connect-RPC POST to the backend. This is
        // additive for the native `--print` path (its GetMe/models calls now hit
        // the mock too, which already answers them) and never touches non-cursor
        // hosts.
        return path.starts_with("/aiserver.v1.") || path.starts_with("/agent.v1.");
    }
    false
}

/// MiniMax's model API hosts (global and China), the hosts MiniMax Code's
/// provider table routes (`ah_domain_types` `AgentSoftware::provider_model`).
fn minimax_api_host(host: &str) -> bool {
    matches!(host, "api.minimax.io" | "api.minimaxi.com")
}

fn grok_openai_compatible_inference_path(path: &str) -> bool {
    matches!(
        path,
        "/responses"
            | "/chat/completions"
            | "/completions"
            | "/api/responses"
            | "/api/chat/completions"
            | "/api/v1/responses"
            | "/api/v1/chat/completions"
            | "/rpc/responses"
            | "/rpc/chat/completions"
            | "/v1/cli-chat-proxy/responses"
            | "/v1/cli-chat-proxy/chat/completions"
    )
}

fn grok_responses_event_path(path: &str) -> bool {
    path.starts_with("/responses/") && path.ends_with("/events")
        || path.starts_with("/api/v1/responses/") && path.ends_with("/events")
        || path.starts_with("/rpc/responses/") && path.ends_with("/events")
}

pub(crate) fn origin_form_target(target: &str) -> String {
    let Ok(url) = reqwest::Url::parse(target) else {
        return target.to_string();
    };
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    path
}

/// Build the upstream request — **the TPWI M20 credential-custody seam**.
///
/// With `broker` as `None` this is what it always was: the provider's own URL and
/// the agent's forwarded headers. With a broker it is addressed to the broker's
/// loopback port instead, carrying the provider in a relay header, and the
/// **provider credential is injected by the broker at its own uid** rather than by
/// `request_shield::RequestShielder` inside the agent's.
///
/// That is the whole of the relocation the ledger asks for, and it is deliberately
/// one function: the two callers below both go through here, so there is no second
/// path that builds an upstream request, and the census row that deletes the broker
/// arm has exactly one site to delete.
fn upstream_request_builder<'a>(
    http_client: &reqwest::Client,
    method: &str,
    upstream_url: reqwest::Url,
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    broker: Option<&CredentialBrokerRelay>,
) -> Result<reqwest::RequestBuilder> {
    let (target_url, relay_headers) = match broker {
        None => (upstream_url, Vec::new()),
        Some(relay) => relay.rewrite(&upstream_url)?,
    };
    let mut builder = http_client.request(
        reqwest::Method::from_bytes(method.as_bytes())
            .with_context(|| format!("unsupported method {}", method))?,
        target_url,
    );
    for (name, value) in headers {
        if should_forward_request_header(name) || is_te_trailers(name, value) {
            builder = builder.header(name, value);
        }
    }
    // The relay headers are added LAST, after the agent's own. A header the agent
    // supplied under one of these names would otherwise win, and that is the shape
    // that lets a caller name one host for the broker's allowlist decision and
    // another for the dial — which the broker also refuses
    // (`RelayRefusal::ReservedRelayHeader`), so this is defence in depth over a
    // refusal rather than the only control.
    for (name, value) in relay_headers {
        builder = builder.header(name, value);
    }
    Ok(builder)
}

fn host_from_absolute_target(target: &str) -> Option<String> {
    reqwest::Url::parse(target)
        .ok()
        .and_then(|url| url.host_str().map(ToOwned::to_owned))
}

pub(crate) fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_end_matches('.')
        .split(':')
        .next()
        .unwrap_or(host)
        .to_ascii_lowercase()
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

/// `TE: trailers`, the one `TE` value HTTP/2 allows (RFC 9113 §8.2.2,
/// <https://www.rfc-editor.org/rfc/rfc9113#section-8.2.2>). A gRPC client
/// sends it to say it accepts trailers, and gRPC servers may refuse a call
/// without it (<https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md>),
/// so it is forwarded although `TE` is otherwise hop-by-hop
/// ([`should_forward_request_header`]).
pub(crate) fn is_te_trailers(name: &str, value: &str) -> bool {
    name.eq_ignore_ascii_case("te") && value.trim().eq_ignore_ascii_case("trailers")
}

pub(crate) fn should_forward_request_header(name: &str) -> bool {
    if name.starts_with(':') {
        return false;
    }
    // Trace context is internal: `ah-traceparent` parents the MITM's LLM span
    // and no W3C trace id may reach the provider
    // (`specs/OpenTelemetry-Observability-Export.md` § "Trace Context
    // Isolation from Upstream LLM Providers").
    if ah_otel::trace_context::is_trace_context_header(name) {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "host"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

pub(crate) fn should_forward_response_header(name: &str) -> bool {
    if name.starts_with(':') {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "content-length"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// `Retry-After` of an upstream response, for the account cache ledger.
fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

fn response_is_event_stream(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"))
}

/// What a relayed response stream delivered, and why it stopped early if it
/// did.
///
/// A stream the agent cancelled, or one the provider broke off, still was an
/// exchange: the provider billed what it generated. Its caller publishes it
/// as one, with the partial body (whose usage then reads `estimated`,
/// RUM-AREQ2 of `specs/Remote-LLM-Proxy-Usage-Metrics.md`), and only then
/// returns [`Self::cut`] to end the connection as before.
struct StreamedResponse {
    body_bytes: usize,
    /// The response summary of what the provider sent (`ResponseSummary`).
    summary: Vec<u8>,
    first_usage_at_ns: u64,
    /// Why the stream ended before its end: the agent went away (a failed
    /// write or a reset) or the provider's stream failed (a failed read).
    /// Nothing more is read from the provider then, so it stops generating.
    cut: Option<anyhow::Error>,
}

#[allow(clippy::too_many_arguments)]
async fn write_http11_upstream_response_stream<W>(
    writer: &mut W,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    response: reqwest::Response,
    mut plaintext_body: Option<&mut PlaintextBody>,
    mut traffic: Option<&mut crate::traffic_capture::ObservedExchange>,
    note_stage: Option<ResponseNoteStage>,
    mut question_stage: Option<QuestionRewriteStream>,
    mut read_stage: Option<&mut crate::read_injection::ReadInjectionStream>,
    terminate_on_sse_terminal: bool,
    rehydrator: Option<&ResponseRehydrator>,
    allowlist: Option<&ah_command_trace_server::SharedAllowlist>,
    context: &MitmProxyContext,
    session_id: &str,
    content_tap: Option<&mut crate::secret_shielding::ResponseContentTap>,
) -> Result<StreamedResponse>
where
    W: AsyncWrite + Unpin,
{
    let reason = status.canonical_reason().unwrap_or("");
    writer
        .write_all(format!("HTTP/1.1 {} {}\r\n", status.as_u16(), reason).as_bytes())
        .await?;
    writer.write_all(b"transfer-encoding: chunked\r\n").await?;
    writer.write_all(b"connection: close\r\n").await?;
    for (name, value) in headers {
        if should_forward_response_header(name.as_str()) {
            writer.write_all(name.as_str().as_bytes()).await?;
            writer.write_all(b": ").await?;
            writer.write_all(value.as_bytes()).await?;
            writer.write_all(b"\r\n").await?;
        }
    }
    writer.write_all(b"\r\n").await?;

    // Secret shielding (M2): rehydrate placeholders the provider echoes back to
    // their real values before the bytes reach the agent, streaming across SSE
    // chunk boundaries via a tail buffer. The plaintext artifact + response
    // summary (capture/AHR) keep the SHIELDED form; only the agent-facing bytes
    // are rehydrated, so the real value is never persisted to a record.
    let mut response_body_bytes = 0_usize;
    let mut response_summary = ResponseSummary::default();
    let mut upstream_stream = response.bytes_stream();
    let mut transform =
        AgentFacingTransform::new(note_stage, rehydrator).with_content_tap(content_tap);
    let mut terminal_detector = terminate_on_sse_terminal.then(SseTerminalDetector::default);
    let mut allowlist_scan = allowlist.map(|list| AllowlistPopulator::new(list.clone()));
    let mut saw_sse_terminal = false;
    let mut cut = None;
    // The upstream read failed (not the agent's side): the read injection's
    // held events are then relayed as the provider sent them.
    let mut upstream_failed = false;
    while let Some(chunk) = upstream_stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                cut = Some(anyhow::Error::new(error).context("read upstream response chunk"));
                upstream_failed = true;
                break;
            }
        };
        response_body_bytes += chunk.len();
        response_summary.append(&chunk);
        // SAC-M16 phase 2c: the read injection edits the provider's bytes
        // first (`crate::read_injection`); the stages below see what the
        // agent is to get.
        let edited = read_injection_push(&mut read_stage, &chunk);
        // Happens-before handshake: before releasing this chunk to the agent,
        // register any COMPLETE tool_use command it completes into the allowlist
        // and await the (in-process) ack, so the agent's shim finds the entry the
        // instant it execs the tool command. @spec
        // specs/Proxy-Driven-Command-Routing.md
        // The asynchronous question rewrite (AP-AREQ1) runs first, so the
        // allowlist is populated from the delivered (rewritten) command.
        let delivered = deliver_question_stage(&mut question_stage, &mut allowlist_scan, &edited);
        if let Some(body) = plaintext_body.as_deref_mut() {
            body.write(&chunk).await?;
        }
        if let Some(traffic) = traffic.as_deref_mut() {
            traffic.push_response_bytes(&chunk);
        }
        let outbound = transform.push(&delivered).await;
        let chunk_has_sse_terminal =
            terminal_detector.as_mut().is_some_and(|detector| detector.observe(&chunk));
        if !outbound.is_empty() {
            if let Err(error) = write_http11_chunk(writer, &outbound).await {
                // The agent may close as soon as it has read the terminal
                // event, before this chunk's flush returns (see below).
                // Before it, the agent cancelled the stream.
                if !chunk_has_sse_terminal {
                    cut = Some(error);
                    break;
                }
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "the agent closed its HTTP/1.1 connection with the SSE terminal event"
                );
            }
        }
        if chunk_has_sse_terminal {
            saw_sse_terminal = true;
            break;
        }
    }
    // SAC-M16 phase 2c: a provider stream that failed before its end is
    // relayed as it is: what the read injection held goes to the agent as
    // the provider sent it, and nothing is injected. Best effort: the
    // exchange is cut either way.
    if upstream_failed {
        let held = read_injection_abandon(&mut read_stage);
        if !held.is_empty() {
            let outbound = transform.push(&held).await;
            if !outbound.is_empty() {
                let _ = write_http11_chunk(writer, &outbound).await;
            }
        }
    }
    // A cut stream ends here: the agent is gone, or it must see its stream
    // end without the chunked terminator, which would tell it the body was
    // whole.
    if cut.is_none() {
        // Once the SSE terminal event has reached the agent, the response is
        // complete from its side: Codex `exec` closes the connection as soon
        // as it has read `response.completed` and exits, so the held tail,
        // the chunked terminator and the shutdown below may find the
        // connection gone. That is no failure of the exchange (the HTTP/2
        // path, `send_h2_upstream_response_stream`, tolerates the same
        // reset). Before the terminal event, the agent cancelled.
        let mut agent_closed = |error: anyhow::Error, step: &str| {
            if saw_sse_terminal {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    step,
                    "the agent closed its HTTP/1.1 connection after the SSE terminal event"
                );
            } else {
                if cut.is_none() {
                    cut = Some(error);
                }
            }
        };
        let read_tail = read_injection_finish(&mut read_stage);
        let read_tail =
            deliver_question_stage(&mut question_stage, &mut allowlist_scan, &read_tail)
                .into_owned();
        let question_tail = finish_question_stage(question_stage.take(), &mut allowlist_scan);
        let mut tail = transform.push(&read_tail).await;
        tail.extend(transform.push(&question_tail).await);
        let (transform_tail, outcome) = transform.finish().await;
        tail.extend(transform_tail);
        if !tail.is_empty() {
            if let Err(error) = write_http11_chunk(writer, &tail).await {
                agent_closed(error, "held response tail");
            }
        }
        if let Some(outcome) = outcome {
            emit_rehydration_events(context, session_id, &outcome);
        }
        let terminator = async {
            writer.write_all(b"0\r\n\r\n").await?;
            writer.shutdown().await
        };
        if let Err(error) = terminator.await {
            agent_closed(error.into(), "chunked terminator");
        }
    }
    let first_usage_at_ns = response_summary.first_usage_at_ns();
    Ok(StreamedResponse {
        body_bytes: response_body_bytes,
        summary: response_summary.finish(),
        first_usage_at_ns,
        cut,
    })
}

/// The upstream body of an answer a stage decides from as a whole (the
/// agent-config flag edit, [`crate::agent_config_delivery`]), read before the
/// agent gets a byte of it.
struct HeldAnswer {
    /// What was read, as the upstream sent it.
    body: Vec<u8>,
    /// The rest of a body longer than [`MAX_BODY_BYTES`], not read yet: such
    /// an answer is relayed unchanged.
    rest: Option<std::pin::Pin<Box<dyn futures::Stream<Item = reqwest::Result<Bytes>> + Send>>>,
    /// The upstream read failed after `body`.
    cut: Option<anyhow::Error>,
}

impl HeldAnswer {
    /// Read `response`'s body, up to [`MAX_BODY_BYTES`].
    async fn read(response: reqwest::Response) -> Self {
        let mut stream: std::pin::Pin<
            Box<dyn futures::Stream<Item = reqwest::Result<Bytes>> + Send>,
        > = Box::pin(response.bytes_stream());
        let mut body = Vec::new();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(chunk) => {
                    body.extend_from_slice(&chunk);
                    if body.len() > MAX_BODY_BYTES {
                        return Self {
                            body,
                            rest: Some(stream),
                            cut: None,
                        };
                    }
                }
                Err(error) => {
                    return Self {
                        body,
                        rest: None,
                        cut: Some(
                            anyhow::Error::new(error).context("read upstream response chunk"),
                        ),
                    };
                }
            }
        }
        Self {
            body,
            rest: None,
            cut: None,
        }
    }

    /// The body the agent is sent in place of the upstream's, as `stage`
    /// decides it for `host`'s answer (`status`, `headers`): only an answer
    /// read whole is ever edited.
    fn decide(
        &self,
        stage: &crate::agent_config_delivery::AgentConfigDelivery,
        host: &str,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) -> Option<Vec<u8>> {
        if self.rest.is_some() {
            stage.relay_unread_answer(
                host,
                &format!("the answer is larger than {MAX_BODY_BYTES} bytes"),
            );
            return None;
        }
        if self.cut.is_some() {
            stage.relay_unread_answer(host, "the answer was cut before its end");
            return None;
        }
        let content_encoding = headers
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok());
        stage.relay_answer(host, status.as_u16(), content_encoding, &self.body)
    }

    /// The response headers the agent gets: the upstream's forwarded ones,
    /// and for an edited body none of its content coding or length, which
    /// the caller states for the edited body.
    fn forwarded_headers(
        headers: &reqwest::header::HeaderMap,
        edited: bool,
    ) -> impl Iterator<Item = (&reqwest::header::HeaderName, &reqwest::header::HeaderValue)> {
        headers.iter().filter(move |(name, _)| {
            should_forward_response_header(name.as_str())
                && !(edited && *name == reqwest::header::CONTENT_ENCODING)
        })
    }
}

/// Relay an answer `stage` holds to an HTTP/1.1 agent
/// ([`HeldAnswer`]): its edited body with its length recomputed and no
/// content coding, or the upstream's body unchanged and chunked, as the
/// streaming path frames it. The plaintext artifact, the traffic capture and
/// the summary keep the upstream's bytes.
#[allow(clippy::too_many_arguments)]
async fn write_http11_held_answer<W>(
    writer: &mut W,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    response: reqwest::Response,
    mut plaintext_body: Option<&mut PlaintextBody>,
    mut traffic: Option<&mut crate::traffic_capture::ObservedExchange>,
    stage: &crate::agent_config_delivery::AgentConfigDelivery,
    host: &str,
) -> Result<StreamedResponse>
where
    W: AsyncWrite + Unpin,
{
    let mut held = HeldAnswer::read(response).await;
    let edited = held.decide(stage, host, status, headers);
    let mut body_bytes = held.body.len();
    let mut summary = ResponseSummary::default();
    summary.append(&held.body);
    if let Some(body) = plaintext_body.as_deref_mut() {
        body.write(&held.body).await?;
    }
    if let Some(traffic) = traffic.as_deref_mut() {
        traffic.push_response_bytes(&held.body);
    }
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )
    .into_bytes();
    match &edited {
        Some(edited) => {
            head.extend_from_slice(format!("content-length: {}\r\n", edited.len()).as_bytes())
        }
        None => head.extend_from_slice(b"transfer-encoding: chunked\r\n"),
    }
    head.extend_from_slice(b"connection: close\r\n");
    for (name, value) in HeldAnswer::forwarded_headers(headers, edited.is_some()) {
        head.extend_from_slice(name.as_str().as_bytes());
        head.extend_from_slice(b": ");
        head.extend_from_slice(value.as_bytes());
        head.extend_from_slice(b"\r\n");
    }
    head.extend_from_slice(b"\r\n");
    // A cut upstream read is relayed as it is: what was read, and no
    // terminator, which would tell the agent the body was whole.
    let mut cut = held.cut.take();
    let written = async {
        writer.write_all(&head).await?;
        match &edited {
            Some(edited) => {
                writer.write_all(edited).await?;
                writer.flush().await?;
                writer.shutdown().await?;
            }
            None if !held.body.is_empty() => write_http11_chunk(writer, &held.body).await?,
            None => {}
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(error) = written {
        cut.get_or_insert(error);
    }
    if edited.is_none() && cut.is_none() {
        if let Some(mut rest) = held.rest.take() {
            while let Some(chunk) = rest.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        cut =
                            Some(anyhow::Error::new(error).context("read upstream response chunk"));
                        break;
                    }
                };
                body_bytes += chunk.len();
                summary.append(&chunk);
                if let Some(body) = plaintext_body.as_deref_mut() {
                    body.write(&chunk).await?;
                }
                if let Some(traffic) = traffic.as_deref_mut() {
                    traffic.push_response_bytes(&chunk);
                }
                if let Err(error) = write_http11_chunk(writer, &chunk).await {
                    cut = Some(error);
                    break;
                }
            }
        }
        if cut.is_none() {
            let terminator = async {
                writer.write_all(b"0\r\n\r\n").await?;
                writer.shutdown().await
            };
            if let Err(error) = terminator.await {
                cut = Some(error.into());
            }
        }
    }
    let first_usage_at_ns = summary.first_usage_at_ns();
    Ok(StreamedResponse {
        body_bytes,
        summary: summary.finish(),
        first_usage_at_ns,
        cut,
    })
}

/// Relay an answer `stage` holds to an HTTP/2 agent: see
/// [`write_http11_held_answer`]. The head is sent once the body is known.
#[allow(clippy::too_many_arguments)]
async fn send_h2_held_answer(
    respond: &mut h2::server::SendResponse<Bytes>,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    response: reqwest::Response,
    mut plaintext_body: Option<&mut PlaintextBody>,
    mut traffic: Option<&mut crate::traffic_capture::ObservedExchange>,
    stage: &crate::agent_config_delivery::AgentConfigDelivery,
    host: &str,
) -> Result<StreamedResponse> {
    let mut held = HeldAnswer::read(response).await;
    let edited = held.decide(stage, host, status, headers);
    let mut body_bytes = held.body.len();
    let mut summary = ResponseSummary::default();
    summary.append(&held.body);
    if let Some(body) = plaintext_body.as_deref_mut() {
        body.write(&held.body).await?;
    }
    if let Some(traffic) = traffic.as_deref_mut() {
        traffic.push_response_bytes(&held.body);
    }
    let mut response_builder = http::Response::builder().status(status.as_u16());
    for (name, value) in HeldAnswer::forwarded_headers(headers, edited.is_some()) {
        response_builder = response_builder.header(name.as_str(), value);
    }
    if let Some(edited) = &edited {
        response_builder = response_builder.header(http::header::CONTENT_LENGTH, edited.len());
    }
    let response_head = response_builder.body(()).context("build h2 response head")?;
    let mut send_stream =
        respond.send_response(response_head, false).context("send h2 response head")?;
    // A cut upstream read is relayed as it is: what was read, and no end of
    // stream, which would tell the agent the body was whole.
    let mut cut = held.cut.take();
    if let Some(edited) = edited {
        if let Err(error) = send_h2_data(&mut send_stream, Bytes::from(edited), true).await {
            cut.get_or_insert(error);
        }
    } else {
        if !held.body.is_empty() {
            let body = Bytes::from(std::mem::take(&mut held.body));
            if let Err(error) = send_h2_data(&mut send_stream, body, false).await {
                cut.get_or_insert(error);
            }
        }
        if let Some(mut rest) = held.rest.take().filter(|_| cut.is_none()) {
            while let Some(chunk) = rest.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        cut =
                            Some(anyhow::Error::new(error).context("read upstream response chunk"));
                        break;
                    }
                };
                body_bytes += chunk.len();
                summary.append(&chunk);
                if let Some(body) = plaintext_body.as_deref_mut() {
                    body.write(&chunk).await?;
                }
                if let Some(traffic) = traffic.as_deref_mut() {
                    traffic.push_response_bytes(&chunk);
                }
                if let Err(error) = send_h2_data(&mut send_stream, chunk, false).await {
                    cut = Some(error);
                    break;
                }
            }
        }
        if cut.is_none() {
            if let Err(error) = send_h2_data(&mut send_stream, Bytes::new(), true).await {
                cut = Some(error);
            }
        }
    }
    let first_usage_at_ns = summary.first_usage_at_ns();
    Ok(StreamedResponse {
        body_bytes,
        summary: summary.finish(),
        first_usage_at_ns,
        cut,
    })
}

/// Write `data` to an HTTP/1.1 agent as one chunk of a chunked body, flushed.
async fn write_http11_chunk<W>(writer: &mut W, data: &[u8]) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    writer.write_all(format!("{:x}\r\n", data.len()).as_bytes()).await?;
    writer.write_all(data).await?;
    writer.write_all(b"\r\n").await?;
    writer.flush().await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn send_h2_upstream_response_stream(
    send_stream: &mut h2::SendStream<Bytes>,
    response: reqwest::Response,
    mut plaintext_body: Option<&mut PlaintextBody>,
    mut traffic: Option<&mut crate::traffic_capture::ObservedExchange>,
    note_stage: Option<ResponseNoteStage>,
    mut question_stage: Option<QuestionRewriteStream>,
    mut read_stage: Option<&mut crate::read_injection::ReadInjectionStream>,
    terminate_on_sse_terminal: bool,
    rehydrator: Option<&ResponseRehydrator>,
    allowlist: Option<&ah_command_trace_server::SharedAllowlist>,
    context: &MitmProxyContext,
    session_id: &str,
    content_tap: Option<&mut crate::secret_shielding::ResponseContentTap>,
) -> Result<StreamedResponse> {
    let mut response_body_bytes = 0_usize;
    let mut response_summary = ResponseSummary::default();
    // Frames, not `bytes_stream()`: that drops the body's trailers, and a
    // gRPC response carries its status (`grpc-status`, `grpc-message`) in
    // them (RLP-AREQ9; <https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md>).
    let mut upstream_stream = upstream_body_frames(response);
    let mut upstream_trailers: Option<http::HeaderMap> = None;
    let mut transform =
        AgentFacingTransform::new(note_stage, rehydrator).with_content_tap(content_tap);
    let mut terminal_detector = terminate_on_sse_terminal.then(SseTerminalDetector::default);
    let mut allowlist_scan = allowlist.map(|list| AllowlistPopulator::new(list.clone()));
    let mut saw_sse_terminal = false;
    let mut saw_complete_responses_tool_call = false;
    let mut saw_responses_tool_call_identity = false;
    let mut cut = None;
    // See the HTTP/1.1 path.
    let mut upstream_failed = false;
    while let Some(chunk_result) = upstream_stream.next().await {
        let chunk = match chunk_result {
            Ok(UpstreamFrame::Data(chunk)) => chunk,
            Ok(UpstreamFrame::Trailers(trailers)) => {
                upstream_trailers = Some(trailers);
                continue;
            }
            Err(error) if saw_complete_responses_tool_call => {
                tracing::debug!(
                    %error,
                    "upstream HTTP/2 SSE ended after a complete Responses tool call"
                );
                break;
            }
            Err(error) => {
                cut = Some(anyhow::Error::new(error).context("read upstream response chunk"));
                upstream_failed = true;
                break;
            }
        };
        response_body_bytes += chunk.len();
        response_summary.append(&chunk);
        saw_complete_responses_tool_call = terminate_on_sse_terminal
            && std::str::from_utf8(response_summary.head())
                .ok()
                .is_some_and(sse_text_has_complete_responses_tool_call);
        // A steered client resets the stream after `output_item.added` but
        // before the argument trailers. The announced (name, call_id) is
        // still expected-event evidence, so track it for the same tolerance.
        saw_responses_tool_call_identity = terminate_on_sse_terminal
            && std::str::from_utf8(response_summary.head())
                .ok()
                .is_some_and(sse_text_has_responses_tool_call_identity);
        // SAC-M16 phase 2c: the read injection first (see the HTTP/1.1 path).
        let edited = read_injection_push(&mut read_stage, &chunk);
        // Happens-before handshake: register any complete tool_use command before
        // releasing this chunk to the agent (see the HTTP/1.1 path).
        // The asynchronous question rewrite (AP-AREQ1) runs first, so the
        // allowlist is populated from the delivered (rewritten) command.
        let delivered = deliver_question_stage(&mut question_stage, &mut allowlist_scan, &edited);
        if let Some(body) = plaintext_body.as_deref_mut() {
            body.write(&chunk).await?;
        }
        if let Some(traffic) = traffic.as_deref_mut() {
            traffic.push_response_bytes(&chunk);
        }
        let outbound = transform.push(&delivered).await;
        let chunk_has_sse_terminal =
            terminal_detector.as_mut().is_some_and(|detector| detector.observe(&chunk));
        if !outbound.is_empty() {
            if let Err(error) = send_h2_data(send_stream, Bytes::from(outbound), false).await {
                if !chunk_has_sse_terminal
                    && !saw_complete_responses_tool_call
                    && !saw_responses_tool_call_identity
                {
                    // The agent cancelled the stream.
                    cut = Some(error);
                    break;
                }
                // Codex treats the Responses API's `[DONE]` marker as the
                // authoritative end of an SSE turn and may reset the HTTP/2
                // stream immediately after consuming it. A steered turn may
                // reset even earlier, right after `output_item.added`. The
                // retained tool-call evidence is still valid capture
                // evidence, so let the caller emit its expected/tool-result
                // events instead of discarding them because the redundant
                // downstream END_STREAM raced with that reset.
                tracing::debug!(
                    %error,
                    "downstream reset HTTP/2 stream after Responses tool-call evidence"
                );
                break;
            }
        }
        if chunk_has_sse_terminal {
            saw_sse_terminal = true;
            break;
        }
    }
    // Codex may dispatch a Responses tool as soon as its streamed argument
    // deltas form valid JSON, without waiting for the redundant
    // arguments.done/response.completed/[DONE] trailers. A steered turn may
    // reset even before the deltas, leaving only the announced (name,
    // call_id). Retaining this evidence lets the MITM emit the expected
    // event and correlate the later ToolResult even when the downstream
    // stream reset wins that race.
    let has_terminal_capture_evidence =
        saw_sse_terminal || saw_complete_responses_tool_call || saw_responses_tool_call_identity;
    // SAC-M16 phase 2c: see the HTTP/1.1 path.
    if upstream_failed {
        let held = read_injection_abandon(&mut read_stage);
        if !held.is_empty() {
            let outbound = transform.push(&held).await;
            if !outbound.is_empty() {
                let _ = send_h2_data(send_stream, Bytes::from(outbound), false).await;
            }
        }
    }
    // A cut stream ends here: the agent is gone, or it must see its stream
    // reset rather than ended, which would tell it the body was whole.
    if cut.is_none() {
        let mut agent_reset = |error: anyhow::Error, message: &str| {
            if has_terminal_capture_evidence {
                tracing::debug!(error = %format!("{error:#}"), "{message}");
            } else {
                if cut.is_none() {
                    cut = Some(error);
                }
            }
        };
        let read_tail = read_injection_finish(&mut read_stage);
        let read_tail =
            deliver_question_stage(&mut question_stage, &mut allowlist_scan, &read_tail)
                .into_owned();
        let question_tail = finish_question_stage(question_stage.take(), &mut allowlist_scan);
        let mut tail = transform.push(&read_tail).await;
        tail.extend(transform.push(&question_tail).await);
        let (transform_tail, outcome) = transform.finish().await;
        tail.extend(transform_tail);
        if !tail.is_empty() {
            if let Err(error) = send_h2_data(send_stream, Bytes::from(tail), false).await {
                agent_reset(
                    error,
                    "downstream reset HTTP/2 stream while flushing the held response tail",
                );
            }
        }
        if let Some(outcome) = outcome {
            emit_rehydration_events(context, session_id, &outcome);
        }
        // The upstream's trailers end the stream when it sent any (a gRPC
        // response's status); otherwise an empty DATA frame does.
        let trailers = upstream_trailers.map(forwarded_response_trailers).filter(|t| !t.is_empty());
        let ended = match trailers {
            Some(trailers) => {
                send_stream.send_trailers(trailers).context("send h2 response trailers")
            }
            None => send_h2_data(send_stream, Bytes::new(), true).await,
        };
        if let Err(error) = ended {
            agent_reset(
                error,
                "downstream reset HTTP/2 stream before redundant terminal END_STREAM",
            );
        }
    }
    let first_usage_at_ns = response_summary.first_usage_at_ns();
    Ok(StreamedResponse {
        body_bytes: response_body_bytes,
        summary: response_summary.finish(),
        first_usage_at_ns,
        cut,
    })
}

/// One frame of an upstream response body: a chunk of its data, or its
/// trailers (RFC 9110 §6.5, <https://www.rfc-editor.org/rfc/rfc9110#section-6.5>).
enum UpstreamFrame {
    Data(Bytes),
    Trailers(http::HeaderMap),
}

/// The frames of `response`'s body, decoded as `bytes_stream()` decodes them,
/// with the trailers kept: reqwest's body yields them as its last frame,
/// which `bytes_stream()` discards.
fn upstream_body_frames(
    response: reqwest::Response,
) -> impl futures::Stream<Item = reqwest::Result<UpstreamFrame>> + Unpin {
    use hyper::body::Body as _;
    let mut body = Box::pin(http::Response::<reqwest::Body>::from(response).into_body());
    futures::stream::poll_fn(move |cx| {
        loop {
            let frame = match std::task::ready!(body.as_mut().poll_frame(cx)) {
                None => return std::task::Poll::Ready(None),
                Some(Err(error)) => return std::task::Poll::Ready(Some(Err(error))),
                Some(Ok(frame)) => frame,
            };
            match frame.into_data() {
                Ok(data) => return std::task::Poll::Ready(Some(Ok(UpstreamFrame::Data(data)))),
                Err(frame) => {
                    if let Ok(trailers) = frame.into_trailers() {
                        return std::task::Poll::Ready(Some(Ok(UpstreamFrame::Trailers(trailers))));
                    }
                    // Another frame kind carries nothing to forward.
                }
            }
        }
    })
}

/// The upstream trailers the agent receives: every field a response header
/// of the same name would be forwarded under, so connection-specific fields
/// never reach an HTTP/2 stream (RFC 9113 §8.2.2).
fn forwarded_response_trailers(trailers: http::HeaderMap) -> http::HeaderMap {
    let mut forwarded = http::HeaderMap::new();
    for (name, value) in &trailers {
        if should_forward_response_header(name.as_str()) {
            forwarded.append(name.clone(), value.clone());
        }
    }
    forwarded
}

/// OpenTelemetry (M1): start the LLM span of one inference exchange, and the
/// pre-rehydration content tap when the session exports content.
///
/// `shielded_request_body` is the body **after** request shielding, so the
/// prompt event carries placeholders, not secrets. A compressed body is not
/// valid UTF-8 and contributes no prompt event. Nothing is started for a
/// non-inference request or when telemetry is not configured.
fn start_mitm_llm_span(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    headers: &[(String, String)],
    method: &str,
    target: &str,
    shielded_request_body: &[u8],
) -> (
    Option<ah_otel::SpanRecord>,
    Option<crate::secret_shielding::ResponseContentTap>,
) {
    let Some(telemetry) = context.telemetry.as_ref().filter(|_| inference_endpoint) else {
        return (None, None);
    };
    let parent = telemetry.parent_for(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let operation = if is_responses_inference_request(method, target) {
        "responses"
    } else {
        "chat"
    };
    let body = std::str::from_utf8(shielded_request_body).ok();
    let model = body
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|json| json.get("model").and_then(|m| m.as_str()).map(str::to_string));
    let mut span = telemetry.start_llm_span(parent.as_ref(), operation, model.as_deref());
    let tap = if telemetry.wants_content() {
        if let Some(text) = body {
            telemetry.add_prompt(&mut span, text);
        }
        Some(crate::secret_shielding::ResponseContentTap::new(
            crate::secret_shielding::DEFAULT_CONTENT_TAP_LIMIT,
        ))
    } else {
        None
    };
    (Some(span), tap)
}

/// What [`finish_mitm_llm_span`] completes an exchange's LLM span from.
struct MitmSpanExchange<'a> {
    /// The exchange's capture record (path, host, status, latency).
    capture: &'a MitmCapture,
    /// The request body as relayed upstream (shielded).
    request_body: &'a [u8],
    /// The provider's response, as the bounded head-and-tail summary the
    /// capture keeps (usage sits at the stream's start and end).
    response_body: &'a [u8],
    /// The overload holds absorbed inside the exchange.
    waits: &'a [crate::metrics::WaitInterval],
    /// The account profile whose credential the request carried (RAR1).
    active_credential: Option<&'a ActiveAccountCredential>,
}

/// OpenTelemetry: finish and emit an exchange's LLM span — the completion
/// its tap captured before rehydration (M1), then the response identity,
/// usage, cost, cache outcome and waits ([`crate::metrics::export_llm_span`],
/// M2).
fn finish_mitm_llm_span(
    context: &MitmProxyContext,
    span: Option<ah_otel::SpanRecord>,
    tap: Option<crate::secret_shielding::ResponseContentTap>,
    exchange: MitmSpanExchange<'_>,
) {
    let (Some(telemetry), Some(mut span)) = (context.telemetry.as_ref(), span) else {
        return;
    };
    let status = exchange.capture.status;
    span.set_attribute("http.response.status_code", i64::from(status));
    if status >= 400 {
        span.set_error(format!("provider responded with HTTP {status}"));
    }
    if let Some(tap) = tap {
        let (text, truncated) = tap.into_text();
        telemetry.add_completion(&mut span, &text);
        if truncated {
            span.set_attribute("ah.otel.content_truncated", true);
        }
    }
    let request = serde_json::from_slice::<serde_json::Value>(exchange.request_body).ok();
    let request_model = request
        .as_ref()
        .and_then(|request| request.get("model"))
        .and_then(|model| model.as_str())
        .map(str::to_string)
        .or_else(|| model_from_request_path(&exchange.capture.path));
    // The served account: the profile the request carried, else the one the
    // launcher selected (as on the `LlmApiCall` record).
    let credential_account = exchange
        .active_credential
        .map(|active| active.id.as_str())
        .or(context.cost_capture.attribution.credential_account.as_deref());
    crate::metrics::export_llm_span(
        telemetry,
        span,
        &crate::metrics::LlmExchange {
            dialect: ah_llm_cost::UsageDialect::from_path(&exchange.capture.path),
            provider_host: Some(&exchange.capture.origin_host),
            request: request.as_ref(),
            request_model: request_model.as_deref(),
            response_body: exchange.response_body,
            latency: std::time::Duration::from_millis(exchange.capture.timing.latency_ms),
            waits: exchange.waits,
            credential_account,
            // One MITM serves one agent session: one prompt-cache stream.
            cache_stream: "mitm",
        },
    );
}

/// OpenTelemetry: the `gen_ai.responses` span of one OpenAI Responses turn on
/// a WebSocket (Codex's transport through the transparent MITM): one turn is
/// a `response.create` and the server events up to its `response.completed`.
struct WsTurnSpan {
    span: ah_otel::SpanRecord,
    started: std::time::Instant,
    /// Overload holds absorbed inside the turn (`ah.proxy.rate_limit_wait`).
    waits: Vec<crate::metrics::WaitInterval>,
}

/// What [`finish_websocket_llm_span`] completes a turn's span from.
struct WsTurnExchange<'a> {
    origin_host: &'a str,
    /// The turn's `response.create` payload.
    request_payload: &'a [u8],
    /// The `response.completed` event (it carries the response and usage).
    completed_payload: &'a [u8],
    /// The account profile whose credential the socket carries (RAR1).
    active_credential: Option<&'a ActiveAccountCredential>,
}

/// Start a turn's span at its `response.create`, parented like the HTTP
/// paths: under the upgrade request's `ah-traceparent`, else the session
/// context. `None` for a non-inference socket or without telemetry.
fn start_websocket_llm_span(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    upgrade_headers: &[(String, String)],
    request_payload: &[u8],
) -> Option<WsTurnSpan> {
    let telemetry = context.telemetry.as_ref().filter(|_| inference_endpoint)?;
    let parent =
        telemetry.parent_for(upgrade_headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let model = websocket_request_model(request_payload);
    let mut span = telemetry.start_llm_span(parent.as_ref(), "responses", model.as_deref());
    if telemetry.wants_content() {
        if let Ok(text) = std::str::from_utf8(request_payload) {
            telemetry.add_prompt(&mut span, text);
        }
    }
    Some(WsTurnSpan {
        span,
        started: std::time::Instant::now(),
        waits: Vec::new(),
    })
}

/// The model a `response.create` names (top level, or inside `response`).
fn websocket_request_model(request_payload: &[u8]) -> Option<String> {
    let request = serde_json::from_slice::<serde_json::Value>(request_payload).ok()?;
    request
        .get("model")
        .or_else(|| request.get("response").and_then(|response| response.get("model")))
        .and_then(|model| model.as_str())
        .map(str::to_string)
}

/// Finish a turn's span at its `response.completed` with the response
/// identity, usage, cost, cache outcome and waits
/// ([`crate::metrics::export_llm_span`]).
fn finish_websocket_llm_span(
    context: &MitmProxyContext,
    turn: WsTurnSpan,
    exchange: WsTurnExchange<'_>,
) {
    let Some(telemetry) = context.telemetry.as_ref() else {
        return;
    };
    let WsTurnSpan {
        mut span,
        started,
        waits,
    } = turn;
    if telemetry.wants_content() {
        // The upstream frames, as the provider sent them.
        telemetry.add_completion(
            &mut span,
            &String::from_utf8_lossy(exchange.completed_payload),
        );
    }
    let request = serde_json::from_slice::<serde_json::Value>(exchange.request_payload).ok();
    let request_model = websocket_request_model(exchange.request_payload);
    let credential_account = exchange
        .active_credential
        .map(|active| active.id.as_str())
        .or(context.cost_capture.attribution.credential_account.as_deref());
    crate::metrics::export_llm_span(
        telemetry,
        span,
        &crate::metrics::LlmExchange {
            dialect: ah_llm_cost::UsageDialect::OpenAiResponses,
            provider_host: Some(exchange.origin_host),
            request: request.as_ref(),
            request_model: request_model.as_deref(),
            response_body: exchange.completed_payload,
            latency: started.elapsed(),
            waits: &waits,
            credential_account,
            cache_stream: "mitm",
        },
    );
}

/// Emit the span of a turn that never reached `response.completed` (the
/// socket closed, or the agent started another turn), marked failed.
fn abandon_websocket_llm_span(context: &MitmProxyContext, turn: WsTurnSpan) {
    let Some(telemetry) = context.telemetry.as_ref() else {
        return;
    };
    let mut span = turn.span;
    span.set_error("the WebSocket turn ended before response.completed");
    telemetry.emit(span);
}

/// Resolve the active response-path rehydrator for this exchange, gating on the
/// request being an inference endpoint (the same gate the request path uses).
fn rehydrator_for(
    context: &MitmProxyContext,
    inference_endpoint: bool,
) -> Option<&ResponseRehydrator> {
    context
        .response_rehydrator
        .as_ref()
        .filter(|_| inference_endpoint)
        .map(|r| r.as_ref())
}

/// Emit one `SecretShielded` response-direction event per rehydrated secret.
/// Carries only the neutral placeholder + occurrence count, never the value.
fn emit_rehydration_events(context: &MitmProxyContext, session_id: &str, outcome: &ShieldOutcome) {
    if outcome.is_empty() {
        return;
    }
    for event in outcome.events(session_id, ShieldDirection::Response) {
        if let Some(tx) = context.shield_event_tx.as_ref() {
            let _ = tx.send(event.clone());
        }
        // Also surface on the notification socket so the recorder writes a
        // `SecretShielded` (response direction) RecAgentEvent into AHR.
        if let Some(tx) = context.event_tx.as_ref() {
            let _ = crate::notification_socket::send_shielding_event(tx, event.to_notification());
        }
    }
    tracing::debug!(
        secrets = outcome.replacements.len(),
        occurrences = outcome.total_occurrences(),
        "secret-shielding: rehydrated placeholders in inbound response"
    );
}

/// The per-exchange plaintext writer (`plaintext/<seq>.request.txt`,
/// `.request.body`, `.response.txt`, `.response.body`).
///
/// Its bodies exist for one reader, the recorder's fallback, which rebuilds a
/// session's `LlmRequest` events from them when none of its live events
/// reached the recording (`specs/LLM-Request-Capture.md` LRC-AREQ8). So an
/// exchange's files are removed once its events went to a connected recorder
/// ([`release_plaintext_exchange`]), and what is left is capped
/// ([`PlaintextCap`]): past the cap the oldest exchanges are evicted first,
/// each eviction appended to `body-evictions.ndjson` beside `plaintext/`.
struct PlaintextRecorder {
    dir: PathBuf,
    next_id: AtomicU64,
    cap: Option<PlaintextCap>,
    /// [`release_plaintext_exchange`] removes the files of an exchange whose
    /// events went to a connected recorder.
    remove_recorded: bool,
}

/// LRC-AREQ8's per-session cap on the bodies [`PlaintextRecorder`] keeps.
///
/// The directory is measured by listing it, so the files the release removed
/// and the responses written since are counted as they are on disk. A listing
/// per request would cost a directory scan per request, so the writer lists
/// it each time another thirty-second of the cap has been written: the
/// directory exceeds the cap by at most that much, plus the responses
/// written since the last listing.
struct PlaintextCap {
    max_bytes: u64,
    /// Bytes written since the directory was last measured.
    unmeasured: std::sync::Mutex<u64>,
    /// `body-evictions.ndjson`: one line per evicted exchange.
    eviction_log: PathBuf,
}

/// The file name of [`PlaintextCap::eviction_log`], beside `plaintext/`.
pub const BODY_EVICTIONS_FILE: &str = "body-evictions.ndjson";

struct PlaintextExchange {
    id: u64,
    request_head_path: PathBuf,
    request_body_path: PathBuf,
    response_head_path: PathBuf,
    response_body_path: PathBuf,
    /// `Some` for a credential exchange ([`is_credential_exchange`]): its
    /// bodies are written through
    /// [`ah_credentials::traffic_redaction::TrafficRedactor::redact_credential_exchange_body`],
    /// with the credential values of its request headers known to the
    /// redactor.
    credential_exchange: Option<ah_credentials::traffic_redaction::TrafficRedactor>,
}

/// Whether an exchange is a credential exchange, whose `plaintext/` bodies
/// are redacted field by field (`specs/LLM-Request-Capture.md` § "Captured
/// Data Model"): one to a token endpoint host of the logins the proxy knows
/// (`ah_domain_types::REMOTE_PROXY_AUTH_HOSTS`, e.g. `oauth2.googleapis.com`),
/// one whose path ends in a `token` or `tokeninfo` segment (`/oauth/token`,
/// `/v1/oauth/token`, Copilot's `/copilot_internal/v2/token`), or one whose
/// request body is an OAuth token request
/// ([`ah_credentials::traffic_redaction::carries_oauth_grant`]), which covers
/// a token endpoint on any other host.
fn is_credential_exchange(authority: Option<&str>, target: &str, body: &[u8]) -> bool {
    if authority.is_some_and(crate::remote::auth_host::is_auth_host) {
        return true;
    }
    let path = request_path(target);
    let last_segment = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    if last_segment.eq_ignore_ascii_case("token") || last_segment.eq_ignore_ascii_case("tokeninfo")
    {
        return true;
    }
    ah_credentials::traffic_redaction::carries_oauth_grant(body)
}

/// One `plaintext/` body file being written ([`PlaintextExchange`]).
///
/// An ordinary exchange's bytes go to the file as they arrive, unchanged:
/// the recorder's fallback reads the files while they are still being
/// written. A credential exchange's bytes are collected instead, and after
/// each write the file holds the redaction of everything collected so far
/// ([`ah_credentials::traffic_redaction::TrafficRedactor::redact_credential_exchange_body`]),
/// so a body cut off mid-way leaves the withheld marker, never a prefix of a
/// token. Collection stops past
/// [`ah_credentials::traffic_redaction::MAX_CREDENTIAL_EXCHANGE_BODY`], where
/// the body is withheld whole anyway.
struct PlaintextBody {
    file: tokio::fs::File,
    credential_exchange: Option<CredentialExchangeBody>,
}

struct CredentialExchangeBody {
    redactor: ah_credentials::traffic_redaction::TrafficRedactor,
    collected: Vec<u8>,
}

impl PlaintextBody {
    fn new(
        file: tokio::fs::File,
        credential_exchange: Option<&ah_credentials::traffic_redaction::TrafficRedactor>,
    ) -> Self {
        Self {
            file,
            credential_exchange: credential_exchange.map(|redactor| CredentialExchangeBody {
                redactor: redactor.clone(),
                collected: Vec::new(),
            }),
        }
    }

    /// Append `bytes` to the body and flush it to the file.
    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        use tokio::io::AsyncSeekExt;
        match self.credential_exchange.as_mut() {
            None => self.file.write_all(bytes).await?,
            Some(credential) => {
                let limit = ah_credentials::traffic_redaction::MAX_CREDENTIAL_EXCHANGE_BODY;
                if credential.collected.len() > limit {
                    return Ok(());
                }
                let room = (limit + 1).saturating_sub(credential.collected.len());
                credential.collected.extend_from_slice(&bytes[..bytes.len().min(room)]);
                let redacted =
                    credential.redactor.redact_credential_exchange_body(&credential.collected);
                self.file.set_len(0).await?;
                self.file.seek(std::io::SeekFrom::Start(0)).await?;
                self.file.write_all(redacted.text.as_bytes()).await?;
            }
        }
        self.file.flush().await?;
        Ok(())
    }
}

impl PlaintextRecorder {
    fn new(dir: PathBuf, max_bytes: Option<u64>, remove_recorded: bool) -> Result<Self> {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("create plaintext capture directory {}", dir.display()))?;
        let eviction_log = dir
            .parent()
            .map(|parent| parent.join(BODY_EVICTIONS_FILE))
            .unwrap_or_else(|| dir.join(BODY_EVICTIONS_FILE));
        Ok(Self {
            dir,
            next_id: AtomicU64::new(1),
            cap: max_bytes.map(|max_bytes| PlaintextCap {
                max_bytes,
                unmeasured: std::sync::Mutex::new(0),
                eviction_log,
            }),
            remove_recorded,
        })
    }

    async fn start<'a>(
        &self,
        protocol: &str,
        method: &str,
        target: &str,
        authority: Option<&str>,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
        body: &[u8],
    ) -> Result<PlaintextExchange> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let prefix = self.dir.join(format!("{id:04}"));
        let request_head_path = prefix.with_extension("request.txt");
        let request_body_path = prefix.with_extension("request.body");
        let response_head_path = prefix.with_extension("response.txt");
        let response_body_path = prefix.with_extension("response.body");

        // `specs/LLM-Request-Capture.md` § "Captured Data Model": the
        // plaintext files redact credential headers, credential-named query
        // parameters and recognised credential exchanges. A credential header
        // keeps its name with a marker for a value, a credential-named query
        // parameter likewise; every other header is written as received.
        let headers: Vec<(&str, &str)> = headers.into_iter().collect();
        let mut request_head = String::new();
        request_head.push_str(&format!(
            "{method} {} {protocol}\r\n",
            ah_credentials::traffic_redaction::redact_credential_query(target)
        ));
        if let Some(authority) = authority {
            request_head.push_str(&format!(":authority: {authority}\r\n"));
        }
        for (name, value) in &headers {
            request_head.push_str(name);
            request_head.push_str(": ");
            request_head.push_str(&ah_credentials::traffic_redaction::credential_header_value(
                name, value,
            ));
            request_head.push_str("\r\n");
        }
        request_head.push_str("\r\n");
        // A token exchange's bodies are redacted field by field; the
        // exchange's own header credentials are known to the redactor, so an
        // answer that echoes one (a token-info lookup) loses it too.
        let credential_exchange = is_credential_exchange(authority, target, body).then(|| {
            let mut redactor = ah_credentials::traffic_redaction::TrafficRedactor::new();
            redactor.learn_from_headers(headers.iter().copied());
            redactor
        });
        let body: std::borrow::Cow<'_, [u8]> = match credential_exchange.as_ref() {
            Some(redactor) => std::borrow::Cow::Owned(
                redactor.redact_credential_exchange_body(body).text.into_bytes(),
            ),
            None => std::borrow::Cow::Borrowed(body),
        };
        let written = (request_head.len() + body.len()) as u64;

        tokio::fs::write(&request_head_path, request_head).await.with_context(|| {
            format!(
                "write plaintext request head {}",
                request_head_path.display()
            )
        })?;
        tokio::fs::write(&request_body_path, &body).await.with_context(|| {
            format!(
                "write plaintext request body {}",
                request_body_path.display()
            )
        })?;
        self.enforce_cap(id, written).await;

        Ok(PlaintextExchange {
            id,
            request_head_path,
            request_body_path,
            response_head_path,
            response_body_path,
            credential_exchange,
        })
    }

    /// Count `written` bytes of exchange `current` and, each time another
    /// thirty-second of the cap has been written, measure the directory and
    /// evict the oldest exchanges before `current` until it is within the cap
    /// ([`PlaintextCap`]). Failures are logged: the cap never fails a request.
    async fn enforce_cap(&self, current: u64, written: u64) {
        let Some(cap) = self.cap.as_ref() else {
            return;
        };
        {
            let mut unmeasured = cap.unmeasured.lock().unwrap_or_else(|p| p.into_inner());
            *unmeasured = unmeasured.saturating_add(written);
            if *unmeasured < (cap.max_bytes / 32).max(1) {
                return;
            }
            *unmeasured = 0;
        }
        let dir = self.dir.clone();
        let log = cap.eviction_log.clone();
        let max_bytes = cap.max_bytes;
        let measured = tokio::task::spawn_blocking(move || {
            evict_oldest_exchanges(&dir, max_bytes, current, &log)
        })
        .await;
        if let Err(error) = measured {
            tracing::warn!(%error, "the plaintext capture cap could not be enforced");
        }
    }
}

/// The exchange id a `plaintext/` file belongs to: the leading digits of
/// `<seq>.request.body` and its siblings.
fn plaintext_exchange_id(name: &str) -> Option<u64> {
    let (seq, rest) = name.split_once('.')?;
    if rest.is_empty() || seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse().ok()
}

/// LRC-AREQ8: measure `dir` and, while it holds more than `max_bytes`, remove
/// the oldest exchange before `current`, appending
/// `{"outcome":"body_evicted","seq":N,"bytes":B,"at_ms":T}` to `log` for each.
/// Returns the evicted ids.
fn evict_oldest_exchanges(dir: &Path, max_bytes: u64, current: u64, log: &Path) -> Vec<u64> {
    let mut sizes: std::collections::BTreeMap<u64, (u64, Vec<PathBuf>)> =
        std::collections::BTreeMap::new();
    let mut total = 0u64;
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "cannot measure the plaintext capture");
            return Vec::new();
        }
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().and_then(plaintext_exchange_id) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        total = total.saturating_add(meta.len());
        let slot = sizes.entry(id).or_default();
        slot.0 = slot.0.saturating_add(meta.len());
        slot.1.push(entry.path());
    }
    let mut evicted = Vec::new();
    let mut lines = String::new();
    for (id, (bytes, files)) in sizes {
        if total <= max_bytes || id >= current {
            break;
        }
        for file in &files {
            if let Err(error) = std::fs::remove_file(file) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(file = %file.display(), %error, "cannot evict a plaintext body");
                }
            }
        }
        total = total.saturating_sub(bytes);
        evicted.push(id);
        lines.push_str(&format!(
            "{{\"outcome\":\"body_evicted\",\"seq\":{id},\"bytes\":{bytes},\"at_ms\":{}}}\n",
            Utc::now().timestamp_millis()
        ));
    }
    if !evicted.is_empty() {
        tracing::info!(
            dir = %dir.display(),
            count = evicted.len(),
            first = evicted.first().copied().unwrap_or_default(),
            last = evicted.last().copied().unwrap_or_default(),
            max_bytes,
            "evicted the oldest plaintext capture bodies past the session's cap"
        );
        let appended = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .and_then(|mut file| std::io::Write::write_all(&mut file, lines.as_bytes()));
        if let Err(error) = appended {
            tracing::warn!(log = %log.display(), %error, "cannot log the evicted plaintext bodies");
        }
    }
    evicted
}

/// LRC-AREQ8: remove an exchange's `plaintext/` files once its events went to
/// a connected recorder, when the writer was asked to
/// (`PlaintextArtifactDir::removing_recorded_exchanges`, which the capture
/// wrapper does). A connected recorder is a subscriber of the notification
/// channel: each recorder connection, inbound or to its sink, subscribes. The recorder's fallback reads these files only for a
/// session none of whose live events reached the recording, so a session
/// whose recorder is attached never needs them; a session without one keeps
/// them, within the cap, for the fallback.
async fn release_plaintext_exchange(
    context: &MitmProxyContext,
    exchange: Option<&PlaintextExchange>,
) {
    let Some(exchange) = exchange else {
        return;
    };
    if !context
        .plaintext_recorder
        .as_ref()
        .is_some_and(|recorder| recorder.remove_recorded)
    {
        return;
    }
    if context.event_tx.as_ref().is_none_or(|tx| tx.receiver_count() == 0) {
        return;
    }
    exchange.remove().await;
}

impl PlaintextExchange {
    /// Remove the exchange's files. One that is missing (never written, or
    /// already evicted) is not an error; another failure is logged.
    async fn remove(&self) {
        for path in [
            &self.request_head_path,
            &self.request_body_path,
            &self.response_head_path,
            &self.response_body_path,
        ] {
            if let Err(error) = tokio::fs::remove_file(path).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        seq = self.id,
                        file = %path.display(),
                        %error,
                        "cannot remove a recorded plaintext body"
                    );
                }
            }
        }
    }

    async fn begin_request_body_append(&self) -> Result<PlaintextBody> {
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.request_body_path)
            .await
            .with_context(|| {
                format!(
                    "open plaintext request body {}",
                    self.request_body_path.display()
                )
            })?;
        Ok(PlaintextBody::new(file, self.credential_exchange.as_ref()))
    }

    async fn begin_response(
        &self,
        protocol: &str,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) -> Result<PlaintextBody> {
        let reason = status.canonical_reason().unwrap_or("");
        let mut response_head = String::new();
        response_head.push_str(&format!("{protocol} {} {reason}\r\n", status.as_u16()));
        for (name, value) in headers {
            response_head.push_str(name.as_str());
            response_head.push_str(": ");
            // `Set-Cookie` and any other credential header: see `start`.
            response_head.push_str(&ah_credentials::traffic_redaction::credential_header_value(
                name.as_str(),
                &String::from_utf8_lossy(value.as_bytes()),
            ));
            response_head.push_str("\r\n");
        }
        response_head.push_str("\r\n");

        tokio::fs::write(&self.response_head_path, response_head)
            .await
            .with_context(|| {
                format!(
                    "write plaintext response head {}",
                    self.response_head_path.display()
                )
            })?;
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.response_body_path)
            .await
            .with_context(|| {
                format!(
                    "open plaintext response body {}",
                    self.response_body_path.display()
                )
            })?;
        Ok(PlaintextBody::new(file, self.credential_exchange.as_ref()))
    }
}

async fn send_h2_data(
    send_stream: &mut h2::SendStream<Bytes>,
    mut data: Bytes,
    end_stream: bool,
) -> Result<()> {
    if data.is_empty() {
        send_stream.send_data(data, end_stream).context("send final h2 response data")?;
        return Ok(());
    }

    while !data.is_empty() {
        if send_stream.capacity() == 0 {
            send_stream.reserve_capacity(data.len());
            let capacity = poll_fn(|cx| send_stream.poll_capacity(cx))
                .await
                .ok_or_else(|| anyhow!("h2 response stream closed before capacity"))?
                .context("reserve h2 response capacity")?;
            if capacity == 0 {
                continue;
            }
        }

        let len = send_stream.capacity().min(data.len());
        let chunk = data.split_to(len);
        let last_chunk = data.is_empty();
        send_stream
            .send_data(chunk, end_stream && last_chunk)
            .context("send h2 response data")?;
    }

    Ok(())
}

/// Bytes of a response's END kept beside its first [`RESPONSE_SUMMARY_BYTES`].
const RESPONSE_TAIL_BYTES: usize = 32 * 1024;

/// What the capture keeps of a streamed response body: its head, and — once
/// the head is full — a rolling tail.
///
/// A streamed response reports its usage LAST (Anthropic `message_delta`,
/// OpenAI's final chunk, `response.completed`). Keeping only the first 64 KiB
/// lost the usage of every long stream, so the record said nothing about the
/// most expensive requests (EP14 "stream usage merge"). The tail rejoins the
/// head at a line boundary, so line-oriented SSE parsing sees whole events.
#[derive(Debug, Default)]
struct ResponseSummary {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    overflowed: bool,
    /// When the first chunk carrying a usage object passed
    /// ([`usage_object_starts`]), ns since the Unix epoch; 0 before.
    first_usage_at_ns: u64,
    /// The last bytes of the previous chunk, so a usage key split across two
    /// chunks is still seen.
    carry: Vec<u8>,
}

/// The keys that open a usage object in a streamed response: Anthropic's
/// `message_start` and `message_delta` (`"usage":{`), OpenAI's final chunk
/// and `response.completed`, Gemini's `"usageMetadata":{`. A `"usage":null`
/// (OpenAI's `response.created`) is no usage.
const USAGE_OBJECT_KEYS: [&[u8]; 4] = [
    b"\"usage\":{",
    b"\"usage\": {",
    b"\"usageMetadata\":{",
    b"\"usageMetadata\": {",
];

/// Whether `bytes` contains the start of a usage object.
fn usage_object_starts(bytes: &[u8]) -> bool {
    USAGE_OBJECT_KEYS
        .iter()
        .any(|key| bytes.windows(key.len()).any(|window| window == *key))
}

impl ResponseSummary {
    /// When the first piece of usage streamed through; 0 when none did.
    fn first_usage_at_ns(&self) -> u64 {
        self.first_usage_at_ns
    }

    fn append(&mut self, chunk: &[u8]) {
        if self.first_usage_at_ns == 0 {
            let mut window = std::mem::take(&mut self.carry);
            window.extend_from_slice(chunk);
            if usage_object_starts(&window) {
                self.first_usage_at_ns = now_unix_nanos();
            } else {
                let keep = USAGE_OBJECT_KEYS.iter().map(|key| key.len()).max().unwrap_or(0);
                self.carry = window[window.len().saturating_sub(keep)..].to_vec();
            }
        }
        let room = RESPONSE_SUMMARY_BYTES.saturating_sub(self.head.len());
        let (into_head, rest) = chunk.split_at(chunk.len().min(room));
        self.head.extend_from_slice(into_head);
        if rest.is_empty() {
            return;
        }
        self.overflowed = true;
        self.tail.extend(rest.iter().copied());
        let excess = self.tail.len().saturating_sub(RESPONSE_TAIL_BYTES);
        self.tail.drain(..excess);
    }

    /// The head, for checks that only need the start of the stream.
    fn head(&self) -> &[u8] {
        &self.head
    }

    fn finish(self) -> Vec<u8> {
        let mut out = self.head;
        if self.overflowed {
            let tail: Vec<u8> = self.tail.into_iter().collect();
            // Drop the partial first line: it began before the tail window.
            let start = tail.iter().position(|byte| *byte == b'\n').map_or(tail.len(), |i| i + 1);
            out.extend_from_slice(b"\n\n");
            out.extend_from_slice(&tail[start..]);
        }
        out
    }
}

fn append_response_summary(summary: &mut Vec<u8>, chunk: &[u8]) {
    let remaining = RESPONSE_SUMMARY_BYTES.saturating_sub(summary.len());
    if remaining > 0 {
        summary.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
}

/// Upper bound on the response bytes buffered for tool_use command extraction.
/// Tool-call responses (a single `functionCall`/`tool_use` block) are small; the
/// cap only guards against an unbounded accumulation on a pathological stream.
const ALLOWLIST_SCAN_BYTES: usize = 256 * 1024;

/// Proxy-sourced allowlist population with the happens-before handshake.
///
/// As the MITM streams a model response to the agent, this accumulates the body
/// (across SSE / chunk boundaries) and, when a COMPLETE tool_use / tool-call
/// command becomes parseable, inserts it into the server-owned allowlist and
/// awaits the ack (an in-process lock+insert on the same `Arc` the agent's shim
/// consumes from). The caller invokes [`observe_and_insert`](Self::observe_and_insert)
/// on each chunk BEFORE releasing that chunk downstream, so a partial tool_use
/// never reaches the agent ahead of its allowlist entry.
/// @spec specs/Proxy-Driven-Command-Routing.md
struct AllowlistPopulator {
    allowlist: ah_command_trace_server::SharedAllowlist,
    scan_buf: Vec<u8>,
    inserted: HashSet<String>,
}

impl AllowlistPopulator {
    fn new(allowlist: ah_command_trace_server::SharedAllowlist) -> Self {
        Self {
            allowlist,
            scan_buf: Vec::new(),
            inserted: HashSet::new(),
        }
    }

    /// Append `chunk` to the scan buffer, then insert (idempotently) every
    /// complete, not-yet-registered tool command it now reveals. The insert is a
    /// synchronous lock+insert on the shared allowlist, so it is durably
    /// registered (ack) by the time this returns and before the caller forwards
    /// the chunk to the agent.
    fn observe_and_insert(&mut self, chunk: &[u8]) {
        if self.scan_buf.len() < ALLOWLIST_SCAN_BYTES {
            let room = ALLOWLIST_SCAN_BYTES - self.scan_buf.len();
            self.scan_buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        for command in tool_commands_from_response(&self.scan_buf) {
            if !self.inserted.insert(command.clone()) {
                continue;
            }
            if let Ok(mut list) = self.allowlist.lock() {
                let newly =
                    list.insert(ah_cmdtrace_allowlist::AllowlistEntry::new(command.clone()));
                tracing::info!(
                    command_len = command.len(),
                    newly_inserted = newly,
                    "proxy-sourced allowlist insert (tool_use → allowlist)"
                );
            }
        }
    }
}

/// Extract the full shell-command string(s) of every COMPLETE tool call in a
/// model response body (whole-body JSON) or SSE buffer (`data:` lines). Tolerant
/// of a partial buffer: an incomplete JSON simply yields no commands until the
/// completing bytes arrive. Format-agnostic — it recognizes the tool-call shape
/// of every provider wire the MITM sees (Gemini `functionCall`, OpenAI chat
/// `tool_calls` + Responses `function_call`, Anthropic `tool_use`) and pulls the
/// command out of the tool arguments, so the extraction and the ACP client's
/// insert cannot drift on the command signature.
fn tool_commands_from_response(body: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) {
        collect_tool_commands_from_json(&json, &mut out);
        return out;
    }
    if let Ok(text) = std::str::from_utf8(body) {
        for line in text.lines() {
            let Some(data) = line.trim_start().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(data) {
                collect_tool_commands_from_json(&json, &mut out);
            }
        }
        // Streaming tool calls: providers that emit the tool arguments
        // INCREMENTALLY across many SSE frames (OpenAI chat
        // `choices[].delta.tool_calls[].function.arguments` fragments — the shape
        // qwen-code's DashScope OpenAI-compatible endpoint uses — and OpenAI
        // Responses `response.function_call_arguments.delta`) never present a
        // complete tool call in any single frame, so the per-frame scan above
        // extracts nothing. Reassemble the fragments across the whole buffer, then
        // extract the command once the concatenated arguments parse as complete
        // JSON. @spec specs/Proxy-Driven-Command-Routing.md
        collect_tool_commands_from_sse_stream(text, &mut out);
    }
    // Cursor CLI: the shell tool is delivered as a Connect/protobuf
    // `ExecServerMessage` (`shell_args`), not a JSON/SSE tool-call, so the scans
    // above never see it. Extract the command straight from the protobuf frame so
    // the server-owned allowlist gets the cursor-native shell command and the
    // agent's self-exec'd command routes to the remote command-exec service
    // instead of leaking onto the local FS. Gated on the leading Connect message
    // frame flag byte (`0x00`), which a JSON (`{`/whitespace) or SSE (`data:`)
    // body never starts with, so this never runs for the other provider wires.
    // @spec specs/Proxy-Driven-Command-Routing.md
    if matches!(body.first(), Some(0x00)) {
        for shell in crate::cursor_proto::parse_agent_shell_commands_from_connect_body(body) {
            let command = shell.command.trim();
            if !command.is_empty() {
                out.push(command.to_string());
            }
        }
    }
    out
}

/// Collect shell-command strings from any tool call in one parsed response
/// payload, across every provider wire format. See [`tool_commands_from_response`].
fn collect_tool_commands_from_json(payload: &serde_json::Value, out: &mut Vec<String>) {
    // Gemini: candidates[].content.parts[].functionCall.args.
    if let Some(candidates) = payload.get("candidates").and_then(|v| v.as_array()) {
        for candidate in candidates {
            let Some(parts) = candidate
                .get("content")
                .and_then(|content| content.get("parts"))
                .and_then(|parts| parts.as_array())
            else {
                continue;
            };
            for part in parts {
                if let Some(args) = part.get("functionCall").and_then(|fc| fc.get("args")) {
                    push_command_from_args(args, out);
                }
            }
        }
    }
    // OpenAI chat completions: choices[].message.tool_calls[].function.arguments
    // (a JSON *string*).
    if let Some(choices) = payload.get("choices").and_then(|v| v.as_array()) {
        for choice in choices {
            let Some(tool_calls) = choice
                .get("message")
                .and_then(|message| message.get("tool_calls"))
                .and_then(|calls| calls.as_array())
            else {
                continue;
            };
            for call in tool_calls {
                push_command_from_json_string_args(call.get("function"), out);
            }
        }
    }
    // OpenAI Responses API (non-streaming): output[].type == function_call.
    if let Some(output) = payload.get("output").and_then(|v| v.as_array()) {
        for item in output {
            if matches!(
                item.get("type").and_then(|t| t.as_str()),
                Some("function_call" | "custom_tool_call")
            ) {
                push_command_from_json_string_args(Some(item), out);
            }
        }
    }
    // OpenAI Responses API (streaming): response.output_item.done frames.
    if payload.get("type").and_then(|t| t.as_str()) == Some("response.output_item.done") {
        if let Some(item) = payload.get("item") {
            if matches!(
                item.get("type").and_then(|t| t.as_str()),
                Some("function_call" | "custom_tool_call")
            ) {
                push_command_from_json_string_args(Some(item), out);
            }
        }
    }
    // Anthropic: content[].type == tool_use, input.command.
    if let Some(content) = payload.get("content").and_then(|v| v.as_array()) {
        for block in content {
            if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                if let Some(input) = block.get("input") {
                    push_command_from_args(input, out);
                }
            }
        }
    }
}

/// Reassemble a shell command from streaming SSE tool-call frames whose tool
/// arguments arrive INCREMENTALLY across frames, then extract it once the
/// concatenated arguments parse as complete JSON.
///
/// Two streaming wires need this (their per-frame arguments are partial, so
/// [`collect_tool_commands_from_json`] extracts nothing from any single frame):
///   * OpenAI chat completions: `choices[].delta.tool_calls[]` carry
///     `function.arguments` FRAGMENTS keyed by `index`. qwen-code's DashScope
///     OpenAI-compatible endpoint streams exactly this shape.
///   * OpenAI Responses: `response.function_call_arguments.delta` frames carry an
///     argument `delta` keyed by `item_id` (the `response.output_item.done`
///     terminal frame is already handled non-incrementally above, but a stream
///     may end before it, so reassemble the deltas too).
///
/// Fragments are concatenated per key; a key's command is emitted only once its
/// buffered arguments parse as complete JSON (partial buffers yield nothing,
/// matching the happens-before contract — a command is registered only when
/// complete). Idempotency at the caller ([`AllowlistPopulator`]) dedups against
/// any command the per-frame scan already produced.
fn collect_tool_commands_from_sse_stream(text: &str, out: &mut Vec<String>) {
    use std::collections::BTreeMap;
    // key → concatenated raw arguments JSON string.
    let mut chat_args: BTreeMap<i64, String> = BTreeMap::new();
    let mut responses_args: BTreeMap<String, String> = BTreeMap::new();

    for line in text.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        // OpenAI chat completions streaming deltas.
        if let Some(choices) = json.get("choices").and_then(|v| v.as_array()) {
            for choice in choices {
                let Some(tool_calls) = choice
                    .get("delta")
                    .and_then(|d| d.get("tool_calls"))
                    .and_then(|t| t.as_array())
                else {
                    continue;
                };
                for (pos, call) in tool_calls.iter().enumerate() {
                    // Fragments are keyed by the tool call's `index` (stable across
                    // frames); fall back to positional order if absent.
                    let key = call.get("index").and_then(|i| i.as_i64()).unwrap_or(pos as i64);
                    if let Some(fragment) = call
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(|a| a.as_str())
                    {
                        chat_args.entry(key).or_default().push_str(fragment);
                    }
                }
            }
        }

        // OpenAI Responses streaming argument deltas.
        if json.get("type").and_then(|t| t.as_str())
            == Some("response.function_call_arguments.delta")
        {
            if let Some(delta) = json.get("delta").and_then(|d| d.as_str()) {
                let key = json
                    .get("item_id")
                    .or_else(|| json.get("call_id"))
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_string();
                responses_args.entry(key).or_default().push_str(delta);
            }
        }
    }

    for raw in chat_args.values().chain(responses_args.values()) {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
            push_command_from_args(&parsed, out);
        }
    }
}

/// Pull a shell command out of a tool-call arguments object. Recognizes the
/// common field names (`command` / `cmd` / `script`) and accepts either a string
/// or an argv array (joined with spaces). A blank / missing command is skipped
/// (not every tool call is a shell command — those correctly contribute nothing).
fn push_command_from_args(args: &serde_json::Value, out: &mut Vec<String>) {
    for key in ["command", "cmd", "script"] {
        match args.get(key) {
            Some(serde_json::Value::String(s)) => {
                let s = s.trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
                return;
            }
            Some(serde_json::Value::Array(arr)) => {
                let joined = arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" ");
                let joined = joined.trim();
                if !joined.is_empty() {
                    out.push(joined.to_string());
                }
                return;
            }
            _ => {}
        }
    }
}

/// Like [`push_command_from_args`] but for a container whose `arguments` field is
/// a JSON-encoded *string* (OpenAI `function.arguments` / Responses
/// `function_call.arguments`). Parses it first, then extracts the command.
fn push_command_from_json_string_args(
    container: Option<&serde_json::Value>,
    out: &mut Vec<String>,
) {
    let Some(container) = container else {
        return;
    };
    let Some(raw) = container.get("arguments").and_then(|a| a.as_str()) else {
        return;
    };
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
        push_command_from_args(&parsed, out);
    }
}

#[derive(Default)]
struct SseTerminalDetector {
    tail: Vec<u8>,
}

impl SseTerminalDetector {
    fn observe(&mut self, chunk: &[u8]) -> bool {
        self.tail.extend_from_slice(chunk);
        const MAX_TERMINAL_SCAN_BYTES: usize = 8 * 1024;
        if self.tail.len() > MAX_TERMINAL_SCAN_BYTES {
            let extra = self.tail.len() - MAX_TERMINAL_SCAN_BYTES;
            self.tail.drain(..extra);
        }

        std::str::from_utf8(&self.tail).ok().is_some_and(sse_text_has_terminal_event)
    }
}

pub(crate) fn sse_text_has_terminal_event(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_end_matches('\r');
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return false;
        };
        if data == "[DONE]" {
            return true;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(data) else {
            return false;
        };
        matches!(
            event.get("type").and_then(serde_json::Value::as_str),
            Some("message_stop" | "response.completed")
        )
    })
}

fn sse_text_has_complete_responses_tool_call(text: &str) -> bool {
    complete_responses_sse_tool_calls(text).next().is_some()
}

fn sse_text_has_responses_tool_call_identity(text: &str) -> bool {
    !observed_responses_tool_call_identities(text).is_empty()
}

/// What the monitor-bootstrap stage decided for one request.
enum BootstrapStage {
    /// Answer the agent with this synthesized turn; forward nothing.
    Respond(SyntheticResponse),
    /// Forward these body bytes (rewritten when a synthesized turn was
    /// folded out, re-encoded to the request's `Content-Encoding`).
    Forward(Vec<u8>),
}

/// The monitor-bootstrap stage (Agent Notification Channel M9,
/// [`crate::monitor_bootstrap`]): bootstrap the session's first qualifying
/// Anthropic Messages request, and fold an already-synthesized turn out of
/// every request before it is forwarded.
///
/// Anything this stage cannot read — another endpoint, a body that is not
/// JSON, a `Content-Encoding` it cannot decode — is forwarded untouched: the
/// bootstrap only ever adds a turn to a request it fully understood.
async fn apply_monitor_bootstrap(
    context: &MitmProxyContext,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> BootstrapStage {
    // TEST-ONLY (feature `manager-feed-poc`, Manager technique G measurement):
    // rewrite a fork's unstable prefix details back to its baseline's, on any
    // endpoint (agy's Cloud Code requests are not Messages requests).
    #[cfg(feature = "manager-feed-poc")]
    let body = normalize_prefix_poc(target, headers, body);
    // TEST-ONLY (feature `manager-feed-poc`, Manager option E measurement):
    // answer a marked journal-feed turn without forwarding it, on Anthropic
    // Messages and on OpenAI Responses (Codex), so ahead of the Messages-only
    // gate below.
    #[cfg(feature = "manager-feed-poc")]
    if let (Some(stage), Some(wire)) = (
        crate::manager_feed_poc::stage(),
        crate::manager_feed_poc::feed_wire(method, target),
    ) {
        if let Some((_, decoded)) = decode_request_body(headers, &body) {
            if let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&decoded) {
                if stage.is_feed_turn(wire, &payload) {
                    return BootstrapStage::Respond(
                        stage.answer(wire, target, headers, &payload).await,
                    );
                }
            }
        }
    }
    let Some(endpoint) = monitor_bootstrap::messages_endpoint(method, target) else {
        return BootstrapStage::Forward(body);
    };
    let Some((codec, decoded)) = decode_request_body(headers, &body) else {
        return BootstrapStage::Forward(body);
    };
    // Parsing every inference body only for a fold would tax every exchange of
    // every session; the reserved id prefix is a cheap test for a synthesized
    // turn, and an unsettled bootstrap needs the parse to decide anyway, as
    // does a main-loop request a stale presence record could re-arm
    // (`MonitorBootstrap::inspects_request`).
    let bootstrap_pending = context
        .monitor_bootstrap
        .as_ref()
        .is_some_and(|bootstrap| bootstrap.inspects_request(headers));
    let carries_synthetic_turn = decoded
        .windows(SYNTHETIC_TOOL_USE_ID_PREFIX.len())
        .any(|window| window == SYNTHETIC_TOOL_USE_ID_PREFIX.as_bytes());
    if !bootstrap_pending && !carries_synthetic_turn {
        return BootstrapStage::Forward(body);
    }
    let Ok(mut payload) = serde_json::from_slice::<serde_json::Value>(&decoded) else {
        return BootstrapStage::Forward(body);
    };
    let interception = match &context.monitor_bootstrap {
        Some(bootstrap) => bootstrap.intercept(endpoint, headers, &mut payload).await,
        None if monitor_bootstrap::fold_synthesized_turns(&mut payload).is_empty() => {
            Interception::Unchanged
        }
        None => Interception::Rewritten,
    };
    match interception {
        Interception::Respond(response) => BootstrapStage::Respond(response),
        Interception::Unchanged => BootstrapStage::Forward(body),
        Interception::Rewritten => BootstrapStage::Forward(reencode_request_body(
            codec,
            &payload,
            body,
            "monitor_bootstrap",
        )),
    }
}

/// TEST-ONLY (feature `manager-feed-poc`): the technique G stage of
/// [`crate::manager_prefix_norm_poc`], applied to a body this proxy can decode
/// and parse; anything else is returned untouched.
#[cfg(feature = "manager-feed-poc")]
fn normalize_prefix_poc(target: &str, headers: &[(String, String)], body: Vec<u8>) -> Vec<u8> {
    let Some(stage) = crate::manager_prefix_norm_poc::stage() else {
        return body;
    };
    let parsed = decode_request_body(headers, &body)
        .and_then(|(codec, decoded)| Some((codec, serde_json::from_slice(&decoded).ok()?)));
    let Some((codec, mut payload)) = parsed else {
        return body;
    };
    if stage.normalize(target, &mut payload).changed() {
        reencode_request_body(codec, &payload, body, "manager_prefix_norm_poc")
    } else {
        body
    }
}

/// A request body as JSON-readable bytes for a rewriting stage: decoded from
/// its `Content-Encoding` when that is a coding the stage re-applies
/// ([`BodyCodec`]), the body itself when it carries none. `None` when it
/// carries another coding (a rewrite could not be sent in the coding the
/// request declares) or does not decode, which a rewriting stage answers by
/// forwarding the body untouched.
fn decode_request_body<'a>(
    headers: &[(String, String)],
    body: &'a [u8],
) -> Option<(Option<BodyCodec>, std::borrow::Cow<'a, [u8]>)> {
    let content_encoding = header_value(headers, "content-encoding");
    let codec = BodyCodec::from_header(content_encoding);
    if codec.is_none() && crate::content_coding::declares_content_coding(content_encoding) {
        return None;
    }
    let decoded = crate::content_coding::decode_content_coding(
        content_encoding,
        body,
        MAX_DECODED_REQUEST_BODY_BYTES,
    )?;
    Some((codec, decoded))
}

/// The bytes to forward for a rewritten `payload`: serialized and re-encoded
/// to the request's `codec`. The `original` body when either step fails —
/// a rewrite that cannot be sent intact is not sent at all.
fn reencode_request_body(
    codec: Option<BodyCodec>,
    payload: &serde_json::Value,
    original: Vec<u8>,
    operation: &'static str,
) -> Vec<u8> {
    let Ok(rewritten) = serde_json::to_vec(payload) else {
        return original;
    };
    match codec {
        None => rewritten,
        Some(codec) => match codec.encode(&rewritten) {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation,
                    ?codec,
                    "could not re-encode the rewritten request; forwarding it as sent: {error}"
                );
                original
            }
        },
    }
}

/// The Manager forks' prefix-normalization stage (`FM-AREQ37`,
/// [`crate::prefix_normalization`]): the body with the rules of the session's
/// spec applied, or the body as sent when the session has no stage, the
/// request is not a `POST`, its body cannot be decoded and parsed, no rule
/// applies, or the rewrite cannot be recorded in the stage's ledger (a rewrite
/// that cannot be audited is not made). The decision reads only the body's
/// shape (`specs/Active-Proxy.md` § "Prefix normalization").
fn apply_prefix_normalization(
    context: &MitmProxyContext,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> Vec<u8> {
    // The local wrapper's stage, else the fleet proxy's capture session's.
    let Some(stage) = context
        .prefix_normalization
        .clone()
        .or_else(|| context.upstream_hooks.as_ref().and_then(|hooks| hooks.prefix_normalization()))
    else {
        return body;
    };
    if !method.eq_ignore_ascii_case("POST") {
        return body;
    }
    let parsed = decode_request_body(headers, &body)
        .and_then(|(codec, decoded)| Some((codec, serde_json::from_slice(&decoded).ok()?)));
    let Some((codec, mut payload)) = parsed else {
        return body;
    };
    let outcome = stage.normalize(&mut payload);
    // Encoded before it is recorded: the ledger names only a rewrite that is
    // forwarded.
    let rewritten = if outcome.changed() {
        let encoded =
            serde_json::to_vec(&payload).map_err(anyhow::Error::from).and_then(
                |plain| match codec {
                    None => Ok(plain),
                    Some(codec) => codec.encode(&plain).map_err(anyhow::Error::from),
                },
            );
        match encoded {
            Ok(encoded) => Some(encoded),
            Err(error) => {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "prefix_normalization",
                    "forwarding the request as sent: the rewrite cannot be encoded: {error:#}"
                );
                return body;
            }
        }
    } else {
        None
    };
    if let Err(error) = stage.record(target, &outcome) {
        tracing::warn!(
            component = "llm-api-proxy",
            operation = "prefix_normalization",
            "forwarding the request as sent: the rewrite cannot be recorded: {error:#}"
        );
        return body;
    }
    rewritten.unwrap_or(body)
}

/// What the Manager feed stage decided for one request.
enum FeedStageOutcome {
    /// Answer with this fixed reply; forward nothing.
    Respond(SyntheticResponse),
    /// A feed turn that cannot be answered safely: refuse it with this
    /// status and reason, and forward nothing, since forwarding it would put
    /// a model turn into the baseline. `400` for a body the stage cannot
    /// read (the same bytes would fail again, and Claude Code does not retry
    /// a `4xx`); `500` when the ledger cannot record the turn.
    Refuse(u16, &'static str),
    /// Forward these body bytes, unchanged.
    Forward(Vec<u8>),
}

/// The headers the feed stage reads, from an HTTP/2 request: `readable`
/// (its UTF-8 values) plus, for every header whose value is not UTF-8, its
/// name with an empty value. The stage decides on the presence of a header
/// (a sub-agent's `X-Claude-Code-Agent-Id`), so a header must not vanish
/// because its value is opaque bytes, which HTTP/2 allows
/// (<https://www.rfc-editor.org/rfc/rfc9113#section-8.2.1>). HTTP/1.1
/// requests are refused before this when their headers are not UTF-8.
fn feed_stage_headers<'a>(
    raw: &http::HeaderMap,
    readable: &'a [(String, String)],
) -> std::borrow::Cow<'a, [(String, String)]> {
    let opaque: Vec<(String, String)> = raw
        .iter()
        .filter(|(_, value)| value.to_str().is_err())
        .map(|(name, _)| name.as_str().to_string())
        .filter(|name| !readable.iter().any(|(readable, _)| readable == name))
        .map(|name| (name, String::new()))
        .collect();
    if opaque.is_empty() {
        return std::borrow::Cow::Borrowed(readable);
    }
    let mut headers = readable.to_vec();
    headers.extend(opaque);
    std::borrow::Cow::Owned(headers)
}

/// The Manager proxy-fed baseline's feed stage (`FM-AREQ36`,
/// [`crate::manager_feed`]). Without a stage, and for every request that is
/// not a baseline's own Messages turn, the body is forwarded untouched; a
/// fork's forwarded turn is shown to the stage so it can advance the
/// baseline's cache record.
///
/// The endpoint is judged on `upstream_url`, the URL the provider would be
/// sent (after the hooks' rewrite, its dot segments resolved), not on the
/// agent's raw target: `/v1/messages/.` is a Messages request upstream.
async fn apply_manager_feed_stage(
    context: &MitmProxyContext,
    origin_host: &str,
    upstream_url: &reqwest::Url,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> FeedStageOutcome {
    // The local wrapper's stage, else the fleet proxy's capture session's.
    let Some(stage) = context
        .manager_feed
        .clone()
        .or_else(|| context.upstream_hooks.as_ref().and_then(|hooks| hooks.manager_feed()))
    else {
        return FeedStageOutcome::Forward(body);
    };
    let path = upstream_url.path();
    if !crate::manager_feed::is_messages_inference(method, path) {
        return FeedStageOutcome::Forward(body);
    }
    // A fork of a baseline whose seed failed never reaches the model (FM20
    // follow-up 3A).
    if let Some(reason) = stage.fork_refusal() {
        tracing::warn!(
            component = "llm-api-proxy",
            operation = "manager_feed",
            "refusing a fork's turn: {reason}"
        );
        return FeedStageOutcome::Refuse(400, reason);
    }
    let feed_conversation = match stage.feed_conversation(method, path, headers) {
        Ok(conversation) => conversation,
        Err(error) => {
            // A host's registration that exists but cannot be read: the
            // session may be a baseline, whose feed turn must not reach the
            // model.
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "manager_feed",
                "refusing a request whose host session registration cannot be read: {error}"
            );
            return FeedStageOutcome::Refuse(
                500,
                "Manager feed session registration cannot be read",
            );
        }
    };
    let feed_turn = feed_conversation.is_some();
    if !feed_turn && !stage.reads_forwarded_body(headers) {
        return FeedStageOutcome::Forward(body);
    }
    let payload = decode_request_body(headers, &body)
        .and_then(|(_, decoded)| serde_json::from_slice::<serde_json::Value>(&decoded).ok());
    let Some(payload) = payload else {
        if feed_turn {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "manager_feed",
                "refusing a feed turn whose body cannot be read"
            );
            return FeedStageOutcome::Refuse(400, "Manager feed turn body cannot be read");
        }
        return FeedStageOutcome::Forward(body);
    };
    let Some(conversation) = feed_conversation else {
        stage.observe_forwarded(method, path, headers, &payload);
        return FeedStageOutcome::Forward(body);
    };
    // The seeded start (FM-AREQ36): a baseline with a seed script is
    // answered with the script's turns, then with the fixed reply below.
    match stage.seed_answer(&conversation, &payload) {
        None | Some(crate::manager_feed::SeedAnswer::FixedReply) => {}
        Some(crate::manager_feed::SeedAnswer::Respond(response)) => {
            return FeedStageOutcome::Respond(response);
        }
        Some(crate::manager_feed::SeedAnswer::Refuse(status, reason)) => {
            return FeedStageOutcome::Refuse(status, reason);
        }
    }
    let turn = stage.turn_of(&conversation, &payload);
    let warm = if turn.warm {
        warm_feed_turn(
            context,
            origin_host,
            upstream_url,
            target,
            headers,
            &payload,
        )
        .await
    } else {
        crate::manager_feed::WarmOutcome::NotWarmed
    };
    match stage.record_answer(&turn, &warm) {
        Ok(()) => FeedStageOutcome::Respond(stage.reply(&payload)),
        Err(error) => {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "manager_feed",
                "refusing a feed turn the ledger cannot record: {error:#}"
            );
            FeedStageOutcome::Refuse(500, "Manager feed turn cannot be recorded")
        }
    }
}

/// How long a warm call may take, its replays and waits included, before
/// the feed turn is answered without it.
const FEED_WARM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Send a feed turn to the provider with `max_tokens: 1` and no stream
/// ([`crate::manager_feed::warm_body`]), and record it as the session's
/// forwarding path records an exchange, only its output discarded:
///
/// - admitted by the spend gate and settled against it;
/// - its headers rewritten by the session's credential rewrite (the fleet
///   proxy's injection), sent through the credential broker, and replayed
///   or detoured by [`send_upstream_with_replays`], which reports every
///   answer to the hooks (a held login's refresh after `401`, the fleet
///   limit book);
/// - the account limit headers, the capture channel and the hooks' request
///   log ([`publish_capture`]), the usage record ([`publish_usage`]), the
///   LLM API call event (with its cost), the cache-affinity ledger and the
///   AHR traffic capture.
///
/// Not done for it: secret shielding and the monitor-bootstrap and note
/// stages already ran on the body; the OpenTelemetry span, the plaintext
/// artifact and the request-record tee describe the agent's exchanges, and
/// the agent's exchange here is the answered feed turn; tool events, since a
/// one-token answer calls no tool.
///
/// The agent's body encoding, length, `accept-encoding` and content type
/// are not copied: the call sends plain JSON with one `content-type` and
/// reads a plain answer.
async fn warm_feed_turn(
    context: &MitmProxyContext,
    origin_host: &str,
    upstream_url: &reqwest::Url,
    target: &str,
    headers: &[(String, String)],
    payload: &serde_json::Value,
) -> crate::manager_feed::WarmOutcome {
    use crate::manager_feed::WarmOutcome;
    let body = match serde_json::to_vec(&crate::manager_feed::warm_body(payload)) {
        Ok(body) => body,
        Err(error) => return WarmOutcome::Failed(format!("encode the warm call: {error}")),
    };
    let model = mitm_request_model(&body);
    if let Some(gate) = context.spend_gate.as_ref() {
        match crate::spend_gate::admit(gate, &model).await {
            Ok(None) => {}
            Ok(Some(_)) => return WarmOutcome::Failed("refused by the spend gate".into()),
            Err(error) => return WarmOutcome::Failed(format!("spend gate: {error}")),
        }
    }
    let mut agent_headers: Vec<(String, String)> = headers
        .iter()
        .filter(|(name, _)| {
            ![
                "content-encoding",
                "content-length",
                "accept-encoding",
                "content-type",
            ]
            .iter()
            .any(|dropped| name.eq_ignore_ascii_case(dropped))
        })
        .cloned()
        .collect();
    agent_headers.push(("content-type".to_string(), "application/json".to_string()));
    let first = match forwarded_request_headers(context, origin_host, &agent_headers).await {
        Ok(rewritten) => rewritten,
        Err(_) => return WarmOutcome::Failed("the credential rewrite refused it".into()),
    };
    let mut traffic = begin_traffic_exchange(
        context,
        crate::traffic_capture::TrafficTransport::Http,
        "POST",
        origin_host,
        target,
        true,
        &agent_headers,
        &body,
    );
    let request_started_at_ns = now_unix_nanos();
    let started = std::time::Instant::now();
    let exchange = async {
        let sent = send_upstream_with_replays(
            context,
            origin_host,
            "POST",
            upstream_url,
            &agent_headers,
            &body,
            first,
            "send a Manager feed warm call",
        )
        .await?;
        let UpstreamSend::Response {
            response,
            forwarded_headers,
            active_credential,
            detour,
        } = sent
        else {
            anyhow::bail!("the credential rewrite refused a replay");
        };
        let status = response.status();
        let answer_headers = response.headers().clone();
        let answer = response.bytes().await.context("read the warm call's answer")?;
        Ok((
            status,
            answer_headers,
            answer,
            forwarded_headers,
            active_credential,
            detour,
        ))
    };
    let (status, answer_headers, answer, forwarded_headers, active_credential, detour) =
        match tokio::time::timeout(FEED_WARM_TIMEOUT, exchange).await {
            Ok(Ok(exchange)) => exchange,
            Ok(Err(error)) => return WarmOutcome::Failed(format!("{error:#}")),
            Err(_) => {
                return WarmOutcome::Failed(format!(
                    "no answer within {} s",
                    FEED_WARM_TIMEOUT.as_secs()
                ));
            }
        };
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    record_account_limit_headers(
        context,
        true,
        status.as_u16(),
        active_credential.as_ref(),
        header_pairs(&answer_headers),
    );
    traffic_response_head(&mut traffic, status, &answer_headers);
    if let Some(traffic) = traffic.as_mut() {
        traffic.push_response_bytes(&answer);
    }
    let capture = MitmCapture {
        origin_host: origin_host.to_string(),
        upstream_url: upstream_url.to_string(),
        method: "POST".to_string(),
        path: target.to_string(),
        status: status.as_u16(),
        request_body_bytes: body.len(),
        response_body_bytes: answer.len(),
        timing: RequestTiming {
            request_started_at_ns,
            latency_ms,
            credential_wait_ms: 0,
            rate_limit_wait_ms: 0,
            first_usage_at_ns: 0,
        },
        usage_headers: UsageHeaders::keep(&agent_headers, &owned_header_pairs(&answer_headers)),
        local_answer: false,
    };
    // A refused WebSocket upgrade reaches the agent as the MITM's own `502`,
    // never as the provider's `401`.
    publish_capture(context, &capture, detour.as_deref(), false);
    publish_usage(context, true, &capture, &body, &answer, detour.as_deref());
    if let Some(gate) = context.spend_gate.as_ref() {
        let dialect = ah_llm_cost::UsageDialect::from_path(&capture.path);
        let request_id = uuid::Uuid::now_v7().to_string();
        let turn = crate::spend_gate::WireTurn {
            request_id: &request_id,
            dialect,
            provider: dialect.provider().unwrap_or("unknown"),
            model: &model,
            credential_account: None,
            body: &answer,
        };
        let signals = crate::spend_gate::settle(gate, &turn, status.as_u16()).await;
        if let Some(tx) = context.event_tx.as_ref() {
            crate::spend_gate::send_signals(tx, &signals);
        }
    }
    // The ids the ledger links the feed turn by: the provider request id the
    // LLM API call event and the usage record carry, and the AHR exchange.
    let request_id =
        ah_llm_cost::live_usage::provider_request_id(&capture.usage_headers.response, &answer)
            .unwrap_or_default();
    let exchange_id = traffic
        .as_ref()
        .and_then(crate::traffic_capture::ObservedExchange::captured_exchange_id)
        .map(str::to_owned);
    if let Some(tx) = context.event_tx.as_ref() {
        if should_emit_llm_api_call(&capture, &body) {
            let mut call =
                llm_api_call_data_with(&capture, &body, &answer, Some(&context.cost_capture));
            call.exchange_id = traffic
                .as_ref()
                .and_then(crate::traffic_capture::ObservedExchange::captured_exchange_id)
                .map(|id| id.as_bytes().to_vec())
                .unwrap_or_default();
            let _ = tx.send(ExpectedEventRequest::LlmApiCall(call));
        }
    }
    record_account_cache_exchange(
        context,
        true,
        AccountCacheExchange {
            capture: &capture,
            active: active_credential.as_ref(),
            forwarded_headers: &forwarded_headers,
            request_body: &body,
            response_body: &answer,
            retry_after: retry_after_header(&answer_headers).as_deref(),
        },
    );
    if let Some(traffic) = traffic {
        traffic.complete();
    }
    let reply: serde_json::Value = serde_json::from_slice(&answer).unwrap_or_default();
    WarmOutcome::Answered {
        status: status.as_u16(),
        usage: reply.get("usage").cloned().unwrap_or_default(),
        error_type: reply.pointer("/error/type").cloned().unwrap_or_default(),
        latency_ms,
        detoured: detour.is_some(),
        request_id,
        exchange_id,
    }
}

/// The note stage of the request path (Agent Notification Channel M5,
/// [`crate::notification_injection`]): fold the delivered notes the session's
/// ledger records out of the history before it is forwarded (the injector's
/// ledger, else the one [`TlsMitmProxy::fold_notes_recorded_in`] named; with
/// neither, nothing is folded), and decide whether the response may carry a
/// note. A body this stage cannot read is forwarded untouched and its
/// response is not noted.
fn apply_note_stage(
    context: &MitmProxyContext,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> (Vec<u8>, Option<NoteWire>) {
    let Some(endpoint) = notes::note_endpoint(method, target) else {
        return (body, None);
    };
    let Some((codec, decoded)) = decode_request_body(headers, &body) else {
        return (body, None);
    };
    // Parsing every inference body only to look for a note would tax every
    // exchange of every session; the ASCII element tag is a cheap test.
    if context.notification_injector.is_none()
        && (context.recorded_notes.is_none() || !notes::may_carry_note(&decoded))
    {
        return (body, None);
    }
    let Ok(mut payload) = serde_json::from_slice::<serde_json::Value>(&decoded) else {
        return (body, None);
    };
    let decided = notes::prepare_request(
        context.notification_injector.as_deref(),
        context.recorded_notes.as_deref(),
        endpoint,
        &mut payload,
    );
    if !decided.folded {
        return (body, decided.armed);
    }
    let forwarded = reencode_request_body(codec, &payload, body, "proxy_note");
    (forwarded, decided.armed)
}

/// The note stage of a WebSocket `response.create` (OpenAI Responses over a
/// WebSocket): the same fold, carry and arming as [`apply_note_stage`] on the
/// message's JSON. Returns the message to forward (rewritten only when a note
/// was folded or carried) and whether its response may carry a note.
fn apply_websocket_note_stage(
    context: &MitmProxyContext,
    path: &str,
    message: WsMessage,
) -> (WsMessage, bool) {
    if notes::note_endpoint("POST", path)
        != Some(notes::NoteEndpoint::Inference(NoteWire::OpenAiResponses))
    {
        return (message, false);
    }
    let Some(mut payload) = websocket_payload_json(&message) else {
        return (message, false);
    };
    let decided = notes::prepare_request(
        context.notification_injector.as_deref(),
        context.recorded_notes.as_deref(),
        notes::NoteEndpoint::Inference(NoteWire::OpenAiResponses),
        &mut payload,
    );
    let armed = decided.armed.is_some();
    if !decided.folded {
        return (message, armed);
    }
    match serde_json::to_string(&payload) {
        Ok(text) => (WsMessage::Text(text), armed),
        Err(_) => (message, armed),
    }
}

/// The note stage of an armed response, when its status and headers admit
/// one ([`ResponseNoteStage::for_response`]).
fn note_stage_for(
    context: &MitmProxyContext,
    wire: Option<NoteWire>,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Option<ResponseNoteStage> {
    let wire = wire?;
    let injector = context.notification_injector.clone()?;
    let header =
        |name: reqwest::header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    ResponseNoteStage::for_response(
        injector,
        wire,
        status.as_u16(),
        header(reqwest::header::CONTENT_TYPE),
        header(reqwest::header::CONTENT_ENCODING),
    )
}

/// The agent-facing transforms of a provider response body, in order: the
/// Active Proxy note (M5), which finds its boundary in the provider's bytes,
/// then secret rehydration (M2) of the provider's bytes. A note's own bytes
/// bypass rehydration — they are Agent Harbor's text, not the provider's — and
/// the rehydrator is flushed before them, which is exact because a note only
/// ever goes at a structured-item boundary, where no placeholder can be split.
///
/// The optional telemetry content tap (OpenTelemetry export M1) observes the
/// provider's bytes **before** rehydration, so an exported completion carries
/// the placeholders the provider saw, never the secrets restored for the
/// agent (`specs/OpenTelemetry-Observability-Export.md` § "Pre-rehydration tap
/// in `llm-api-proxy`").
pub(crate) struct AgentFacingTransform<'a, 't> {
    notes: Option<ResponseNoteStage>,
    rehydrate: Option<StreamingRehydrator<'a>>,
    content_tap: Option<&'t mut crate::secret_shielding::ResponseContentTap>,
}

impl<'a, 't> AgentFacingTransform<'a, 't> {
    pub(crate) fn new(
        notes: Option<ResponseNoteStage>,
        rehydrator: Option<&'a ResponseRehydrator>,
    ) -> Self {
        Self {
            notes,
            rehydrate: rehydrator.filter(|r| !r.is_noop()).map(|r| r.stream()),
            content_tap: None,
        }
    }

    /// Feed every provider byte to `tap` before it is rehydrated.
    pub(crate) fn with_content_tap(
        mut self,
        tap: Option<&'t mut crate::secret_shielding::ResponseContentTap>,
    ) -> Self {
        self.content_tap = tap;
        self
    }

    /// The agent-facing bytes for the next provider chunk.
    pub(crate) async fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let Some(stage) = self.notes.as_mut() else {
            return self.provider(chunk);
        };
        let outputs = stage.push(chunk).await;
        self.apply(outputs)
    }

    fn provider(&mut self, bytes: &[u8]) -> Vec<u8> {
        // The tap sees the provider's (tokenized) bytes; rehydration below
        // produces the agent's copy only.
        if let Some(tap) = self.content_tap.as_deref_mut() {
            tap.observe(bytes);
        }
        match self.rehydrate.as_mut() {
            Some(state) => state.push(bytes),
            None => bytes.to_vec(),
        }
    }

    fn apply(&mut self, outputs: Vec<StageOutput>) -> Vec<u8> {
        let mut out = Vec::new();
        for output in outputs {
            match output {
                StageOutput::Provider(bytes) => {
                    let bytes = self.provider(&bytes);
                    out.extend(bytes);
                }
                StageOutput::Note(note) => {
                    if let Some(state) = self.rehydrate.as_mut() {
                        out.extend(state.flush_at_boundary());
                    }
                    out.extend(note);
                }
            }
        }
        out
    }

    /// Everything still held once the provider stream ended, and the
    /// rehydration outcome when a rehydrator ran.
    pub(crate) async fn finish(mut self) -> (Vec<u8>, Option<ShieldOutcome>) {
        let mut out = match self.notes.as_mut() {
            Some(stage) => {
                let outputs = stage.finish().await;
                self.apply(outputs)
            }
            None => Vec::new(),
        };
        let outcome = self.rehydrate.take().map(|state| {
            let (tail, outcome) = state.finish();
            out.extend(tail);
            outcome
        });
        (out, outcome)
    }
}

/// Pass one provider chunk through the session's question rewrite
/// (`specs/Active-Proxy.md` § "Asynchronous question rewrite"), then register
/// any complete shell command the delivered bytes carry with the
/// command-routing allowlist before they are released (the happens-before
/// handshake of `specs/Proxy-Driven-Command-Routing.md`). Without a question
/// stage the chunk is delivered as is.
fn deliver_question_stage<'c>(
    stage: &mut Option<QuestionRewriteStream>,
    allowlist: &mut Option<AllowlistPopulator>,
    chunk: &'c [u8],
) -> std::borrow::Cow<'c, [u8]> {
    let delivered = match stage.as_mut() {
        Some(stage) => std::borrow::Cow::Owned(stage.push(chunk)),
        None => std::borrow::Cow::Borrowed(chunk),
    };
    if let Some(populator) = allowlist.as_mut() {
        if !delivered.is_empty() {
            populator.observe_and_insert(&delivered);
        }
    }
    delivered
}

/// What the question rewrite still holds once the provider stream ended,
/// registered with the allowlist like any delivered bytes.
fn finish_question_stage(
    stage: Option<QuestionRewriteStream>,
    allowlist: &mut Option<AllowlistPopulator>,
) -> Vec<u8> {
    let tail = stage.map(QuestionRewriteStream::finish).unwrap_or_default();
    if let Some(populator) = allowlist.as_mut() {
        if !tail.is_empty() {
            populator.observe_and_insert(&tail);
        }
    }
    tail
}

/// The question rewrite of a response, when the session enabled it and the
/// request planned one ([`question_plan_for`]).
fn question_stage_for(
    plan: Option<Arc<crate::question_rewrite::RewritePlan>>,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Option<QuestionRewriteStream> {
    let header =
        |name: reqwest::header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    QuestionRewriteStream::for_response(
        plan?,
        status.as_u16(),
        header(reqwest::header::CONTENT_TYPE),
        header(reqwest::header::CONTENT_ENCODING),
    )
}

/// SAC-M16 phase 2c: the read-injection plan of an inference request
/// (`crate::read_injection`), when the session's proxy delivery asks for the
/// read injection and something is due in this request's conversation.
/// `None` for any request this stage cannot read: another endpoint, a body
/// that is not JSON or whose `Content-Encoding` does not decode. The request
/// is only read; what is forwarded upstream stays the agent's bytes.
fn read_injection_plan_for(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Option<crate::read_injection::ReadInjectionPlan> {
    let stage = context.agent_config_delivery.as_ref()?;
    if !inference_endpoint || !stage.injects_reads() {
        return None;
    }
    let (_, decoded) = decode_request_body(headers, body)?;
    let payload = serde_json::from_slice::<serde_json::Value>(&decoded).ok()?;
    stage.plan_read_injection(method, target, headers, &payload)
}

/// The read-injection stream of a response, when the request planned one and
/// the response's status and headers admit the edit
/// ([`crate::read_injection::ReadInjectionPlan::for_response`]).
fn read_injection_stream_for(
    plan: Option<crate::read_injection::ReadInjectionPlan>,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Option<crate::read_injection::ReadInjectionStream> {
    let header =
        |name: reqwest::header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    plan?.for_response(
        status.as_u16(),
        header(reqwest::header::CONTENT_TYPE),
        header(reqwest::header::CONTENT_ENCODING),
    )
}

/// The upstream's response headers, marked `x-agent-harbor-synthesized:
/// read-injection` for a response the read injection edits
/// (Proxy-Delivery.md § "Ledger, report and events"). The head goes out
/// before the provider's turn ends, so the mark says the response is under
/// the edit; the ledger says whether the injection was made.
fn read_injection_response_headers(
    headers: &reqwest::header::HeaderMap,
) -> reqwest::header::HeaderMap {
    let mut marked = headers.clone();
    marked.insert(
        reqwest::header::HeaderName::from_static(
            ah_domain_types::monitor_bootstrap::SYNTHESIZED_RESPONSE_HEADER,
        ),
        reqwest::header::HeaderValue::from_static(
            ah_domain_types::agent_config_delivery::SYNTHESIZED_READ_INJECTION,
        ),
    );
    marked
}

/// The agent-facing bytes of one provider chunk after the read injection,
/// when the response has one; the chunk itself otherwise.
fn read_injection_push<'c>(
    stage: &mut Option<&mut crate::read_injection::ReadInjectionStream>,
    chunk: &'c [u8],
) -> std::borrow::Cow<'c, [u8]> {
    match stage.as_deref_mut() {
        Some(stage) => std::borrow::Cow::Owned(stage.push(chunk)),
        None => std::borrow::Cow::Borrowed(chunk),
    }
}

/// What the read injection still holds once the provider's response ended.
fn read_injection_finish(
    stage: &mut Option<&mut crate::read_injection::ReadInjectionStream>,
) -> Vec<u8> {
    stage.as_deref_mut().map(|stage| stage.finish()).unwrap_or_default()
}

/// What the read injection held when the provider's response failed, as
/// the provider sent it.
fn read_injection_abandon(
    stage: &mut Option<&mut crate::read_injection::ReadInjectionStream>,
) -> Vec<u8> {
    stage.as_deref_mut().map(|stage| stage.abandon()).unwrap_or_default()
}

/// The question-rewrite plan of an inference request: its wire and the shell
/// tool its live tool catalog declares. `None` when the session did not
/// enable the rewrite, the request is not inference, or its body cannot be
/// read.
fn question_plan_for(
    context: &MitmProxyContext,
    method: &str,
    target: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Option<Arc<crate::question_rewrite::RewritePlan>> {
    let rewriter = context.question_rewriter.as_ref()?;
    let notes::NoteEndpoint::Inference(wire) = notes::note_endpoint(method, target)? else {
        return None;
    };
    let (_, decoded) = decode_request_body(headers, body)?;
    let payload = serde_json::from_slice::<serde_json::Value>(&decoded).ok()?;
    Some(Arc::new(rewriter.plan(wire, &payload)))
}

/// Write a synthesized response on an HTTP/1.1 connection. The whole body is
/// known, so it is framed by `content-length` (an SSE stream included) and
/// carries the [`SYNTHESIZED_RESPONSE_HEADER`] marker.
async fn write_http11_synthetic_response<W>(
    writer: &mut W,
    response: &SyntheticResponse,
) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let (marker, value) = response.marker_header();
    writer
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {}\r\ncontent-length: {}\r\n\
                 cache-control: no-cache\r\n{marker}: {value}\r\nconnection: close\r\n\r\n",
                response.content_type(),
                response.body.len(),
            )
            .as_bytes(),
        )
        .await?;
    writer.write_all(&response.body).await?;
    writer.flush().await?;
    writer.shutdown().await?;
    Ok(())
}

/// The model a request body names, empty when it names none.
fn mitm_request_model(request_body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(request_body)
        .ok()
        .and_then(|body| body.get("model").and_then(serde_json::Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// Answer a refused turn on an HTTP/2 stream: the status, the JSON error body.
async fn send_h2_spend_refusal(
    mut respond: h2::server::SendResponse<Bytes>,
    refusal: &crate::spend_gate::TurnRefusal,
) -> Result<()> {
    let body = serde_json::to_vec(&refusal.body).unwrap_or_default();
    let head = http::Response::builder()
        .status(refusal.status)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::CONTENT_LENGTH, body.len())
        .body(())
        .context("build h2 spend refusal head")?;
    let mut send_stream =
        respond.send_response(head, false).context("send h2 spend refusal head")?;
    send_h2_data(&mut send_stream, Bytes::from(body), true).await
}

/// Send a synthesized response on an HTTP/2 stream, respecting flow control.
async fn send_h2_synthetic_response(
    mut respond: h2::server::SendResponse<Bytes>,
    response: &SyntheticResponse,
) -> Result<()> {
    let (marker, value) = response.marker_header();
    let head = http::Response::builder()
        .status(200)
        .header(http::header::CONTENT_TYPE, response.content_type())
        .header(http::header::CONTENT_LENGTH, response.body.len())
        .header(http::header::CACHE_CONTROL, "no-cache")
        .header(marker, value)
        .body(())
        .context("build h2 synthesized response head")?;
    let mut send_stream = respond
        .send_response(head, false)
        .context("send h2 synthesized response head")?;
    send_h2_data(&mut send_stream, Bytes::from(response.body.clone()), true).await
}

pub(crate) async fn write_error_response<W>(writer: &mut W, status: u16, reason: &str) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let body = reason.as_bytes();
    writer
        .write_all(
            format!(
                "HTTP/1.1 {} {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                status,
                reason,
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    writer.write_all(body).await?;
    writer.shutdown().await?;
    Ok(())
}

fn build_upstream_client(upstream_ca_cert_path: Option<&Path>) -> Result<reqwest::Client> {
    upstream_client_builder(upstream_ca_cert_path)?
        .build()
        .context("build upstream HTTP client")
}

/// The builder of the HTTP client the proxy calls providers with: rustls, the
/// outbound guard of the tests, and `upstream_ca_cert_path`'s roots when
/// given. The caller adds what its calls need (a timeout, no redirects) and
/// builds it; the proxy's own calls (the forwarded requests, the
/// organization-refusal re-check) all trust the same simulated providers.
pub(crate) fn upstream_client_builder(
    upstream_ca_cert_path: Option<&Path>,
) -> Result<reqwest::ClientBuilder> {
    // Tests set the outbound guard (`ah_credentials::outbound_guard`): a host
    // they did not route to a simulator is refused, never reached.
    let mut builder =
        ah_credentials::outbound_guard::guard(reqwest::Client::builder().use_rustls_tls());
    if let Some(path) = upstream_ca_cert_path {
        let pem = std::fs::read(path)
            .with_context(|| format!("read upstream CA cert {}", path.display()))?;
        // The file may hold several CAs (simulated providers with CAs of
        // their own), as the refresh and issuer clients read it.
        let certs = reqwest::Certificate::from_pem_bundle(&pem)
            .with_context(|| format!("parse upstream CA cert {}", path.display()))?;
        if certs.is_empty() {
            bail!("no certificate in upstream CA cert {}", path.display());
        }
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }
    Ok(builder)
}

pub(crate) fn first_pem_cert_der(pem: &str) -> Result<Vec<u8>> {
    let mut reader = Cursor::new(pem.as_bytes());
    let cert = rustls_pemfile::certs(&mut reader)
        .next()
        .ok_or_else(|| anyhow!("no certificate in PEM"))?
        .context("parse PEM certificate")?;
    Ok(cert.to_vec())
}

/// Wall-clock now as nanoseconds since the Unix epoch (`0` if unrepresentable),
/// consistent with how [`LlmApiCallData::received_at_ns`] is stamped.
fn now_unix_nanos() -> u64 {
    Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64
}

/// [`llm_api_call_data_with`] for a capture with no cost state (tests).
#[cfg(test)]
fn llm_api_call_data(
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
) -> LlmApiCallData {
    llm_api_call_data_with(capture, request_body, response_body, None)
}

/// Build the `LlmApiCall` record for one captured inference exchange.
///
/// Usage goes through the one shared normaliser (`ah_llm_cost`), keyed by the
/// dialect the request PATH names, so every cache field the provider reported
/// lands in a typed field (EP14). With `cost_capture` the record is also
/// attributed to its Agent Harbor session, task and credentials account and
/// carries the request's cache observation.
pub(crate) fn llm_api_call_data_with(
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
    cost_capture: Option<&CostCapture>,
) -> LlmApiCallData {
    let request_json = serde_json::from_slice::<serde_json::Value>(request_body).ok();
    let model = request_json
        .as_ref()
        .and_then(|value| value.get("model"))
        .and_then(|value| value.as_str())
        .or_else(|| {
            request_json
                .as_ref()
                .and_then(|value| value.get("response"))
                .and_then(|value| value.get("model"))
                .and_then(|value| value.as_str())
        })
        .map(ToOwned::to_owned)
        .or_else(|| model_from_request_path(&capture.path))
        .unwrap_or_default();
    let message_count = request_json
        .as_ref()
        .and_then(|value| value.get("messages"))
        .and_then(|value| value.as_array())
        .map(|messages| messages.len() as u32)
        .or_else(|| {
            request_json
                .as_ref()
                .and_then(|value| value.get("contents"))
                .and_then(|value| value.as_array())
                .map(|contents| contents.len() as u32)
        })
        .or_else(|| {
            request_json
                .as_ref()
                .and_then(|value| value.get("input"))
                .and_then(|value| value.as_array())
                .map(|input| input.len() as u32)
        })
        .or_else(|| {
            request_json
                .as_ref()
                .and_then(|value| value.get("response"))
                .and_then(|value| value.get("input"))
                .and_then(|value| value.as_array())
                .map(|input| input.len() as u32)
        })
        .or_else(|| {
            request_json
                .as_ref()
                .and_then(|value| value.get("request"))
                .and_then(|value| value.get("contents"))
                .and_then(|value| value.as_array())
                .map(|contents| contents.len() as u32)
        })
        .or_else(|| cursor_message_count_from_request(capture, request_body))
        .unwrap_or(0);
    let response_summary =
        String::from_utf8_lossy(response_body).chars().take(500).collect::<String>();
    let response_json = parsed_response_json(response_body);
    let dialect = ah_llm_cost::UsageDialect::from_path(&capture.path);
    // The usage object, with a streamed response's pieces deep-merged (the
    // Anthropic `message_start` cache counts and the `message_delta` output).
    // A stream cut before its final usage is counted from `message_start`
    // plus output estimated from the streamed text, and marked estimated
    // (LRC-AREQ1).
    let streamed = ah_llm_cost::live_usage::stream_usage(response_body);
    let usage_estimated = streamed.as_ref().is_some_and(|(_, estimated)| *estimated);
    let usage = match streamed {
        Some((usage, true)) => Some(usage),
        _ => ah_llm_cost::response_usage(response_body),
    };
    let typed = usage.as_ref().map(|usage| {
        ah_llm_cost::normalize_usage(
            dialect,
            usage,
            ah_domain_types::TokenUsageSource::ProxyResponse,
        )
    });
    let mut input_tokens = typed.as_ref().and_then(|usage| usage.input_tokens);
    let mut output_tokens = typed.as_ref().and_then(|usage| usage.output_tokens);
    if input_tokens.is_none() && output_tokens.is_none() {
        if let Some((estimated_input, estimated_output)) =
            cursor_estimated_token_counts(capture, request_body, response_body)
        {
            input_tokens = (estimated_input > 0).then_some(estimated_input);
            output_tokens = (estimated_output > 0).then_some(estimated_output);
        }
    }
    let cache = typed.as_ref().map(LlmApiCallCache::from_usage).unwrap_or_default();

    let has_tool_calls = response_json
        .as_ref()
        .is_some_and(|response| response_has_tool_calls(response, &capture.path))
        || stream_response_has_tool_calls(response_body, &capture.path);

    let attribution = cost_capture.map(|cost| &cost.attribution);
    let text_bytes =
        |value: Option<&String>| value.map(|v| v.as_bytes().to_vec()).unwrap_or_default();
    let cache_observation_json = cost_capture
        .map(|cost| cost.observe(&capture.path, &model, request_json.as_ref()))
        .unwrap_or_default();

    LlmApiCallData {
        // EP14: the Agent Harbor session, not the provider host (which has its
        // own field below). Empty when the launcher named no session; the
        // recorder then stamps the session it is recording.
        session_id: text_bytes(attribution.and_then(|a| a.ah_session_id.as_ref())),
        model: model.as_bytes().to_vec(),
        message_count,
        has_tool_calls,
        input_tokens: input_tokens.unwrap_or(0),
        output_tokens: output_tokens.unwrap_or(0),
        raw_usage_json: usage.and_then(|usage| serde_json::to_vec(&usage).ok()).unwrap_or_default(),
        response_summary: response_summary.into_bytes(),
        received_at_ns: Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64,
        // Session-Analytics M0 agent-wait-time capture: carry the per-request
        // timing measured around the live upstream forward. `request_started_at_ns`
        // and `latency_ms` are real on the live MITM path; the credential /
        // rate-limit waits are non-zero only when a path absorbed such recovery
        // (the raw TLS forward does a single send, so those stay zero there).
        // A consumer decomposes model-wait vs proxy-wait from these fields.
        request_started_at_ns: capture.timing.request_started_at_ns,
        latency_ms: capture.timing.latency_ms,
        credential_wait_ms: capture.timing.credential_wait_ms,
        rate_limit_wait_ms: capture.timing.rate_limit_wait_ms,
        // The raw-TLS MITM path does not resolve the proxy's active credential
        // account (that state lives on the session/auto-switch path); the
        // launcher's selected account, when it named one, attributes it (PM1,
        // EP14 subscription reports).
        serving_credential_account: text_bytes(
            attribution.and_then(|a| a.credential_account.as_ref()),
        ),
        provider_host: capture.origin_host.as_bytes().to_vec(),
        task_id: text_bytes(attribution.and_then(|a| a.task_id.as_ref())),
        cache_read_tokens: cache.read,
        cache_write_tokens: cache.write,
        cache_write_5m_tokens: cache.write_5m,
        cache_write_1h_tokens: cache.write_1h,
        cache_observation_json,
        // EP16: a remote compaction is recorded as one, so the session's
        // record shows the provider compacted (and read none of the
        // substrate's instructions) rather than an ordinary turn.
        remote_compaction: request_json
            .as_ref()
            .and_then(|body| crate::compaction::remote_compaction(Some(&capture.path), body))
            .map(|kind| kind.label().as_bytes().to_vec())
            .unwrap_or_default(),
        // Set by the caller when the exchange was captured (HD-AREQ5).
        exchange_id: Vec::new(),
        // LRC-AREQ1: what the exchange's usage record needs beyond the usage.
        usage_facts: std::sync::Arc::new(crate::notification_socket::LlmUsageFacts {
            request_id: ah_llm_cost::live_usage::provider_request_id(
                &capture.usage_headers.response,
                response_body,
            )
            .unwrap_or_default()
            .into_bytes(),
            role: ah_llm_cost::live_usage::classify_request_role(
                &capture.usage_headers.request,
                &capture.path,
                request_json.as_ref(),
            )
            .as_str()
            .as_bytes()
            .to_vec(),
            window_headers_json: ah_llm_cost::live_usage::window_headers(
                &capture.usage_headers.response,
            )
            .and_then(|windows| serde_json::to_vec(&windows).ok())
            .unwrap_or_default(),
            estimated: usage_estimated,
            first_usage_at_ns: capture.timing.first_usage_at_ns,
        }),
    }
}

/// The context window a captured request ran with, for its usage record's
/// `contextWindowTokens` (`ah_llm_cost::occupancy::effective_context_window`):
/// 1M when its `anthropic-beta` header asked for it or its model id is a
/// `[1m]` variant, else the price table's window, else `None`.
pub(crate) fn effective_window_of(capture: &MitmCapture, model: &str) -> Option<u64> {
    let table = ah_llm_cost::PriceTable::builtin_shared()?;
    ah_llm_cost::occupancy::effective_context_window(
        table,
        model,
        capture
            .usage_headers
            .request
            .iter()
            .filter(|(name, _)| {
                name.eq_ignore_ascii_case(ah_llm_cost::live_usage::ANTHROPIC_BETA_HEADER)
            })
            .map(|(_, value)| value.as_str()),
    )
}

/// The `LlmApiCall` of one exchange the AHR traffic capture holds, for a
/// proxy path that emits none of its own (HD-AREQ5: the forwarding proxy's
/// Responses traffic). The same reading of the request and response as the
/// MITM's own calls ([`llm_api_call_data_with`]), so the `LlmRequest` the
/// recorder writes looks the same whichever path served the call.
pub(crate) fn llm_api_call_for_exchange(
    origin_host: &str,
    method: &str,
    path: &str,
    status: u16,
    request_body: &[u8],
    response_body: &[u8],
) -> LlmApiCallData {
    let capture = MitmCapture {
        origin_host: origin_host.to_string(),
        upstream_url: String::new(),
        method: method.to_string(),
        path: path.to_string(),
        status,
        request_body_bytes: request_body.len(),
        response_body_bytes: response_body.len(),
        timing: RequestTiming::default(),
        usage_headers: UsageHeaders::default(),
        local_answer: false,
    };
    llm_api_call_data_with(&capture, request_body, response_body, None)
}

fn model_from_request_path(path: &str) -> Option<String> {
    let path = path.split('?').next().unwrap_or(path);
    let (_, model_method) = path.split_once("/models/")?;
    let model = model_method.split(':').next().unwrap_or(model_method);
    (!model.is_empty()).then(|| model.to_string())
}

/// The result of the request-path secret-shielding stage for one inference body.
#[derive(Debug)]
enum OutboundShieldResult {
    /// Forward these bytes upstream with the request's own headers: the body
    /// as the agent sent it, or the shielded rewrite of a body that carried
    /// no content coding.
    Forward(Vec<u8>),
    /// Forward this shielded rewrite of a content-coded body. It is the
    /// decoded plaintext with the secrets tokenized and carries no coding, so
    /// the caller removes the request's `Content-Encoding` and declares the
    /// new length ([`declare_uncoded_request_body`]).
    ForwardDecoded(Vec<u8>),
    /// The body could not be fully scanned and was blocked: `strict` mode
    /// refused a body it could not parse, or the body declares a content
    /// coding the proxy cannot decode. The caller must respond with an error
    /// and NOT relay upstream.
    Blocked(String),
}

/// The most bytes a content-coded request body may decode to before the
/// proxy reads it (the shield, the capture, the request stages): the bound on
/// a request body as the proxy reads one off the wire, so a coded body is
/// read up to the size an uncoded one may have. A body decoding to more is
/// unreadable; decoding it stops one byte past this bound, so a
/// decompression bomb costs at most that much memory
/// ([`crate::content_coding::decode_content_coding`]).
pub(crate) const MAX_DECODED_REQUEST_BODY_BYTES: usize = MAX_BODY_BYTES;

/// A content coding the proxy's request-rewriting stages (the notification
/// fold, the monitor bootstrap, prefix normalization) re-apply to a body they
/// rewrote, so the provider still receives the coding the request declares:
/// `gzip` (`x-gzip`) and `deflate`. A body in any other coding is left as
/// sent by those stages. Decoding goes through the one bounded decoder,
/// [`crate::content_coding::decode_content_coding`]; secret shielding does
/// not re-encode at all (see [`shield_outbound_request_body`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyCodec {
    Gzip,
    Deflate,
}

impl BodyCodec {
    /// Classify a `Content-Encoding` header value. Only the two single-step
    /// codings the stages re-apply are recognized; `identity`, an empty
    /// header, a stacked list (e.g. `gzip, br`), or any other token returns
    /// `None`.
    pub(crate) fn from_header(value: Option<&str>) -> Option<Self> {
        let raw = value?.trim();
        if raw.is_empty() {
            return None;
        }
        match raw.to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Some(BodyCodec::Gzip),
            "deflate" => Some(BodyCodec::Deflate),
            _ => None,
        }
    }

    /// Compress `body` for relay upstream so the provider receives a body that
    /// still matches its declared `Content-Encoding`.
    fn encode(self, body: &[u8]) -> std::io::Result<Vec<u8>> {
        use std::io::Write as _;
        match self {
            BodyCodec::Gzip => {
                let mut enc =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(body)?;
                enc.finish()
            }
            BodyCodec::Deflate => {
                let mut enc =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(body)?;
                enc.finish()
            }
        }
    }
}

/// Apply the request-path secret-shielding stage to an inference request body
/// before relay: M1 known-value tokenization, the M3 pattern/entropy backstop
/// for undeclared secrets, the department patterns, and the fail-closed gates
/// on unscannable bodies. Emits one `SecretShielded` event per replaced known
/// value and one `PatternDetection` event per undeclared secret the backstop
/// caught.
///
/// When no runtime is configured or the body is not an inference endpoint,
/// the original bytes are forwarded unchanged.
///
/// `content_encoding` is the request's `Content-Encoding` header value, if
/// any (<https://www.rfc-editor.org/rfc/rfc9110#section-8.4>). A body that
/// declares a coding is decoded first, whatever the coding (`zstd`
/// (<https://www.rfc-editor.org/rfc/rfc8878#section-7.2>), `br`, `gzip`,
/// `deflate`, or a stacked list of them), so the scan always reads the
/// plaintext:
///
/// - the shield changed nothing: the body is forwarded exactly as the agent
///   sent it, coding and all ([`OutboundShieldResult::Forward`]);
/// - the shield rewrote it: the shielded plaintext is forwarded uncoded
///   ([`OutboundShieldResult::ForwardDecoded`]). One rule for every coding,
///   with nothing to re-compress and so nothing that can fail after the scan;
/// - the body does not decode (an unknown coding, a corrupt or truncated
///   stream, or more than [`MAX_DECODED_REQUEST_BODY_BYTES`] decoded): it is
///   blocked in every mode. `on` mode forwards a body it could not parse
///   because the backstop still read its bytes; a coded body the proxy
///   cannot decode hides everything, from the backstop as well.
fn shield_outbound_request_body(
    context: &MitmProxyContext,
    inference_endpoint: bool,
    session_id: &str,
    body: &[u8],
    content_encoding: Option<&str>,
) -> OutboundShieldResult {
    let Some(runtime) = context.request_shield_runtime.as_ref().filter(|_| inference_endpoint)
    else {
        return OutboundShieldResult::Forward(body.to_vec());
    };
    if !crate::content_coding::declares_content_coding(content_encoding) {
        return emit_shield_decision(context, session_id, runtime.shield_outbound(body));
    }
    let Some(plaintext) = crate::content_coding::decode_content_coding(
        content_encoding,
        body,
        MAX_DECODED_REQUEST_BODY_BYTES,
    ) else {
        let reason = format!(
            "outbound inference body declares Content-Encoding: {} but the proxy cannot decode \
             it (an unknown coding, a corrupt stream, or more than \
             {MAX_DECODED_REQUEST_BODY_BYTES} bytes decoded); blocked so no secret leaves \
             unscanned",
            content_encoding.unwrap_or("").trim()
        );
        return emit_shield_decision(context, session_id, ShieldDecision::Blocked { reason });
    };
    match emit_shield_decision(context, session_id, runtime.shield_outbound(&plaintext)) {
        OutboundShieldResult::Forward(shielded) if shielded == *plaintext => {
            OutboundShieldResult::Forward(body.to_vec())
        }
        OutboundShieldResult::Forward(shielded) => {
            tracing::debug!(
                content_encoding = content_encoding.unwrap_or(""),
                "secret-shielding: decoded and shielded a content-coded outbound body; \
                 forwarding it uncoded"
            );
            OutboundShieldResult::ForwardDecoded(shielded)
        }
        other => other,
    }
}

/// Declare `headers` for a request body forwarded uncoded after the shield
/// rewrote its decoded plaintext ([`OutboundShieldResult::ForwardDecoded`]):
/// every `Content-Encoding` is removed (the body carries no coding; RFC 9110
/// § 8.4, <https://www.rfc-editor.org/rfc/rfc9110#section-8.4>) and a
/// `Content-Length` is set to `body_len`
/// (<https://www.rfc-editor.org/rfc/rfc9110#section-8.6>). The later stages,
/// the capture and the forwarded request all read these headers. The upstream
/// client frames the body itself (`Content-Length` and `Transfer-Encoding`
/// are hop-by-hop here, [`should_forward_request_header`]), on HTTP/1.1 and
/// HTTP/2 alike, so the length declared here only keeps the recorded head
/// consistent with the body.
fn declare_uncoded_request_body(headers: &mut Vec<(String, String)>, body_len: usize) {
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-encoding"));
    let mut declared = false;
    for (name, value) in headers.iter_mut() {
        if name.eq_ignore_ascii_case("content-length") {
            *value = body_len.to_string();
            declared = true;
        }
    }
    if !declared {
        headers.push(("content-length".to_string(), body_len.to_string()));
    }
}

/// A request body as the proxy's own readers see it (the semantic events,
/// `requests.jsonl`, the account cache, the usage record, the telemetry
/// span): decoded from its `Content-Encoding` through
/// [`crate::content_coding::decode_content_coding`]. The forwarded bytes
/// stay the agent's own; only the reading is decoded.
struct ReadableRequestBody<'a> {
    /// The decoded body, or the body as sent when it carries no coding or
    /// cannot be decoded.
    bytes: std::borrow::Cow<'a, [u8]>,
    /// The `Content-Encoding` the body declares when it could not be decoded
    /// (an unknown coding, a corrupt stream, or more than
    /// [`MAX_DECODED_REQUEST_BODY_BYTES`] decoded), so a record can say why it
    /// holds no body.
    undecoded_coding: Option<String>,
}

fn readable_request_body<'a>(
    headers: &[(String, String)],
    body: &'a [u8],
) -> ReadableRequestBody<'a> {
    let content_encoding = header_value(headers, "content-encoding");
    match crate::content_coding::decode_content_coding(
        content_encoding,
        body,
        MAX_DECODED_REQUEST_BODY_BYTES,
    ) {
        Some(bytes) => ReadableRequestBody {
            bytes,
            undecoded_coding: None,
        },
        None => ReadableRequestBody {
            bytes: std::borrow::Cow::Borrowed(body),
            undecoded_coding: content_encoding.map(|coding| coding.trim().to_string()),
        },
    }
}

/// Emit the shielding observability events for a [`ShieldDecision`] and translate
/// it into an [`OutboundShieldResult`]. Shared by the uncoded and the
/// decoded request paths, and by the refusal of a body that does not decode.
fn emit_shield_decision(
    context: &MitmProxyContext,
    session_id: &str,
    decision: ShieldDecision,
) -> OutboundShieldResult {
    match decision {
        ShieldDecision::Blocked { reason } => {
            tracing::warn!(
                %reason,
                "secret-shielding: blocked outbound inference request (unscannable body)"
            );
            // Surface a `SecretLeakBlocked` event on the notification socket so
            // the recorder writes a RecAgentEvent into AHR (non-sensitive reason
            // only — never the secret value).
            if let Some(tx) = context.event_tx.as_ref() {
                let _ = crate::notification_socket::send_shielding_event(
                    tx,
                    crate::request_shield::secret_leak_blocked_notification(session_id, &reason),
                );
            }
            OutboundShieldResult::Blocked(reason)
        }
        ShieldDecision::Forward {
            bytes,
            known,
            backstop,
            department,
            degraded,
        } => {
            if !known.is_empty() {
                for event in known.events(session_id, ShieldDirection::Request) {
                    if let Some(tx) = context.shield_event_tx.as_ref() {
                        let _ = tx.send(event.clone());
                    }
                    // Surface `SecretShielded` (request direction) on the
                    // notification socket → recorder → AHR.
                    if let Some(tx) = context.event_tx.as_ref() {
                        let _ = crate::notification_socket::send_shielding_event(
                            tx,
                            event.to_notification(),
                        );
                    }
                }
            }
            if !backstop.is_empty() {
                if let Some(tx) = context.pattern_event_tx.as_ref() {
                    for hit in &backstop.hits {
                        let _ = tx.send(PatternDetectionEvent::from_hit(session_id, hit));
                    }
                }
            }
            // Department patterns (M7f): one `SecretShielded` event per
            // pattern, named by its static, value-free `pattern:<name>` id
            // (`specs/Outbound-Secret-Shielding.md` § Security and audit), never
            // by the token or the value.
            for (pattern, occurrences) in department.by_pattern() {
                let event = SecretShieldedEvent {
                    session_id: session_id.to_string(),
                    secret_name: pattern.event_id().to_string(),
                    occurrences,
                    direction: ShieldDirection::Request,
                };
                if let Some(tx) = context.event_tx.as_ref() {
                    let _ = crate::notification_socket::send_shielding_event(
                        tx,
                        event.to_notification(),
                    );
                }
                if let Some(tx) = context.shield_event_tx.as_ref() {
                    let _ = tx.send(event);
                }
            }
            if degraded {
                // `on` mode forwarded a body it could not fully scan. Surface a
                // `SecretShieldDegraded` event so the recorder marks the session
                // capability `degraded` and writes the audit record.
                if let Some(tx) = context.event_tx.as_ref() {
                    let _ = crate::notification_socket::send_shielding_event(
                        tx,
                        crate::request_shield::secret_shield_degraded_notification(
                            session_id,
                            "on mode forwarded an outbound inference body it could not fully scan",
                        ),
                    );
                }
            }
            tracing::debug!(
                known_secrets = known.replacements.len(),
                known_occurrences = known.total_occurrences(),
                backstop_hits = backstop.hits.len(),
                backstop_occurrences = backstop.total_occurrences(),
                department_occurrences = department.total(),
                degraded,
                "secret-shielding: scanned outbound inference request"
            );
            OutboundShieldResult::Forward(bytes)
        }
    }
}

fn emit_mitm_request_events_with_state(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    consumed_codex_collaboration_messages: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
    path: &str,
    request_body: &[u8],
) -> Vec<String> {
    emit_cursor_tool_results(tx, expected_tools, completed_tools, path, request_body);

    let mut deferred_tool_results = Vec::new();
    if let Ok(request_json) = serde_json::from_slice::<serde_json::Value>(request_body) {
        let (all_spawn_results, owned_spawn_results) = codex_spawn_result_ids(&request_json, path);
        let mut newly_completed_tool_ids = Vec::new();
        for tool_use_id in tool_result_ids_from_request(&request_json, path) {
            if all_spawn_results.contains(&tool_use_id) {
                if owned_spawn_results.contains(&tool_use_id) {
                    deferred_tool_results.push(tool_use_id);
                }
                continue;
            }
            let (event, is_new_result) =
                correlate_tool_result(expected_tools, completed_tools, tool_use_id.clone());
            if is_new_result {
                newly_completed_tool_ids.push(tool_use_id);
            }
            if let Some(event) = event {
                let _ = tx.send(ExpectedEventRequest::ToolResult(event));
            }
        }

        emit_codex_implicit_collaboration_result_with_explicit_results(
            tx,
            expected_tools,
            completed_tools,
            consumed_codex_collaboration_messages,
            path,
            &request_json,
            &newly_completed_tool_ids,
        );
    }
    deferred_tool_results.sort_unstable();
    deferred_tool_results.dedup();
    deferred_tool_results
}

#[cfg(test)]
fn emit_mitm_request_events(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    path: &str,
    request_body: &[u8],
) -> Vec<String> {
    let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
    emit_mitm_request_events_with_state(
        tx,
        expected_tools,
        completed_tools,
        &consumed_messages,
        path,
        request_body,
    )
}

/// Ensures request-side spawn completion evidence is not lost when forwarding
/// fails or the downstream connection cancels its handler. On the success path
/// callers explicitly emit after the upstream role-terminal barrier responds;
/// otherwise `Drop` records the already-observed tool result before unwinding.
struct DeferredRequestToolResultsGuard {
    tx: Option<broadcast::Sender<ExpectedEventRequest>>,
    expected_tools: Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: Arc<Mutex<HashSet<String>>>,
    tool_use_ids: Vec<String>,
}

impl DeferredRequestToolResultsGuard {
    fn new(
        tx: broadcast::Sender<ExpectedEventRequest>,
        expected_tools: Arc<Mutex<HashMap<String, ExpectedEventData>>>,
        completed_tools: Arc<Mutex<HashSet<String>>>,
        tool_use_ids: Vec<String>,
    ) -> Self {
        Self {
            tx: Some(tx),
            expected_tools,
            completed_tools,
            tool_use_ids,
        }
    }

    fn emit(mut self) {
        self.emit_inner();
    }

    fn emit_inner(&mut self) {
        let Some(tx) = self.tx.take() else {
            return;
        };
        emit_deferred_request_tool_results(
            &tx,
            &self.expected_tools,
            &self.completed_tools,
            &self.tool_use_ids,
        );
        self.tool_use_ids.clear();
    }
}

impl Drop for DeferredRequestToolResultsGuard {
    fn drop(&mut self) {
        self.emit_inner();
    }
}

/// Released Codex clients report `spawn_agent` twice: an immediate
/// `function_call_output` acknowledges the new task name, while the child's
/// terminal response is what completes the parent-side lifecycle. A scenario
/// role-terminal barrier holds this request's upstream response until that
/// terminal response exists. Keep the stable call IDs request-local and emit
/// their ToolResult immediately after the gated upstream response arrives,
/// before any next-parent tool from that response is announced.
///
/// The first set contains every spawn call/result pair in request history. The
/// second contains only pairs owned by the active role. A child request can
/// inherit its parent's spawn pair before the parent-to-child `NEW_TASK`
/// message; that inherited pair must be ignored rather than released by the
/// child's independent response.
fn codex_spawn_result_ids(
    request: &serde_json::Value,
    path: &str,
) -> (HashSet<String>, HashSet<String>) {
    if !path.contains("/responses") {
        return (HashSet::new(), HashSet::new());
    }

    let Some(input) = request.get("input").and_then(serde_json::Value::as_array) else {
        return (HashSet::new(), HashSet::new());
    };
    let active_role_start = input
        .iter()
        .rposition(codex_agent_message_is_parent_to_child)
        .map_or(0, |index| index + 1);
    let all_spawn_call_ids = input
        .iter()
        .filter(|item| {
            item.get("type").and_then(serde_json::Value::as_str) == Some("function_call")
                && item.get("name").and_then(serde_json::Value::as_str) == Some("spawn_agent")
        })
        .filter_map(|item| {
            item.get("call_id")
                .or_else(|| item.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect::<HashSet<_>>();
    let owned_spawn_call_ids = input
        .iter()
        .enumerate()
        .filter(|item| {
            item.0 >= active_role_start
                && item.1.get("type").and_then(serde_json::Value::as_str) == Some("function_call")
                && item.1.get("name").and_then(serde_json::Value::as_str) == Some("spawn_agent")
        })
        .filter_map(|(_, item)| {
            item.get("call_id")
                .or_else(|| item.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect::<HashSet<_>>();
    let result_ids = input
        .iter()
        .filter(|item| {
            item.get("type").and_then(serde_json::Value::as_str) == Some("function_call_output")
        })
        .filter_map(|item| {
            item.get("call_id")
                .or_else(|| item.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect::<HashSet<_>>();
    (
        result_ids.intersection(&all_spawn_call_ids).cloned().collect(),
        result_ids.intersection(&owned_spawn_call_ids).cloned().collect(),
    )
}

fn emit_deferred_request_tool_results(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    tool_use_ids: &[String],
) {
    for tool_use_id in tool_use_ids {
        let (event, _) =
            correlate_tool_result(expected_tools, completed_tools, tool_use_id.clone());
        if let Some(event) = event {
            let _ = tx.send(ExpectedEventRequest::ToolResult(event));
        }
    }
}

/// Record a request-side tool result while holding the expected-event lock
/// until the completed-set update is decided. Response processing takes the
/// locks in the same order, so a fast client cannot slip a result between
/// expected-event registration and the late-result check.
fn correlate_tool_result(
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    tool_use_id: String,
) -> (Option<ExpectedEventData>, bool) {
    let expected_guard = expected_tools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let event = expected_guard.get(&tool_use_id).cloned();
    let is_new_result = completed_tools
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(tool_use_id);
    (event.filter(|_| is_new_result), is_new_result)
}

/// Register a response-side expected event and report whether its result was
/// already observed in a later request. HTTP/2 clients may dispatch a tool and
/// send its result before the MITM finishes draining the response stream that
/// declared the call.
fn register_expected_tool(
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    event: &ExpectedEventData,
) -> bool {
    let Ok(tool_use_id) = event.tool_use_id_str() else {
        return false;
    };
    let mut tools = expected_tools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let was_known = tools.insert(tool_use_id.to_string(), event.clone()).is_some();
    !was_known
        && completed_tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(tool_use_id)
}

/// Complete Codex collaboration tools whose released clients omit the usual
/// `function_call_output` item when resuming the parent.
///
/// A child-to-parent `FINAL_ANSWER` is the provider-native completion evidence
/// for one pending `wait_agent`; any other child-to-parent message can complete
/// one pending `interrupt_agent`. Parent-to-child `NEW_TASK` messages are not
/// completion evidence. Refuse ambiguous matches instead of guessing by
/// arrival time when more than one tool of the same kind is unresolved. Only
/// successfully correlated messages and mailbox deliveries paired with a new
/// explicit collaboration result are consumed. Consumption is scoped by the
/// Codex session key, so early requests can be replayed after response-side
/// event registration without leaking state across sessions.
#[cfg(test)]
fn emit_codex_implicit_collaboration_result(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    consumed_messages: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
    path: &str,
    request: &serde_json::Value,
) {
    emit_codex_implicit_collaboration_result_with_explicit_results(
        tx,
        expected_tools,
        completed_tools,
        consumed_messages,
        path,
        request,
        &[],
    );
}

fn emit_codex_implicit_collaboration_result_with_explicit_results(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    consumed_messages: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
    path: &str,
    request: &serde_json::Value,
    newly_completed_tool_ids: &[String],
) {
    if !path.contains("/responses") {
        return;
    }

    let input = request
        .get("input")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let parent_messages = input
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.get("type").and_then(serde_json::Value::as_str) == Some("agent_message")
                && codex_agent_message_is_child_to_parent(item)
        })
        .collect::<Vec<_>>();
    if parent_messages.is_empty() {
        return;
    }

    let session_key = codex_request_session_key(request);
    let newly_completed_tool_ids =
        newly_completed_tool_ids.iter().map(String::as_str).collect::<HashSet<_>>();
    let mut consumed_guard =
        consumed_messages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let consumed = consumed_guard.entry(session_key.clone()).or_default();

    // Codex V2 puts a mailbox delivery immediately after an explicit
    // collaboration result. Account for that delivery together with the newly
    // observed result; otherwise its cumulative copy can later make an
    // unrelated implicit lifecycle result look ambiguous. Require exactly one
    // call and output for the ID: duplicate IDs are malformed and must not
    // consume multiple deliveries. A complete call/output pair remains usable
    // when response-stream processing has not registered the expected event yet.
    for call_id in newly_completed_tool_ids {
        let matching_outputs = input
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.get("type").and_then(serde_json::Value::as_str) == Some("function_call_output")
                    && item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(serde_json::Value::as_str)
                        == Some(call_id)
            })
            .collect::<Vec<_>>();
        if matching_outputs.len() != 1 {
            continue;
        }
        let (output_index, _) = matching_outputs[0];
        let matching_calls = input
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.get("type").and_then(serde_json::Value::as_str) == Some("function_call")
                    && item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(serde_json::Value::as_str)
                        == Some(call_id)
            })
            .collect::<Vec<_>>();
        if matching_calls.len() != 1 || matching_calls[0].0 >= output_index {
            continue;
        }
        let call_name = matching_calls[0].1.get("name").and_then(serde_json::Value::as_str);
        if !matches!(call_name, Some("wait_agent" | "interrupt_agent")) {
            continue;
        }
        let known_tool_matches = expected_tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(call_id)
            .and_then(|event| event.tool_name_str().ok())
            .is_none_or(|expected_name| Some(expected_name) == call_name);
        if !known_tool_matches {
            continue;
        }
        let Some(delivery) = input.get(output_index + 1).filter(|item| {
            item.get("type").and_then(serde_json::Value::as_str) == Some("agent_message")
                && codex_agent_message_is_child_to_parent(item)
        }) else {
            continue;
        };
        consumed.insert(codex_collaboration_message_identity(
            output_index + 1,
            delivery,
        ));
    }

    let unconsumed_messages = parent_messages
        .into_iter()
        .filter(|(index, message)| {
            !consumed.contains(&codex_collaboration_message_identity(*index, message))
        })
        .collect::<Vec<_>>();
    if unconsumed_messages.len() != 1 {
        return;
    }

    let (message_index, message) = unconsumed_messages[0];
    let has_final_answer = json_value_contains_text(message, "Message Type: FINAL_ANSWER");
    let emitted = if has_final_answer {
        let pending_waits = pending_expected_tools(expected_tools, completed_tools, "wait_agent");
        if !pending_waits.is_empty() {
            pending_waits.len() == 1
                && emit_implicit_tool_result(tx, completed_tools, pending_waits[0].clone())
        } else {
            let pending_interrupts =
                pending_expected_tools(expected_tools, completed_tools, "interrupt_agent");
            pending_interrupts.len() == 1
                && emit_implicit_tool_result(tx, completed_tools, pending_interrupts[0].clone())
        }
    } else {
        let pending_interrupts =
            pending_expected_tools(expected_tools, completed_tools, "interrupt_agent");
        pending_interrupts.len() == 1
            && emit_implicit_tool_result(tx, completed_tools, pending_interrupts[0].clone())
    };
    if emitted {
        consumed.insert(codex_collaboration_message_identity(message_index, message));
    }
}

/// Identify one mailbox delivery within a cumulative Responses API history.
///
/// Content alone is insufficient because two distinct deliveries may be byte
/// identical. Codex appends to `input` between turns, so the item index is the
/// stable occurrence discriminator when that cumulative prefix is replayed.
fn codex_collaboration_message_identity(index: usize, message: &serde_json::Value) -> String {
    let serialized = serde_json::to_string(message).unwrap_or_else(|_| format!("{message:#?}"));
    format!("{index}:{serialized}")
}

/// The key a Codex Responses request is attributed to a conversation by:
/// `client_metadata.thread_id`, then `client_metadata.session_id`, then
/// `prompt_cache_key`, else `"legacy-unscoped"`.
///
/// A Codex fork, in-process or not, runs under a thread ID of its own, so this
/// key tells a fork's traffic apart from its parent's even when the two share
/// one app-server process and one credential (`specs/Persistent-Agents.md`,
/// How a fork is made; `e2e_agent_fork_session_identity`).
pub fn codex_request_session_key(request: &serde_json::Value) -> String {
    request
        .get("client_metadata")
        .and_then(|metadata| metadata.get("thread_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|thread_id| !thread_id.is_empty())
        .or_else(|| {
            request
                .get("client_metadata")
                .and_then(|metadata| metadata.get("session_id"))
                .and_then(serde_json::Value::as_str)
                .filter(|session_id| !session_id.is_empty())
        })
        .or_else(|| {
            request
                .get("prompt_cache_key")
                .and_then(serde_json::Value::as_str)
                .filter(|prompt_cache_key| !prompt_cache_key.is_empty())
        })
        .unwrap_or("legacy-unscoped")
        .to_string()
}

fn codex_agent_message_is_child_to_parent(message: &serde_json::Value) -> bool {
    let Some(author) = message.get("author").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(recipient) = message.get("recipient").and_then(serde_json::Value::as_str) else {
        return false;
    };
    codex_role_path_is_descendant(author, recipient)
}

fn codex_agent_message_is_parent_to_child(message: &serde_json::Value) -> bool {
    let Some(author) = message.get("author").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let Some(recipient) = message.get("recipient").and_then(serde_json::Value::as_str) else {
        return false;
    };
    codex_role_path_is_descendant(recipient, author)
}

fn codex_role_path_is_descendant(candidate: &str, ancestor: &str) -> bool {
    candidate
        .strip_prefix(ancestor)
        .is_some_and(|suffix| suffix.starts_with('/') && suffix.len() > 1)
}

fn json_value_contains_text(value: &serde_json::Value, needle: &str) -> bool {
    match value {
        serde_json::Value::String(text) => text.contains(needle),
        serde_json::Value::Array(values) => {
            values.iter().any(|value| json_value_contains_text(value, needle))
        }
        serde_json::Value::Object(object) => {
            object.values().any(|value| json_value_contains_text(value, needle))
        }
        _ => false,
    }
}

fn pending_expected_tools(
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    tool_name: &str,
) -> Vec<ExpectedEventData> {
    let completed = completed_tools
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    expected_tools
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .filter(|event| {
            event.tool_name_str().ok() == Some(tool_name)
                && event.tool_use_id_str().ok().is_some_and(|id| !completed.contains(id))
        })
        .cloned()
        .collect()
}

fn emit_implicit_tool_result(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    event: ExpectedEventData,
) -> bool {
    let Ok(tool_use_id) = event.tool_use_id_str() else {
        return false;
    };
    let is_new_result = completed_tools
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(tool_use_id.to_string());
    if is_new_result {
        let _ = tx.send(ExpectedEventRequest::ToolResult(event));
    }
    is_new_result
}

/// The events of one MITM exchange: the expected tool events of the calls
/// the agent was given, and the `LlmApiCall` of the provider's response.
///
/// `response_body` is the provider's response (its usage and output are what
/// the call capture reports). `delivered_response` is the response as the
/// agent received it when a proxy edit replaced the model's turn (SAC-M16's
/// read injection, `crate::read_injection`), `None` otherwise: the expected
/// tool events are then read from it, because the calls the agent runs are
/// the injected reads, and the model's withheld calls never reach the agent
/// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "The edited
/// response").
#[allow(clippy::too_many_arguments)]
fn emit_mitm_events_with_state(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    consumed_codex_collaboration_messages: &Arc<Mutex<HashMap<String, HashSet<String>>>>,
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
    delivered_response: Option<&[u8]>,
    cost_capture: Option<&CostCapture>,
    exchange_id: Option<&str>,
) {
    let session_id = capture.origin_host.as_str();
    let request_json = serde_json::from_slice::<serde_json::Value>(request_body).ok();
    // The response whose tool calls the agent runs.
    let tool_calls_body = delivered_response.unwrap_or(response_body);

    let cursor_request_id = crate::cursor_proto::parse_bidi_request_id_body(request_body)
        .unwrap_or_else(|| session_id.to_string());
    for (exec_id, event) in
        cursor_expected_events_from_response(tool_calls_body, session_id, &capture.path)
    {
        let cursor_key = cursor_exec_tool_key(&cursor_request_id, exec_id);
        if let Ok(tool_use_id) = event.tool_use_id_str() {
            if let Ok(mut tools) = expected_tools.lock() {
                tools.insert(tool_use_id.to_string(), event.clone());
                tools.insert(cursor_key.clone(), event.clone());
            }
        }
        let _ = tx.send(ExpectedEventRequest::Event(event));
        if completed_tools.lock().ok().is_some_and(|mut tools| tools.remove(&cursor_key)) {
            if let Ok(tools) = expected_tools.lock() {
                if let Some(event) = tools.get(&cursor_key).cloned() {
                    let _ = tx.send(ExpectedEventRequest::ToolResult(event));
                }
            }
        }
    }

    let suppress_expected_events = request_json
        .as_ref()
        .is_some_and(|request| is_grok_responses_session_title_request(request, &capture.path));
    if !suppress_expected_events {
        for event in expected_events_from_response(tool_calls_body, session_id, &capture.path) {
            let result_arrived_first =
                register_expected_tool(expected_tools, completed_tools, &event);
            let _ = tx.send(ExpectedEventRequest::Event(event.clone()));
            if result_arrived_first {
                let _ = tx.send(ExpectedEventRequest::ToolResult(event));
            }
        }
    }

    // Request processing runs before the upstream response is available. A
    // mailbox delivery can therefore arrive in the request that causes the
    // scenario to declare its matching wait/interrupt tool. Re-evaluate the
    // cumulative request after response-side registration so that implicit
    // evidence does not require a later model turn to be replayed.
    if let Some(request) = request_json.as_ref() {
        emit_codex_implicit_collaboration_result_with_explicit_results(
            tx,
            expected_tools,
            completed_tools,
            consumed_codex_collaboration_messages,
            &capture.path,
            request,
            &[],
        );
    }

    if should_emit_llm_api_call(capture, request_body) {
        let mut call = llm_api_call_data_with(capture, request_body, response_body, cost_capture);
        // HD-AREQ5: link the AHR `LlmRequest` to the captured exchange.
        call.exchange_id = exchange_id.map(|id| id.as_bytes().to_vec()).unwrap_or_default();
        let _ = tx.send(ExpectedEventRequest::LlmApiCall(call));
    }
}

#[cfg(test)]
fn emit_mitm_events(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
) {
    let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
    emit_mitm_events_with_state(
        tx,
        expected_tools,
        completed_tools,
        &consumed_messages,
        capture,
        request_body,
        response_body,
        None,
        None,
        None,
    );
}

fn is_grok_responses_session_title_request(request: &serde_json::Value, path: &str) -> bool {
    if !path.contains("/responses") {
        return false;
    }

    let Some(model) = request.get("model").and_then(|value| value.as_str()) else {
        return false;
    };
    if !model.to_ascii_lowercase().contains("grok") {
        return false;
    }

    let Some(tool_choice) = request.get("tool_choice").and_then(|value| value.as_object()) else {
        return false;
    };
    if tool_choice.get("type").and_then(|value| value.as_str()) != Some("function")
        || tool_choice.get("name").and_then(|value| value.as_str()) != Some("session_title")
    {
        return false;
    }

    request.get("tools").and_then(|value| value.as_array()).is_some_and(|tools| {
        tools.iter().any(|tool| {
            tool.get("type").and_then(|value| value.as_str()) == Some("function")
                && tool.get("name").and_then(|value| value.as_str()) == Some("session_title")
        })
    })
}

fn cursor_exec_tool_key(request_id: &str, exec_id: u32) -> String {
    format!("cursor-exec:{request_id}:{exec_id}")
}

fn should_emit_llm_api_call(capture: &MitmCapture, request_body: &[u8]) -> bool {
    let path = capture.path.split('?').next().unwrap_or(&capture.path);
    if !normalize_host(&capture.origin_host).contains("cursor") {
        return true;
    }

    if path.contains("BidiAppend") {
        return matches!(
            crate::cursor_proto::parse_bidi_append_request_body(request_body),
            Ok(crate::cursor_proto::ParsedBidiAppend {
                message: crate::cursor_proto::CursorClientMessage::RunRequest { prompt: Some(prompt) },
                ..
            }) if !prompt.trim().is_empty()
        );
    }

    path.contains("RunSSE")
        || path.ends_with("/agent.v1.AgentService/Run")
        || path.contains("StreamChat")
}

fn cursor_message_count_from_request(capture: &MitmCapture, request_body: &[u8]) -> Option<u32> {
    let path = capture.path.split('?').next().unwrap_or(&capture.path);
    if !normalize_host(&capture.origin_host).contains("cursor") {
        return None;
    }

    if path.contains("BidiAppend") {
        return match crate::cursor_proto::parse_bidi_append_request_body(request_body).ok()?.message
        {
            crate::cursor_proto::CursorClientMessage::RunRequest {
                prompt: Some(prompt),
            } if !prompt.trim().is_empty() => Some(1),
            _ => None,
        };
    }

    if path.contains("RunSSE") || path.ends_with("/agent.v1.AgentService/Run") {
        return Some(1);
    }

    None
}

fn cursor_estimated_token_counts(
    capture: &MitmCapture,
    request_body: &[u8],
    response_body: &[u8],
) -> Option<(u64, u64)> {
    let path = capture.path.split('?').next().unwrap_or(&capture.path);
    if !normalize_host(&capture.origin_host).contains("cursor") {
        return None;
    }

    let input_bytes = if path.contains("BidiAppend") {
        match crate::cursor_proto::parse_bidi_append_request_body(request_body).ok()?.message {
            crate::cursor_proto::CursorClientMessage::RunRequest {
                prompt: Some(prompt),
            } => prompt.len() as u64,
            _ => 0,
        }
    } else {
        0
    };
    let output_bytes = if path.contains("RunSSE") || path.ends_with("/agent.v1.AgentService/Run") {
        response_body.len() as u64
    } else {
        0
    };
    let input_tokens = estimate_tokens_from_bytes(input_bytes);
    let output_tokens = estimate_tokens_from_bytes(output_bytes);
    (input_tokens > 0 || output_tokens > 0).then_some((input_tokens, output_tokens))
}

fn estimate_tokens_from_bytes(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(4).max(1)
    }
}

fn emit_cursor_tool_results(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    expected_tools: &Arc<Mutex<HashMap<String, ExpectedEventData>>>,
    completed_tools: &Arc<Mutex<HashSet<String>>>,
    path: &str,
    request_body: &[u8],
) {
    if !path.contains("BidiAppend") {
        return;
    }
    let Ok(parsed) = crate::cursor_proto::parse_bidi_append_request_body(request_body) else {
        return;
    };
    let crate::cursor_proto::CursorClientMessage::WriteResult(result) = parsed.message else {
        return;
    };
    if !result.status.is_success() {
        return;
    }
    let cursor_key = cursor_exec_tool_key(&parsed.request_id, result.exec_id);
    let event = expected_tools.lock().ok().and_then(|tools| tools.get(&cursor_key).cloned());
    if let Some(event) = event {
        let _ = tx.send(ExpectedEventRequest::ToolResult(event));
    } else if let Ok(mut tools) = completed_tools.lock() {
        tools.insert(cursor_key);
    }
}

fn cursor_expected_events_from_response(
    response_body: &[u8],
    session_id: &str,
    path: &str,
) -> Vec<(u32, ExpectedEventData)> {
    if !path.contains("RunSSE") && !path.ends_with("/agent.v1.AgentService/Run") {
        return Vec::new();
    }

    crate::cursor_proto::parse_agent_write_commands_from_connect_body(response_body)
        .into_iter()
        .enumerate()
        .map(|(index, command)| {
            let event = ah_core::expected_events::ExpectedEvent::new(
                command.tool_call_id.clone(),
                index,
                command.tool_name.clone(),
                command.expected_args.clone(),
                ah_core::expected_events::ApiFormat::Cursor,
            );
            (
                command.exec_id,
                ExpectedEventData::from_expected_event(&event, session_id),
            )
        })
        .collect()
}

fn expected_events_from_response(
    response_body: &[u8],
    session_id: &str,
    path: &str,
) -> Vec<ExpectedEventData> {
    if let Ok(response_json) = serde_json::from_slice::<serde_json::Value>(response_body) {
        return expected_events_from_json(&response_json, session_id, path, 0);
    }

    let Some(text) = std::str::from_utf8(response_body).ok() else {
        return Vec::new();
    };
    let mut events = Vec::new();
    for line in text.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(event_json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };
        let starting_index = events.len();
        events.extend(expected_events_from_json(
            &event_json,
            session_id,
            path,
            starting_index,
        ));
    }

    // Codex dispatches a Responses function call once its streamed argument
    // deltas form valid JSON; it does not have to wait for the optional
    // response.output_item.done trailer. Reconstruct those calls so a client
    // reset at that legitimate dispatch point still produces expected-event
    // evidence for the recorder's later ToolResult correlation.
    //
    // A steered turn resets even earlier, right after `output_item.added`,
    // leaving only the announced identity. Record that too: the model still
    // requested the tool. Complete reconstructions above win on ID conflicts
    // so args-bearing evidence is never displaced by identity-only evidence.
    if path.contains("/responses") {
        let mut seen_tool_use_ids = events
            .iter()
            .filter_map(|event| event.tool_use_id_str().ok().map(ToOwned::to_owned))
            .collect::<HashSet<_>>();
        for call in complete_responses_sse_tool_calls(text) {
            if !seen_tool_use_ids.insert(call.id.clone()) {
                continue;
            }
            let event = ah_core::expected_events::ExpectedEvent::new(
                call.id,
                events.len(),
                call.name,
                call.args,
                ah_core::expected_events::ApiFormat::OpenAi,
            );
            events.push(ExpectedEventData::from_expected_event(&event, session_id));
        }
        for (id, name) in observed_responses_tool_call_identities(text) {
            if !seen_tool_use_ids.insert(id.clone()) {
                continue;
            }
            let event = ah_core::expected_events::ExpectedEvent::new(
                id,
                events.len(),
                name,
                serde_json::Value::Null,
                ah_core::expected_events::ApiFormat::OpenAi,
            );
            events.push(ExpectedEventData::from_expected_event(&event, session_id));
        }
    }
    events
}

struct CompleteResponsesToolCall {
    id: String,
    name: String,
    args: serde_json::Value,
}

#[derive(Default)]
struct PendingResponsesToolCall {
    item_id: String,
    call_id: String,
    name: String,
    arguments: String,
}

fn complete_responses_sse_tool_calls(
    text: &str,
) -> impl Iterator<Item = CompleteResponsesToolCall> {
    let mut pending = Vec::<PendingResponsesToolCall>::new();

    for line in text.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        match event.get("type").and_then(serde_json::Value::as_str) {
            Some("response.output_item.added") => {
                let Some(item) = event.get("item") else {
                    continue;
                };
                if !matches!(
                    item.get("type").and_then(serde_json::Value::as_str),
                    Some("function_call" | "custom_tool_call")
                ) {
                    continue;
                }
                let item_id = item
                    .get("id")
                    .or_else(|| item.get("call_id"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if item_id.is_empty() {
                    continue;
                }
                let call = pending_responses_tool_call(&mut pending, item_id);
                call.call_id = item
                    .get("call_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(item_id)
                    .to_string();
                call.name = item
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                call.arguments.push_str(
                    item.get("arguments")
                        .or_else(|| item.get("input"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default(),
                );
            }
            Some("response.function_call_arguments.delta") => {
                let item_id = event
                    .get("item_id")
                    .or_else(|| event.get("call_id"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let delta =
                    event.get("delta").and_then(serde_json::Value::as_str).unwrap_or_default();
                if !item_id.is_empty() && !delta.is_empty() {
                    pending_responses_tool_call(&mut pending, item_id).arguments.push_str(delta);
                }
            }
            Some("response.function_call_arguments.done") => {
                let item_id = event
                    .get("item_id")
                    .or_else(|| event.get("call_id"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let arguments =
                    event.get("arguments").and_then(serde_json::Value::as_str).unwrap_or_default();
                if !item_id.is_empty() && !arguments.is_empty() {
                    pending_responses_tool_call(&mut pending, item_id).arguments =
                        arguments.to_string();
                }
            }
            _ => {}
        }
    }

    pending.into_iter().filter_map(|call| {
        if call.name.is_empty() || call.arguments.is_empty() {
            return None;
        }
        let args = serde_json::from_str(&call.arguments).ok()?;
        Some(CompleteResponsesToolCall {
            id: if call.call_id.is_empty() {
                call.item_id
            } else {
                call.call_id
            },
            name: call.name,
            args,
        })
    })
}

fn pending_responses_tool_call<'a>(
    pending: &'a mut Vec<PendingResponsesToolCall>,
    item_id: &str,
) -> &'a mut PendingResponsesToolCall {
    if let Some(index) = pending.iter().position(|call| call.item_id == item_id) {
        return &mut pending[index];
    }
    pending.push(PendingResponsesToolCall {
        item_id: item_id.to_string(),
        ..Default::default()
    });
    pending.last_mut().expect("pushed pending Responses tool call")
}

/// Identities (`call_id`, tool name) of Responses tool calls announced by
/// `response.output_item.added`, whether or not their argument deltas and
/// trailers arrived.
///
/// A steered client (Codex aborting a turn to incorporate a just-delivered
/// mailbox message) resets the stream mid-item: the model DID request the
/// tool, but the remaining SSE never flows. The identity alone is sufficient
/// expected-event evidence — the tool name decides snapshot semantics, and
/// collaboration tools correlate their result implicitly — so the MITM must
/// not require complete arguments before recording the request.
fn observed_responses_tool_call_identities(text: &str) -> Vec<(String, String)> {
    let mut identities = Vec::new();
    for line in text.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };
        if event.get("type").and_then(serde_json::Value::as_str)
            != Some("response.output_item.added")
        {
            continue;
        }
        let Some(item) = event.get("item") else {
            continue;
        };
        if !matches!(
            item.get("type").and_then(serde_json::Value::as_str),
            Some("function_call" | "custom_tool_call")
        ) {
            continue;
        }
        let Some(name) = item.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        identities.push((id.to_string(), name.to_string()));
    }
    identities
}

fn expected_events_from_json(
    payload: &serde_json::Value,
    session_id: &str,
    path: &str,
    starting_index: usize,
) -> Vec<ExpectedEventData> {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    // Cloud Code wraps Gemini's native response in a top-level `response`
    // object. Keep protocol-specific unwrapping here so OpenAI response-event
    // envelopes retain their existing interpretation.
    let payload = if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
        payload.get("response").filter(|value| value.is_object()).unwrap_or(payload)
    } else {
        payload
    };

    let mut events = Vec::new();

    if let Some(content) = payload.get("content").and_then(|content| content.as_array()) {
        for block in content {
            if block.get("type").and_then(|value| value.as_str()) != Some("tool_use") {
                continue;
            }
            let id = block
                .get("id")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown")
                .to_string();
            let name = block
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or("unknown")
                .to_string();
            let args = block.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
            let event = ExpectedEvent::new(
                id,
                starting_index + events.len(),
                name,
                args,
                ApiFormat::Anthropic,
            );
            events.push(ExpectedEventData::from_expected_event(&event, session_id));
        }
    }

    if payload.get("type").and_then(|value| value.as_str()) == Some("content_block_start") {
        if let Some(block) = payload.get("content_block") {
            if block.get("type").and_then(|value| value.as_str()) == Some("tool_use") {
                let id = block
                    .get("id")
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let name = block
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let args = block.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
                let event = ExpectedEvent::new(
                    id,
                    starting_index + events.len(),
                    name,
                    args,
                    ApiFormat::Anthropic,
                );
                events.push(ExpectedEventData::from_expected_event(&event, session_id));
            }
        }
    }

    if let Some(choices) = payload.get("choices").and_then(|choices| choices.as_array()) {
        for choice in choices {
            let Some(message) = choice.get("message").or_else(|| choice.get("delta")) else {
                continue;
            };
            let Some(tool_calls) = message.get("tool_calls").and_then(|calls| calls.as_array())
            else {
                continue;
            };
            for tool_call in tool_calls {
                let id = tool_call
                    .get("id")
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let function = tool_call.get("function");
                let name = function
                    .and_then(|value| value.get("name"))
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let args = function
                    .and_then(|value| value.get("arguments"))
                    .and_then(|value| value.as_str())
                    .and_then(|arguments| serde_json::from_str(arguments).ok())
                    .unwrap_or_else(|| serde_json::json!({}));
                let event = ExpectedEvent::new(
                    id,
                    starting_index + events.len(),
                    name,
                    args,
                    ApiFormat::OpenAi,
                );
                events.push(ExpectedEventData::from_expected_event(&event, session_id));
            }
        }
    }

    if let Some(output) = payload.get("output").and_then(|output| output.as_array()) {
        for item in output {
            let item_type = item.get("type").and_then(|value| value.as_str());
            if matches!(item_type, Some("function_call" | "custom_tool_call")) {
                let id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let args = item
                    .get("arguments")
                    .or_else(|| item.get("input"))
                    .and_then(|value| value.as_str())
                    .and_then(|arguments| serde_json::from_str(arguments).ok())
                    .unwrap_or_else(|| serde_json::json!({}));
                let event = ExpectedEvent::new(
                    id,
                    starting_index + events.len(),
                    name,
                    args,
                    ApiFormat::OpenAi,
                );
                events.push(ExpectedEventData::from_expected_event(&event, session_id));
            }

            if item_type == Some("message") {
                if let Some(content) = item.get("content").and_then(|content| content.as_array()) {
                    for block in content {
                        if block.get("type").and_then(|value| value.as_str()) != Some("tool_use") {
                            continue;
                        }
                        let id = block
                            .get("id")
                            .and_then(|value| value.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|value| value.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let args =
                            block.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
                        let event = ExpectedEvent::new(
                            id,
                            starting_index + events.len(),
                            name,
                            args,
                            ApiFormat::OpenAi,
                        );
                        events.push(ExpectedEventData::from_expected_event(&event, session_id));
                    }
                }
            }
        }
    }

    if payload.get("type").and_then(|value| value.as_str()) == Some("response.output_item.done") {
        if let Some(item) = payload.get("item") {
            let item_type = item.get("type").and_then(|value| value.as_str());
            if matches!(item_type, Some("function_call" | "custom_tool_call")) {
                let id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let name = item
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let args = item
                    .get("arguments")
                    .or_else(|| item.get("input"))
                    .and_then(|value| value.as_str())
                    .and_then(|arguments| serde_json::from_str(arguments).ok())
                    .unwrap_or_else(|| serde_json::json!({}));
                let event = ExpectedEvent::new(
                    id,
                    starting_index + events.len(),
                    name,
                    args,
                    ApiFormat::OpenAi,
                );
                events.push(ExpectedEventData::from_expected_event(&event, session_id));
            }
        }
    }

    if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
        if let Some(candidates) = payload.get("candidates").and_then(|value| value.as_array()) {
            for candidate in candidates {
                let Some(parts) = candidate
                    .get("content")
                    .and_then(|content| content.get("parts"))
                    .and_then(|parts| parts.as_array())
                else {
                    continue;
                };
                for part in parts {
                    let Some(function_call) = part.get("functionCall") else {
                        continue;
                    };
                    let name = function_call
                        .get("name")
                        .and_then(|value| value.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let id = function_call
                        .get("id")
                        .and_then(|value| value.as_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| {
                            format!("gemini-call-{}", starting_index + events.len())
                        });
                    let args =
                        function_call.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
                    let event = ExpectedEvent::new(
                        id,
                        starting_index + events.len(),
                        name,
                        args,
                        ApiFormat::Gemini,
                    );
                    events.push(ExpectedEventData::from_expected_event(&event, session_id));
                }
            }
        }
    }

    events
}

fn tool_result_ids_from_request(request: &serde_json::Value, path: &str) -> Vec<String> {
    let mut ids = Vec::new();

    if let Some(messages) = request.get("messages").and_then(|messages| messages.as_array()) {
        for message in messages {
            if let Some(content) = message.get("content").and_then(|content| content.as_array()) {
                for block in content {
                    if block.get("type").and_then(|value| value.as_str()) != Some("tool_result") {
                        continue;
                    }
                    let Some(tool_use_id) =
                        block.get("tool_use_id").and_then(|value| value.as_str())
                    else {
                        continue;
                    };
                    ids.push(tool_use_id.to_string());
                }
            }

            if message.get("role").and_then(|value| value.as_str()) == Some("tool") {
                let Some(tool_call_id) =
                    message.get("tool_call_id").and_then(|value| value.as_str())
                else {
                    continue;
                };
                ids.push(tool_call_id.to_string());
            }
        }
    }

    if path.contains("/responses") {
        if let Some(input) = request.get("input").and_then(|input| input.as_array()) {
            for item in input {
                let item_type = item.get("type").and_then(|value| value.as_str());
                // `function_call_output` and `custom_tool_call_output` are the
                // standard OpenAI Responses API output types. Codex 0.118+
                // additionally uses `local_shell_call_output` for its
                // built-in shell tool (exec_command) — without this branch
                // the proxy would miss every shell tool boundary and AHR
                // event fusion would emit fewer snapshots than the scenario
                // expects.
                if !matches!(
                    item_type,
                    Some(
                        "function_call_output"
                            | "custom_tool_call_output"
                            | "local_shell_call_output"
                    )
                ) {
                    continue;
                }
                let Some(call_id) =
                    item.get("call_id").or_else(|| item.get("id")).and_then(|value| value.as_str())
                else {
                    continue;
                };
                ids.push(call_id.to_string());
            }
        }
    }

    if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
        if let Some(contents) = request.get("contents").and_then(|value| value.as_array()) {
            for content in contents {
                let Some(parts) = content.get("parts").and_then(|value| value.as_array()) else {
                    continue;
                };
                for part in parts {
                    let Some(function_response) = part.get("functionResponse") else {
                        continue;
                    };
                    if let Some(id) = function_response.get("id").and_then(|value| value.as_str()) {
                        ids.push(id.to_string());
                    }
                }
            }
        }
    }

    ids
}

fn response_has_tool_calls(response: &serde_json::Value, path: &str) -> bool {
    !expected_events_from_json(response, "session", path, 0).is_empty()
}

fn stream_response_has_tool_calls(response_body: &[u8], path: &str) -> bool {
    let Some(text) = std::str::from_utf8(response_body).ok() else {
        return false;
    };
    text.lines().any(|line| {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            return false;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return false;
        }
        serde_json::from_str::<serde_json::Value>(data)
            .ok()
            .is_some_and(|event| response_has_tool_calls(&event, path))
    })
}

/// The response as one JSON document, for tool-call extraction. A streamed
/// response is not one document; its tool calls are read event by event
/// (`stream_response_has_tool_calls`) and its usage by `ah_llm_cost::response_usage`.
fn parsed_response_json(response_body: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_slice(response_body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::secret_shielding::SecretShieldMode;
    use std::io::Write;
    use std::time::SystemTime;
    use x509_parser::extensions::ParsedExtension;

    /// A usage body is read only from a summary that is the whole body. An
    /// overflowed summary whose length happens to equal the body's (the tail
    /// window's first line ends at its second byte, so `finish` drops two
    /// bytes and adds the two-byte marker) is not the body.
    /// LRC-AREQ2 "Spending rate": the summary stamps when the first chunk
    /// carrying a usage object streamed through (Anthropic `message_start`),
    /// even with the key split across two chunks, and not before: OpenAI's
    /// `response.created` (`"usage":null`) is no usage.
    #[test]
    fn the_response_summary_stamps_the_first_usage_event() {
        let mut summary = ResponseSummary::default();
        summary.append(b"event: response.created\ndata: {\"response\":{\"usage\":null}}\n\n");
        assert_eq!(summary.first_usage_at_ns(), 0, "a null usage is no usage");
        summary.append(b"event: message_start\ndata: {\"message\":{\"usa");
        assert_eq!(summary.first_usage_at_ns(), 0);
        let before = now_unix_nanos();
        summary.append(b"ge\":{\"input_tokens\":3}}}\n\n");
        let stamped = summary.first_usage_at_ns();
        assert!(
            stamped >= before && stamped <= now_unix_nanos(),
            "{stamped}"
        );
        // Later usage (the `message_delta`) keeps the first time.
        summary.append(b"data: {\"usage\":{\"output_tokens\":9}}\n\n");
        assert_eq!(summary.first_usage_at_ns(), stamped);
        let mut gemini = ResponseSummary::default();
        gemini.append(b"data: {\"usageMetadata\": {\"promptTokenCount\": 4}}\n");
        assert!(gemini.first_usage_at_ns() > 0);
    }

    #[test]
    fn an_overflowed_response_summary_is_never_a_whole_usage_body() {
        let mut body = vec![b' '; RESPONSE_SUMMARY_BYTES];
        body.extend_from_slice(b"7\n  \"used_percent\": 1}");
        let mut summary = ResponseSummary::default();
        summary.append(&body);
        let summary = summary.finish();
        assert_eq!(summary.len(), body.len(), "the colliding length");
        assert_ne!(summary, body);
        assert!(!summary_is_whole_body(body.len(), &summary));

        let small = br#"{"plan_type": "plus"}"#;
        let mut whole = ResponseSummary::default();
        whole.append(small);
        assert!(summary_is_whole_body(small.len(), &whole.finish()));
        assert!(!summary_is_whole_body(small.len() + 1, small));
    }

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push("llm_api_proxy_mitm_logs");
            std::fs::create_dir_all(&path).expect("create MITM test log directory");

            let timestamp = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("valid system time");
            path.push(format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            ));
            let mut file = std::fs::File::create(&path).expect("create MITM test log");
            writeln!(file, "test={test_name}\nlog={}", path.display())
                .expect("initialize MITM test log");
            file.flush().expect("flush initialized MITM test log");
            Self { file, path }
        }

        fn record(&mut self, label: &str, value: &impl std::fmt::Debug) {
            writeln!(self.file, "{label}: {value:#?}").expect("write MITM test log");
            self.file.flush().expect("flush MITM test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size =
                    std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    fn plain_route(upstream: &str) -> MitmRoute {
        MitmRoute {
            upstream_base_url: upstream.to_string(),
            custom_backend_base_url: None,
        }
    }

    /// A route may name a port (an endpoint of a launch's own, HL24): a
    /// request to that host and port takes it, and any other port of the
    /// host falls back to the route keyed by the host alone.
    #[test]
    fn a_route_with_a_port_is_taken_before_the_hosts_own_route() {
        let routes = HashMap::from([
            (
                route_key("127.0.0.1:8080"),
                plain_route("http://127.0.0.1:8080"),
            ),
            (
                route_key("127.0.0.1"),
                plain_route("https://api.anthropic.com"),
            ),
            (route_key("[::1]:9000"), plain_route("http://[::1]:9000")),
            (
                route_key("Inference.Test.:8443"),
                plain_route("https://inference.test:8443"),
            ),
        ]);
        let upstream = |host: &str, port: Option<u16>| {
            lookup_route(&routes, host, port).map(|route| route.upstream_base_url.as_str())
        };
        assert_eq!(
            upstream("127.0.0.1", Some(8080)),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            upstream("127.0.0.1", Some(9000)),
            Some("https://api.anthropic.com")
        );
        assert_eq!(
            upstream("127.0.0.1", None),
            Some("https://api.anthropic.com")
        );
        assert_eq!(upstream("::1", Some(9000)), Some("http://[::1]:9000"));
        assert_eq!(
            upstream("inference.test", Some(8443)),
            Some("https://inference.test:8443")
        );
        assert_eq!(upstream("inference.test", Some(443)), None);
        assert_eq!(upstream("inference.test", None), None);
        assert!(route_host_is_routed(&routes, "inference.test"));
        assert!(!route_host_is_routed(&routes, "other.test"));
        assert_eq!(
            authority_host_and_port("127.0.0.1:8080"),
            ("127.0.0.1".into(), Some(8080))
        );
        assert_eq!(
            authority_host_and_port("[::1]:9000"),
            ("::1".into(), Some(9000))
        );
        assert_eq!(
            authority_host_and_port("Example.COM"),
            ("example.com".into(), None)
        );
    }

    /// A `CONNECT` to the host and port of a route with a port is
    /// intercepted; the same host on another port is tunnelled.
    #[test]
    fn connect_to_a_routes_host_and_port_is_intercepted() {
        let routes = HashMap::from([(
            route_key("inference.test:8443"),
            plain_route("https://inference.test:8443"),
        )]);
        let decide = |target| decide_connect(&routes, target, ConnectPolicy::TunnelUnrouted);
        assert_eq!(
            decide("inference.test:8443").unwrap(),
            ConnectDecision::Intercept
        );
        assert_eq!(
            decide("inference.test:443").unwrap(),
            ConnectDecision::Tunnel
        );
    }

    /// A one-request HTTP/1.1 server on loopback: it answers `reply` and
    /// hands back the request bytes it read.
    async fn one_request_server(
        reply: &'static str,
    ) -> (SocketAddr, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind server");
        let addr = listener.local_addr().expect("server address");
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let read = stream.read(&mut chunk).await.expect("read request");
                seen.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&seen).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if seen.len() >= end + 4 + length {
                        break;
                    }
                }
                if read == 0 {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            stream.write_all(response.as_bytes()).await.expect("write response");
            stream.shutdown().await.ok();
            seen
        });
        (addr, task)
    }

    /// A capture listener with `routes` on loopback, and its capture feed.
    async fn plain_http_capture_listener(
        routes: HashMap<String, MitmRoute>,
        temp: &Path,
    ) -> (
        SocketAddr,
        broadcast::Receiver<MitmCapture>,
        tokio::task::JoinHandle<Result<()>>,
    ) {
        let ca = generate_ca("plain-http-test-ca").expect("generate ca");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, temp).expect("write ca");
        let (capture_tx, capture_rx) = broadcast::channel(16);
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
            ca_cert_path,
            ca_key_path,
            routes,
            upstream_ca_cert_path: None,
            enable_http2: false,
            capture_tx: Some(capture_tx),
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: CaptureAttribution::default(),
            account_cache: AccountCacheCapture::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .expect("bind mitm");
        let addr = mitm.local_addr().expect("mitm addr");
        (addr, capture_rx, tokio::spawn(mitm.run()))
    }

    /// Send `request` to `listener` on a fresh connection and read the whole
    /// answer.
    async fn send_plain(listener: SocketAddr, request: String) -> String {
        let mut stream = TcpStream::connect(listener).await.expect("connect listener");
        stream.write_all(request.as_bytes()).await.expect("write request");
        let mut answer = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_to_end(&mut answer),
        )
        .await
        .expect("answer timed out")
        .expect("read answer");
        String::from_utf8_lossy(&answer).to_string()
    }

    /// A plain-HTTP endpoint of a launch's own (LRC § "A launch with its own
    /// endpoint is captured": "A plain-HTTP endpoint, such as a local
    /// backend, is proxied the same way"): a request for its host and port
    /// reaches the listener either as an environment proxy's absolute-form
    /// request or as a redirected connection's origin-form one, is forwarded
    /// to the endpoint and is captured.
    #[tokio::test]
    async fn a_plain_http_request_for_a_routed_endpoint_is_forwarded_and_captured() {
        let temp = tempfile::tempdir().expect("tempdir");
        let body = r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;
        for absolute_form in [true, false] {
            let (endpoint, endpoint_task) = one_request_server(r#"{"id":"chatcmpl-1"}"#).await;
            let routes = HashMap::from([(
                route_key(&endpoint.to_string()),
                plain_route(&format!("http://{endpoint}")),
            )]);
            let (listener, mut captures, mitm_task) =
                plain_http_capture_listener(routes, temp.path()).await;
            let target = if absolute_form {
                format!("http://{endpoint}/v1/chat/completions")
            } else {
                "/v1/chat/completions".to_string()
            };
            let answer = send_plain(
                listener,
                format!(
                    "POST {target} HTTP/1.1\r\nhost: {endpoint}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                ),
            )
            .await;
            assert!(
                answer.starts_with("HTTP/1.1 200"),
                "absolute_form={absolute_form}: {answer}"
            );
            // The listener re-frames the endpoint's answer (chunked here), so the
            // body is somewhere after the head, not necessarily at the end.
            assert!(answer.contains(r#"{"id":"chatcmpl-1"}"#), "{answer}");
            let seen = String::from_utf8(endpoint_task.await.expect("endpoint task")).unwrap();
            assert!(
                seen.starts_with("POST /v1/chat/completions HTTP/1.1"),
                "{seen}"
            );
            assert!(seen.ends_with(body), "{seen}");
            let capture = tokio::time::timeout(std::time::Duration::from_secs(5), captures.recv())
                .await
                .expect("capture timed out")
                .expect("capture");
            assert_eq!(capture.path, "/v1/chat/completions");
            assert_eq!(capture.status, 200);
            mitm_task.abort();
        }
    }

    /// A plain-HTTP request for a host and port that no plain-HTTP route
    /// names is relayed to it unchanged and not captured, as an unrouted
    /// `CONNECT` is tunnelled: an environment proxy set for a plain endpoint
    /// carries the agent's other plain-HTTP traffic too. A route whose
    /// upstream is HTTPS (a provider's production host) does not take a
    /// plain request: it is never upgraded to the provider.
    #[tokio::test]
    async fn a_plain_http_request_for_an_unrouted_host_is_relayed_unchanged() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (other, other_task) = one_request_server("other").await;
        let routes = HashMap::from([(
            route_key("127.0.0.1"),
            plain_route("https://unused.invalid"),
        )]);
        let (listener, mut captures, mitm_task) =
            plain_http_capture_listener(routes, temp.path()).await;
        let request = format!("GET http://{other}/status HTTP/1.1\r\nhost: {other}\r\n\r\n");
        let answer = send_plain(listener, request.clone()).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.ends_with("other"), "{answer}");
        let seen = String::from_utf8(other_task.await.expect("other task")).unwrap();
        assert_eq!(seen, request);
        assert!(
            captures.try_recv().is_err(),
            "an unrouted request is not captured"
        );
        mitm_task.abort();
    }

    #[tokio::test]
    async fn unconfigured_connect_target_is_relayed_as_an_opaque_tunnel() {
        let mut log = TestLog::new("unconfigured_connect_opaque_tunnel");
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
        let upstream_addr = upstream_listener.local_addr().expect("upstream address");
        log.record("upstream_addr", &upstream_addr);

        let upstream_task = tokio::spawn(async move {
            let (mut stream, _) = upstream_listener.accept().await.expect("accept upstream");
            let mut request = [0_u8; 4];
            stream.read_exact(&mut request).await.expect("read tunneled request");
            assert_eq!(&request, b"ping");
            stream.write_all(b"pong").await.expect("write tunneled response");
        });

        let (mut client, server) = tokio::io::duplex(1024);
        let tunnel_task = tokio::spawn(async move {
            tunnel_unconfigured_connect(server, &upstream_addr.to_string()).await
        });

        const CONNECTED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";
        let mut response = vec![0_u8; CONNECTED.len()];
        client.read_exact(&mut response).await.expect("read CONNECT response");
        assert_eq!(response, CONNECTED);
        client.write_all(b"ping").await.expect("write through tunnel");
        let mut reply = [0_u8; 4];
        client.read_exact(&mut reply).await.expect("read through tunnel");
        assert_eq!(&reply, b"pong");
        client.shutdown().await.expect("close tunnel client");

        tokio::time::timeout(std::time::Duration::from_secs(2), upstream_task)
            .await
            .expect("upstream task timed out")
            .expect("upstream task panicked");
        tokio::time::timeout(std::time::Duration::from_secs(2), tunnel_task)
            .await
            .expect("tunnel task timed out")
            .expect("tunnel task panicked")
            .expect("tunnel failed");
        log.record("reply", &reply);
    }

    /// Regression: an H2 request body larger than the 64 KiB initial
    /// flow-control window must be forwarded, not stall forever.
    ///
    /// h2 leaves window management to the application: DATA received on a
    /// stream consumes the stream and connection windows and WINDOW_UPDATEs
    /// go out only for explicitly released capacity (RFC 9113 §6.9). The
    /// MITM used to read request bodies without ever releasing, so the
    /// first body over 64 KiB (a large accumulated codex turn) wedged with
    /// the client awaiting window updates and the server awaiting body
    /// bytes — both sides idle, no error, no timeout. Without the release
    /// below, the client send pends forever and the timeout trips.
    #[tokio::test]
    async fn h2_request_body_over_initial_window_is_forwarded() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut log = TestLog::new("h2_large_request_body_forwarded");
        const BODY_LEN: usize = 100 * 1024;
        log.record("body_len", &BODY_LEN);

        // Mock backend: reads one full HTTP/1.1 POST body, replies 200.
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
        let backend_addr = backend_listener.local_addr().expect("backend addr");
        let backend_url = format!("http://{backend_addr}");
        let received_len = Arc::new(AtomicUsize::new(0));
        let received_len_task = Arc::clone(&received_len);
        let backend_task = tokio::spawn(async move {
            let (mut stream, _) = backend_listener.accept().await.expect("accept backend");
            let mut head = Vec::new();
            let mut chunk = [0_u8; 4096];
            let body_start = loop {
                let n = stream.read(&mut chunk).await.expect("read backend head");
                assert!(n > 0, "backend EOF inside request head");
                head.extend_from_slice(&chunk[..n]);
                if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head_text = String::from_utf8_lossy(&head[..body_start]);
            let content_length: usize = head_text
                .split("\r\n")
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            let mut body = head[body_start..].to_vec();
            while body.len() < content_length {
                let n = stream.read(&mut chunk).await.expect("read backend body");
                assert!(n > 0, "backend EOF inside request body");
                body.extend_from_slice(&chunk[..n]);
            }
            received_len_task.store(body.len(), Ordering::SeqCst);
            let response_body = br#"{"ok":true}"#;
            let response_head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response_body.len()
            );
            stream.write_all(response_head.as_bytes()).await.expect("write backend head");
            stream.write_all(response_body).await.expect("write backend body");
        });

        let routes = HashMap::from([(
            "example.test".to_string(),
            MitmRoute {
                upstream_base_url: backend_url.clone(),
                custom_backend_base_url: Some(backend_url.clone()),
            },
        )]);
        let context = MitmProxyContext {
            routes: Arc::new(routes),
            http_client: reqwest::Client::new(),
            upstream_ca_cert_path: None,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            expected_tools: Arc::new(Mutex::new(HashMap::new())),
            completed_tools: Arc::new(Mutex::new(HashSet::new())),
            consumed_codex_collaboration_messages: Arc::new(Mutex::new(HashMap::new())),
            allowlist: None,
            plaintext_recorder: None,
            credential_broker: None,
            request_record_tee: None,
            cost_capture: Arc::new(CostCapture::new(CaptureAttribution::default())),
            account_cache: AccountCacheCapture::default(),
            monitor_bootstrap: None,
            manager_feed: None,
            prefix_normalization: None,
            pin_upstream_origin: false,
            tunnel_host: None,
            spend_gate: None,
            notification_injector: None,
            question_rewriter: None,
            recorded_notes: None,
            upstream_hooks: None,
            collection_mode: None,
            overload_policy: crate::overload::OverloadPolicy::default(),
            overload_sequences: crate::overload_sequence::OverloadHoldSequences::default(),
            agent_overload_timing: None,
            monitors: crate::traffic_capture::ExchangeMonitors::default(),
            context_holder: None,
            agent_config_delivery: None,
        };

        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server_task = tokio::spawn(async move {
            let mut server_io = server_io;
            handle_h2_connection(&mut server_io, context).await
        });

        let body = vec![b'x'; BODY_LEN];
        let exchange = async move {
            let (mut send_request, connection) =
                h2::client::handshake(client_io).await.expect("h2 client handshake");
            tokio::spawn(async move {
                let _ = connection.await;
            });
            let request = http::Request::builder()
                .method("POST")
                .uri("https://example.test/v1/responses")
                .header("content-type", "application/json")
                .body(())
                .expect("build h2 request");
            let (response_future, mut send_stream) =
                send_request.send_request(request, false).expect("h2 send request head");
            // Queues past the 64 KiB window; the connection driver paces the
            // flush on WINDOW_UPDATEs the server must emit as it consumes.
            send_stream
                .send_data(bytes::Bytes::from(body), true)
                .expect("h2 send request body");
            let response = response_future.await.expect("h2 response head");
            assert_eq!(response.status(), http::StatusCode::OK);
            let mut response_body = response.into_body();
            let mut received = Vec::new();
            while let Some(chunk) = response_body.data().await {
                let chunk = chunk.expect("h2 read response body");
                received.extend_from_slice(&chunk);
            }
            Result::<_, anyhow::Error>::Ok(received)
        };
        let received = tokio::time::timeout(std::time::Duration::from_secs(15), exchange)
            .await
            .expect("h2 100 KiB exchange timed out: flow-control window never replenished")
            .expect("h2 exchange failed");
        assert_eq!(received, br#"{"ok":true}"#.as_slice());
        log.record("response_body_len", &received.len());

        tokio::time::timeout(std::time::Duration::from_secs(5), backend_task)
            .await
            .expect("backend task timed out")
            .expect("backend task panicked");
        assert_eq!(
            received_len.load(Ordering::SeqCst),
            BODY_LEN,
            "backend must receive the full 100 KiB body"
        );
        log.record("backend_received_len", &received_len.load(Ordering::SeqCst));

        tokio::time::timeout(std::time::Duration::from_secs(5), server_task)
            .await
            .expect("server task timed out")
            .expect("server task panicked")
            .expect("h2 server failed");
    }

    /// SSE prefix of a steered Responses turn: a completed assistant message
    /// followed by a tool-call `output_item.added` whose argument trailers
    /// never arrive because the client reset the stream. Shape mirrors the
    /// production capture where Codex aborted the parent's interrupt turn to
    /// incorporate a just-delivered worker FINAL_ANSWER.
    fn steered_interrupt_sse_prefix() -> String {
        [
            "event: response.created",
            r#"data: {"type":"response.created","response":{"id":"resp-steer","object":"response","status":"in_progress","output":[]}}"#,
            "",
            "event: response.output_item.added",
            r#"data: {"type":"response.output_item.added","output_index":0,"item":{"id":"msg-1","type":"message","role":"assistant","status":"in_progress","content":[]}}"#,
            "",
            "event: response.output_item.done",
            r#"data: {"type":"response.output_item.done","output_index":0,"item":{"id":"msg-1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"hi","annotations":[]}]}}"#,
            "",
            "event: response.output_item.added",
            r#"data: {"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"fc-1","name":"interrupt_agent","call_id":"codex-interrupt-tests","status":"in_progress","arguments":"","namespace":"collaboration"}}"#,
            "",
        ]
        .join("\n")
    }

    /// Regression: the announced (name, call_id) of a Responses tool call is
    /// expected-event evidence even when a steered client resets the stream
    /// before the argument trailers. Without this, the MITM discards the
    /// exchange and the snapshot never records (14/15).
    #[test]
    fn steered_responses_item_identity_is_expected_evidence() {
        let mut log = TestLog::new("steered_responses_item_identity");
        let prefix = steered_interrupt_sse_prefix();
        log.record("prefix_len", &prefix.len());

        assert!(
            !sse_text_has_complete_responses_tool_call(&prefix),
            "added-only prefix must not count as a complete tool call"
        );
        assert!(
            sse_text_has_responses_tool_call_identity(&prefix),
            "added-only prefix must count as tool-call identity evidence"
        );

        let events =
            expected_events_from_response(prefix.as_bytes(), "api.openai.com", "/v1/responses");
        assert_eq!(events.len(), 1, "identity-only call must yield one event");
        let event = &events[0];
        assert_eq!(
            event.tool_use_id_str().expect("tool id"),
            "codex-interrupt-tests"
        );
        assert_eq!(event.tool_name_str().expect("tool name"), "interrupt_agent");
        assert!(event.may_modify_fs, "interrupt_agent may modify the fs");
        log.record("identity_event", &event.tool_use_id_str());

        // A complete stream must still yield exactly one args-bearing event:
        // complete reconstructions win over identity-only evidence.
        let complete = format!(
            "{prefix}event: response.function_call_arguments.done\ndata: {{\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc-1\",\"call_id\":\"codex-interrupt-tests\",\"output_index\":1,\"arguments\":\"{{\\\"target\\\":\\\"/root/cleanup_probe\\\"}}\"}}\n\nevent: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{{\"type\":\"function_call\",\"id\":\"fc-1\",\"name\":\"interrupt_agent\",\"call_id\":\"codex-interrupt-tests\",\"status\":\"completed\",\"arguments\":\"{{\\\"target\\\":\\\"/root/cleanup_probe\\\"}}\"}}}}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp-steer\",\"status\":\"completed\",\"output\":[]}}}}\n\ndata: [DONE]\n\n"
        );
        assert!(sse_text_has_complete_responses_tool_call(&complete));
        let events =
            expected_events_from_response(complete.as_bytes(), "api.openai.com", "/v1/responses");
        assert_eq!(
            events.len(),
            1,
            "complete call must yield exactly one event"
        );
        assert_eq!(
            events[0].tool_use_id_str().expect("tool id"),
            "codex-interrupt-tests"
        );
    }

    /// Regression: when the downstream resets an H2 SSE stream after the MITM
    /// has retained tool-call identity evidence, the exchange must still
    /// complete (capture + expected events) instead of failing the stream.
    ///
    /// Models a steered Codex turn: the backend streams a message plus a
    /// tool-call `output_item.added`, the client aborts mid-item, and the
    /// backend's next chunk then fails to forward. The retained identity
    /// must flow to the recorder as an expected event.
    #[tokio::test]
    async fn steered_h2_stream_reset_after_tool_call_identity_is_tolerated() {
        let mut log = TestLog::new("steered_h2_stream_reset_tolerated");
        let prefix = steered_interrupt_sse_prefix();
        let delta = "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc-1\",\"call_id\":\"codex-interrupt-tests\",\"output_index\":1,\"delta\":\"{\\\"target\\\": \"}\n\n";
        log.record("prefix_len", &prefix.len());

        // Mock backend: chunked SSE prefix, a pause so the client aborts,
        // one more chunk (its forward fails), then silence.
        let backend_prefix = prefix.clone();
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
        let backend_addr = backend_listener.local_addr().expect("backend addr");
        let backend_url = format!("http://{backend_addr}");
        let backend_task = tokio::spawn(async move {
            let (mut stream, _) = backend_listener.accept().await.expect("accept backend");
            let mut head = Vec::new();
            let mut chunk = [0_u8; 4096];
            let body_start = loop {
                let n = stream.read(&mut chunk).await.expect("read backend head");
                assert!(n > 0, "backend EOF inside request head");
                head.extend_from_slice(&chunk[..n]);
                if let Some(pos) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head_text = String::from_utf8_lossy(&head[..body_start]);
            let content_length: usize = head_text
                .split("\r\n")
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            let mut body = head[body_start..].to_vec();
            while body.len() < content_length {
                let n = stream.read(&mut chunk).await.expect("read backend body");
                assert!(n > 0, "backend EOF inside request body");
                body.extend_from_slice(&chunk[..n]);
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                )
                .await
                .expect("write backend head");
            stream
                .write_all(format!("{:x}\r\n{backend_prefix}\r\n", backend_prefix.len()).as_bytes())
                .await
                .expect("write SSE prefix");
            stream.flush().await.expect("flush SSE prefix");
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            stream
                .write_all(format!("{:x}\r\n{delta}\r\n", delta.len()).as_bytes())
                .await
                .expect("write SSE delta");
            stream.flush().await.expect("flush SSE delta");
            std::future::pending::<()>().await;
        });

        let routes = HashMap::from([(
            "example.test".to_string(),
            MitmRoute {
                upstream_base_url: backend_url.clone(),
                custom_backend_base_url: Some(backend_url.clone()),
            },
        )]);
        let (capture_tx, mut capture_rx) = tokio::sync::broadcast::channel(16);
        let (event_tx, mut event_rx) = tokio::sync::broadcast::channel(64);
        let context = MitmProxyContext {
            routes: Arc::new(routes),
            http_client: reqwest::Client::new(),
            upstream_ca_cert_path: None,
            capture_tx: Some(capture_tx),
            event_tx: Some(event_tx),
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            expected_tools: Arc::new(Mutex::new(HashMap::new())),
            completed_tools: Arc::new(Mutex::new(HashSet::new())),
            consumed_codex_collaboration_messages: Arc::new(Mutex::new(HashMap::new())),
            allowlist: None,
            plaintext_recorder: None,
            credential_broker: None,
            request_record_tee: None,
            cost_capture: Arc::new(CostCapture::new(CaptureAttribution::default())),
            account_cache: AccountCacheCapture::default(),
            monitor_bootstrap: None,
            manager_feed: None,
            prefix_normalization: None,
            pin_upstream_origin: false,
            tunnel_host: None,
            spend_gate: None,
            notification_injector: None,
            question_rewriter: None,
            recorded_notes: None,
            upstream_hooks: None,
            collection_mode: None,
            overload_policy: crate::overload::OverloadPolicy::default(),
            overload_sequences: crate::overload_sequence::OverloadHoldSequences::default(),
            agent_overload_timing: None,
            monitors: crate::traffic_capture::ExchangeMonitors::default(),
            context_holder: None,
            agent_config_delivery: None,
        };

        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server_task = tokio::spawn(async move {
            let mut server_io = server_io;
            handle_h2_connection(&mut server_io, context).await
        });

        // Client: read the SSE prefix, then steer — drop the whole
        // connection so the server's next forward fails mid-item.
        let exchange = async move {
            let (mut send_request, connection) =
                h2::client::handshake(client_io).await.expect("h2 client handshake");
            let connection_task = tokio::spawn(async move {
                let _ = connection.await;
            });
            let request_body = br#"{"model":"gpt-4o","input":[]}"#;
            let request = http::Request::builder()
                .method("POST")
                .uri("https://example.test/v1/responses")
                .header("content-type", "application/json")
                .body(())
                .expect("build h2 request");
            let (response_future, mut send_stream) =
                send_request.send_request(request, false).expect("h2 send request head");
            send_stream
                .send_data(bytes::Bytes::from_static(request_body), true)
                .expect("h2 send request body");
            let response = response_future.await.expect("h2 response head");
            assert_eq!(response.status(), http::StatusCode::OK);
            let mut response_body = response.into_body();
            let mut received = Vec::new();
            loop {
                let chunk = response_body
                    .data()
                    .await
                    .expect("upstream SSE must keep flowing until the client steers")?;
                received.extend_from_slice(&chunk);
                if received
                    .windows(b"codex-interrupt-tests".len())
                    .any(|w| w == b"codex-interrupt-tests")
                {
                    break;
                }
            }
            drop(response_body);
            drop(send_request);
            connection_task.abort();
            Result::<_, anyhow::Error>::Ok(received.len())
        };
        let received_len = tokio::time::timeout(std::time::Duration::from_secs(15), exchange)
            .await
            .expect("steered h2 exchange timed out")
            .expect("steered h2 exchange failed");
        log.record("client_received_len", &received_len);

        // The reset must be tolerated: capture recorded, identity emitted.
        tokio::time::timeout(std::time::Duration::from_secs(15), server_task)
            .await
            .expect("server task timed out")
            .expect("server task panicked")
            .expect("steered h2 stream must be tolerated, not failed");
        let capture = tokio::time::timeout(std::time::Duration::from_secs(5), capture_rx.recv())
            .await
            .expect("capture recv timed out")
            .expect("capture channel closed");
        assert_eq!(capture.status, 200);
        assert_eq!(capture.response_body_bytes, prefix.len() + delta.len());
        log.record("capture_response_body_bytes", &capture.response_body_bytes);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        let found = loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break false;
            }
            let event = tokio::time::timeout(remaining, event_rx.recv())
                .await
                .expect("event recv timed out")
                .expect("event channel closed");
            if let ExpectedEventRequest::Event(data) = event {
                if data.tool_use_id_str().ok() == Some("codex-interrupt-tests")
                    && data.tool_name_str().ok() == Some("interrupt_agent")
                {
                    assert!(data.may_modify_fs);
                    log.record("identity_event_id", &data.tool_use_id_str());
                    break true;
                }
            }
        };
        assert!(found, "expected event for the steered tool-call identity");
        backend_task.abort();
    }

    /// The ClientHello a real TLS client (rustls) sends for `name`.
    fn client_hello_for(name: &str) -> Vec<u8> {
        let config = tokio_rustls::rustls::ClientConfig::builder_with_provider(Arc::new(
            aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(tokio_rustls::rustls::RootCertStore::empty())
        .with_no_client_auth();
        let server_name = tokio_rustls::rustls::pki_types::ServerName::try_from(name.to_string())
            .expect("server name");
        let mut connection =
            tokio_rustls::rustls::ClientConnection::new(Arc::new(config), server_name)
                .expect("client connection");
        let mut bytes = Vec::new();
        connection.write_tls(&mut bytes).expect("write the ClientHello");
        bytes
    }

    #[test]
    fn client_hello_sni_is_read_from_a_real_client_hello() {
        let hello = client_hello_for("api.individual.githubcopilot.com");
        assert_eq!(
            parse_client_hello_sni(&hello),
            ClientHelloSni::Sni("api.individual.githubcopilot.com".to_string())
        );
        // Every proper prefix is incomplete, never a wrong answer.
        for cut in [1, 4, 5, 40, hello.len() - 1] {
            assert_eq!(
                parse_client_hello_sni(&hello[..cut]),
                ClientHelloSni::Incomplete
            );
        }
        assert_eq!(
            parse_client_hello_sni(b"GET / HTTP/1.1\r\n"),
            ClientHelloSni::NotClientHello
        );
        // A handshake record holding something other than a ClientHello.
        assert_eq!(
            parse_client_hello_sni(&[22, 3, 1, 0, 4, 2, 0, 0, 0]),
            ClientHelloSni::NotClientHello
        );
        // A ClientHello with no extensions has no SNI.
        let mut body = vec![3, 3];
        body.extend([0_u8; 32]);
        body.extend([0, 0, 2, 0x13, 0x01, 1, 0]);
        let mut record = vec![22, 3, 1];
        let handshake_len = body.len() + 4;
        record.extend((handshake_len as u16).to_be_bytes());
        record.push(1);
        record.extend(&(body.len() as u32).to_be_bytes()[1..]);
        record.extend(body);
        assert_eq!(parse_client_hello_sni(&record), ClientHelloSni::NoSni);
    }

    #[test]
    fn issued_server_certificate_identifies_its_ca_key() {
        let mut log = TestLog::new("issued_server_certificate_identifies_ca_key");
        let ca = generate_ca("Agent Harbor test CA").expect("generate test CA");
        let leaf = issue_server_certificate(
            &ca.cert_pem,
            &ca.key_pem,
            &["cloudcode-pa.googleapis.com".to_string()],
        )
        .expect("issue test leaf certificate");
        let (_, parsed_ca) =
            x509_parser::parse_x509_certificate(&ca.cert_der).expect("parse generated CA");
        let (_, parsed) =
            x509_parser::parse_x509_certificate(&leaf.cert_der).unwrap_or_else(|error| {
                panic!(
                    "parse issued certificate: {error}; test log: {}",
                    log.path.display()
                )
            });
        let authority_key_identifier = parsed.iter_extensions().find_map(|extension| {
            if let ParsedExtension::AuthorityKeyIdentifier(identifier) =
                extension.parsed_extension()
            {
                identifier.key_identifier.as_ref()
            } else {
                None
            }
        });
        log.record(
            "authority_key_identifier_present",
            &authority_key_identifier.is_some(),
        );
        let ca_usage = parsed_ca
            .key_usage()
            .expect("parse CA key usage")
            .expect("CA key usage extension");
        let leaf_usage = parsed
            .key_usage()
            .expect("parse leaf key usage")
            .expect("leaf key usage extension");
        let leaf_extended_usage = parsed
            .extended_key_usage()
            .expect("parse leaf extended key usage")
            .expect("leaf extended key usage extension");
        log.record("ca_key_usage", &ca_usage.value);
        log.record("leaf_key_usage", &leaf_usage.value);
        log.record("leaf_extended_key_usage", &leaf_extended_usage.value);

        assert!(
            authority_key_identifier.is_some()
                && ca_usage.value.key_cert_sign()
                && ca_usage.value.crl_sign()
                && leaf_usage.value.digital_signature()
                && leaf_extended_usage.value.server_auth,
            "MITM certificates must carry a strict TLS server profile; test log: {}",
            log.path.display()
        );
    }

    fn collaboration_event(
        tool_name: &str,
        tool_use_id: &str,
        event_index: u32,
    ) -> ExpectedEventData {
        ExpectedEventData {
            session_id: b"api.openai.com".to_vec(),
            event_index,
            tool_name: tool_name.as_bytes().to_vec(),
            tool_use_id: tool_use_id.as_bytes().to_vec(),
            signature_type: crate::notification_socket::signature_types::ARGS_HASH,
            signature_value: b"test-signature".to_vec(),
            may_modify_fs: true,
            source_format: crate::notification_socket::source_formats::OPENAI,
            received_at_ns: u64::from(event_index),
        }
    }

    fn codex_agent_message(author: &str, recipient: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "input": [{
                "type": "agent_message",
                "author": author,
                "recipient": recipient,
                "content": [{"type": "input_text", "text": text}]
            }]
        })
    }

    fn drain_notifications(
        rx: &mut broadcast::Receiver<ExpectedEventRequest>,
    ) -> Vec<ExpectedEventRequest> {
        let mut events = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(event) => events.push(event),
                Err(broadcast::error::TryRecvError::Empty) => return events,
                Err(error) => panic!("unexpected broadcast receive error: {error}"),
            }
        }
    }

    #[test]
    fn codex_child_completion_correlates_implicit_wait_and_interrupt_results() {
        let mut log =
            TestLog::new("codex_child_completion_correlates_implicit_wait_and_interrupt_results");
        let (tx, mut rx) = broadcast::channel(8);
        let wait = collaboration_event("wait_agent", "codex-wait-tests", 1);
        let interrupt = collaboration_event("interrupt_agent", "codex-interrupt-cleanup", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([
            ("codex-wait-tests".to_string(), wait.clone()),
            ("codex-interrupt-cleanup".to_string(), interrupt.clone()),
        ])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let observed_messages = Arc::new(Mutex::new(HashMap::new()));

        let new_task = codex_agent_message(
            "/root",
            "/root/validation_tests",
            "Message Type: NEW_TASK\nRun the validation.",
        );
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &new_task,
        );
        let new_task_events = drain_notifications(&mut rx);
        log.record("parent-to-child request", &new_task);
        log.record(
            "notifications after parent-to-child request",
            &new_task_events,
        );
        log.record("completed after parent-to-child request", &completed_tools);
        assert!(
            new_task_events.is_empty(),
            "a parent-to-child NEW_TASK must not complete a collaboration tool"
        );

        let final_answer = codex_agent_message(
            "/root/validation_tests",
            "/root",
            "Message Type: FINAL_ANSWER\nValidation completed.",
        );
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &final_answer,
        );
        let final_answer_events = drain_notifications(&mut rx);
        log.record("child-to-parent final request", &final_answer);
        log.record("notifications after final answer", &final_answer_events);
        log.record("completed after final answer", &completed_tools);
        assert_eq!(
            final_answer_events,
            vec![ExpectedEventRequest::ToolResult(wait)],
            "a unique pending wait must complete from its child's FINAL_ANSWER"
        );

        let interrupted = codex_agent_message(
            "/root/cleanup_probe",
            "/root",
            "Message Type: INFORMATION\nCancellation acknowledged.",
        );
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &interrupted,
        );
        let interrupt_events = drain_notifications(&mut rx);
        log.record("child-to-parent interruption request", &interrupted);
        log.record("notifications after interruption", &interrupt_events);
        log.record("completed after interruption", &completed_tools);
        assert_eq!(
            interrupt_events,
            vec![ExpectedEventRequest::ToolResult(interrupt)],
            "a unique pending interrupt must retain its implicit completion path"
        );

        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &interrupted,
        );
        let duplicate_events = drain_notifications(&mut rx);
        log.record(
            "notifications after duplicate interruption",
            &duplicate_events,
        );
        assert!(
            duplicate_events.is_empty(),
            "implicit results must be emitted once"
        );
    }

    #[test]
    fn codex_explicit_wait_delivery_does_not_mask_later_implicit_interrupt_result() {
        let mut log = TestLog::new(
            "codex_explicit_wait_delivery_does_not_mask_later_implicit_interrupt_result",
        );
        let (tx, mut rx) = broadcast::channel(8);
        let wait = collaboration_event("wait_agent", "codex-wait-tests", 1);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([(
            "codex-wait-tests".to_string(),
            wait.clone(),
        )])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
        let wait_delivery = serde_json::json!({
            "type": "agent_message",
            "author": "/root/validation_tests",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: MESSAGE\nValidation tests passed."
            }]
        });
        let mut input = vec![
            serde_json::json!({
                "type": "function_call",
                "name": "wait_agent",
                "call_id": "codex-wait-tests",
                "arguments": "{\"timeout_ms\":30000}"
            }),
            serde_json::json!({
                "type": "function_call_output",
                "call_id": "codex-wait-tests",
                "output": "{\"message\":\"Wait completed.\",\"timed_out\":false}"
            }),
            wait_delivery,
        ];
        let wait_request = serde_json::json!({
            "prompt_cache_key": "parent-session",
            "input": input,
        });

        emit_mitm_request_events_with_state(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &serde_json::to_vec(&wait_request).expect("serialize explicit wait request"),
        );
        let wait_events = drain_notifications(&mut rx);

        input = wait_request["input"].as_array().expect("wait request input").clone();
        input.push(serde_json::json!({
            "type": "agent_message",
            "author": "/root/validation_tests",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: FINAL_ANSWER\nValidation completed."
            }]
        }));
        let post_interrupt_request = serde_json::json!({
            "prompt_cache_key": "parent-session",
            "input": input,
        });
        emit_mitm_request_events_with_state(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &serde_json::to_vec(&post_interrupt_request).expect("serialize post-interrupt request"),
        );
        let pre_response_events = drain_notifications(&mut rx);

        let mut capture = test_capture();
        capture.origin_host = "api.openai.com".to_string();
        capture.upstream_url = "https://api.openai.com/v1/responses".to_string();
        capture.path = "/v1/responses".to_string();
        let interrupt_response = serde_json::json!({
            "model": "gpt-4o",
            "output": [{
                "type": "function_call",
                "name": "interrupt_agent",
                "call_id": "codex-interrupt-cleanup",
                "arguments": "{\"target\":\"/root/cleanup_probe\"}"
            }]
        });
        emit_mitm_events_with_state(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            &capture,
            &serde_json::to_vec(&post_interrupt_request)
                .expect("serialize request that declares interrupt response"),
            &serde_json::to_vec(&interrupt_response).expect("serialize interrupt response"),
            None,
            None,
            None,
        );
        let response_events = drain_notifications(&mut rx);

        emit_mitm_request_events_with_state(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &serde_json::to_vec(&post_interrupt_request)
                .expect("serialize replayed cumulative request"),
        );
        let replay_events = drain_notifications(&mut rx);

        log.record("explicit wait request", &wait_request);
        log.record("notifications after explicit wait", &wait_events);
        log.record("post-interrupt cumulative request", &post_interrupt_request);
        log.record(
            "notifications before interrupt response",
            &pre_response_events,
        );
        log.record("interrupt response", &interrupt_response);
        log.record("notifications after interrupt response", &response_events);
        log.record("notifications after cumulative replay", &replay_events);
        log.record("completed tools", &completed_tools);
        log.record("consumed messages", &consumed_messages);

        assert_eq!(
            wait_events,
            vec![ExpectedEventRequest::ToolResult(wait)],
            "the explicit wait result must be recorded exactly once; log={}",
            log.path.display()
        );
        assert!(
            pre_response_events.is_empty(),
            "the implicit completion must wait until interrupt_agent is registered from the response; log={}",
            log.path.display()
        );
        assert!(
            matches!(
                response_events.as_slice(),
                [
                    ExpectedEventRequest::Event(expected),
                    ExpectedEventRequest::ToolResult(completed),
                    ExpectedEventRequest::LlmApiCall(_),
                ] if expected.tool_name_str().ok() == Some("interrupt_agent")
                    && expected.tool_use_id_str().ok() == Some("codex-interrupt-cleanup")
                    && completed == expected
            ),
            "response-side registration must immediately consume the later implicit interrupt result; events={response_events:?}; log={}",
            log.path.display()
        );
        assert!(
            replay_events.is_empty(),
            "cumulative explicit and implicit evidence must each be consumed exactly once; log={}",
            log.path.display()
        );
        let consumed = consumed_messages.lock().expect("consumed messages lock");
        let parent_consumed = consumed.get("parent-session").expect("parent session state");
        assert_eq!(
            parent_consumed.len(),
            2,
            "the explicit wait delivery and implicit final answer must both be consumed; state={parent_consumed:?}; log={}",
            log.path.display()
        );
    }

    #[test]
    fn codex_duplicate_explicit_result_id_does_not_consume_mailbox_deliveries() {
        let mut log =
            TestLog::new("codex_duplicate_explicit_result_id_does_not_consume_mailbox_deliveries");
        let (tx, mut rx) = broadcast::channel(8);
        let wait = collaboration_event("wait_agent", "codex-wait-duplicate", 1);
        let interrupt = collaboration_event("interrupt_agent", "codex-interrupt-pending", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([
            ("codex-wait-duplicate".to_string(), wait.clone()),
            ("codex-interrupt-pending".to_string(), interrupt),
        ])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
        let request = serde_json::json!({
            "prompt_cache_key": "duplicate-session",
            "input": [
                {
                    "type": "function_call",
                    "name": "wait_agent",
                    "call_id": "codex-wait-duplicate",
                    "arguments": "{\"timeout_ms\":30000}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-wait-duplicate",
                    "output": "{\"message\":\"Wait completed.\",\"timed_out\":false}"
                },
                {
                    "type": "agent_message",
                    "author": "/root/validation_tests",
                    "recipient": "/root",
                    "content": [{
                        "type": "input_text",
                        "text": "Message Type: MESSAGE\nFirst delivery."
                    }]
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-wait-duplicate",
                    "output": "{\"message\":\"Wait completed twice.\",\"timed_out\":false}"
                },
                {
                    "type": "agent_message",
                    "author": "/root/validation_tests",
                    "recipient": "/root",
                    "content": [{
                        "type": "input_text",
                        "text": "Message Type: MESSAGE\nSecond delivery."
                    }]
                }
            ]
        });

        emit_mitm_request_events_with_state(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &serde_json::to_vec(&request).expect("serialize duplicate-id request"),
        );
        let events = drain_notifications(&mut rx);
        log.record("duplicate-id request", &request);
        log.record("notifications", &events);
        log.record("completed tools", &completed_tools);
        log.record("consumed messages", &consumed_messages);

        assert_eq!(
            events,
            vec![ExpectedEventRequest::ToolResult(wait)],
            "the explicit wait may complete once, but duplicate outputs must not claim either delivery; log={}",
            log.path.display()
        );
        assert_eq!(
            completed_tools
                .lock()
                .expect("completed tools lock")
                .iter()
                .cloned()
                .collect::<HashSet<_>>(),
            HashSet::from(["codex-wait-duplicate".to_string()]),
            "ambiguous deliveries must not complete the pending interrupt; log={}",
            log.path.display()
        );
        assert!(
            consumed_messages
                .lock()
                .expect("consumed messages lock")
                .get("duplicate-session")
                .is_none_or(HashSet::is_empty),
            "duplicate result IDs must not consume adjacent mailbox deliveries; log={}",
            log.path.display()
        );
    }

    #[test]
    fn codex_unknown_result_id_does_not_claim_adjacent_mailbox_delivery() {
        let mut log =
            TestLog::new("codex_unknown_result_id_does_not_claim_adjacent_mailbox_delivery");
        let (tx, mut rx) = broadcast::channel(8);
        let interrupt = collaboration_event("interrupt_agent", "codex-interrupt-known", 1);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([(
            "codex-interrupt-known".to_string(),
            interrupt.clone(),
        )])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
        let request = serde_json::json!({
            "prompt_cache_key": "unknown-result-session",
            "input": [
                {
                    "type": "function_call_output",
                    "call_id": "unknown-result",
                    "output": "not associated with a declared collaboration call"
                },
                {
                    "type": "agent_message",
                    "author": "/root/cleanup_probe",
                    "recipient": "/root",
                    "content": [{
                        "type": "input_text",
                        "text": "Message Type: MESSAGE\nInterrupt acknowledged."
                    }]
                }
            ]
        });

        emit_mitm_request_events_with_state(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &serde_json::to_vec(&request).expect("serialize unknown-result request"),
        );
        let events = drain_notifications(&mut rx);
        log.record("unknown-result request", &request);
        log.record("notifications", &events);
        log.record("completed tools", &completed_tools);
        log.record("consumed messages", &consumed_messages);

        assert_eq!(
            events,
            vec![ExpectedEventRequest::ToolResult(interrupt)],
            "an orphan unknown result must not mask valid implicit interrupt evidence; log={}",
            log.path.display()
        );
        let completed = completed_tools.lock().expect("completed tools lock");
        assert!(
            completed.contains("unknown-result") && completed.contains("codex-interrupt-known"),
            "the unknown result must remain available for a response-registration race without claiming the mailbox delivery; state={completed:?}; log={}",
            log.path.display()
        );
    }

    #[test]
    fn codex_child_completion_refuses_ambiguous_pending_waits() {
        let mut log = TestLog::new("codex_child_completion_refuses_ambiguous_pending_waits");
        let (tx, mut rx) = broadcast::channel(8);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([
            (
                "codex-wait-first".to_string(),
                collaboration_event("wait_agent", "codex-wait-first", 1),
            ),
            (
                "codex-wait-second".to_string(),
                collaboration_event("wait_agent", "codex-wait-second", 2),
            ),
        ])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let observed_messages = Arc::new(Mutex::new(HashMap::new()));
        let final_answer = codex_agent_message(
            "/root/validation_tests",
            "/root",
            "Message Type: FINAL_ANSWER\nValidation completed.",
        );

        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &final_answer,
        );
        let events = drain_notifications(&mut rx);
        log.record("child-to-parent final request", &final_answer);
        log.record("ambiguous expected tools", &expected_tools);
        log.record("notifications", &events);
        log.record("completed tools", &completed_tools);
        assert!(
            events.is_empty(),
            "a child message cannot identify one of multiple pending waits"
        );
        assert!(
            completed_tools.lock().expect("completed tools lock").is_empty(),
            "an ambiguous completion must not mutate result state"
        );
    }

    #[test]
    fn codex_child_completion_does_not_reuse_cumulative_history_messages() {
        let mut log =
            TestLog::new("codex_child_completion_does_not_reuse_cumulative_history_messages");
        let (tx, mut rx) = broadcast::channel(8);
        let first_wait = collaboration_event("wait_agent", "codex-wait-first", 1);
        let second_wait = collaboration_event("wait_agent", "codex-wait-second", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([(
            "codex-wait-first".to_string(),
            first_wait.clone(),
        )])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let observed_messages = Arc::new(Mutex::new(HashMap::new()));
        let first_message = serde_json::json!({
            "type": "agent_message",
            "author": "/root/validation_tests",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: FINAL_ANSWER\nFirst validation completed."
            }]
        });
        let first_request = serde_json::json!({"input": [first_message.clone()]});

        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &first_request,
        );
        let first_events = drain_notifications(&mut rx);

        expected_tools
            .lock()
            .expect("expected tools lock")
            .insert("codex-wait-second".to_string(), second_wait.clone());
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &first_request,
        );
        let stale_events = drain_notifications(&mut rx);

        let second_message = serde_json::json!({
            "type": "agent_message",
            "author": "/root/cleanup_checks",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: FINAL_ANSWER\nSecond validation completed."
            }]
        });
        let cumulative_request = serde_json::json!({"input": [first_message, second_message]});
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &observed_messages,
            "/v1/responses",
            &cumulative_request,
        );
        let second_events = drain_notifications(&mut rx);

        log.record("first request", &first_request);
        log.record("first notifications", &first_events);
        log.record("replayed cumulative notifications", &stale_events);
        log.record(
            "cumulative request with one new message",
            &cumulative_request,
        );
        log.record("second notifications", &second_events);
        log.record("expected tools", &expected_tools);
        log.record("completed tools", &completed_tools);
        log.record("observed messages", &observed_messages);

        assert_eq!(
            first_events,
            vec![ExpectedEventRequest::ToolResult(first_wait)],
            "the first child message must complete the first unique wait"
        );
        assert!(
            stale_events.is_empty(),
            "a cumulative request must not reuse an old child message for a newer wait"
        );
        assert_eq!(
            second_events,
            vec![ExpectedEventRequest::ToolResult(second_wait)],
            "one newly appended child message must complete the second unique wait"
        );
    }

    #[test]
    fn codex_child_completion_distinguishes_identical_cumulative_deliveries() {
        let mut log =
            TestLog::new("codex_child_completion_distinguishes_identical_cumulative_deliveries");
        let (tx, mut rx) = broadcast::channel(8);
        let first_wait = collaboration_event("wait_agent", "codex-wait-first", 1);
        let second_wait = collaboration_event("wait_agent", "codex-wait-second", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([(
            "codex-wait-first".to_string(),
            first_wait.clone(),
        )])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
        let message = serde_json::json!({
            "type": "agent_message",
            "author": "/root/validation_tests",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: FINAL_ANSWER\nValidation completed."
            }]
        });
        let first_request = serde_json::json!({
            "prompt_cache_key": "parent-session",
            "input": [message.clone()],
        });

        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &first_request,
        );
        let first_events = drain_notifications(&mut rx);

        expected_tools
            .lock()
            .expect("expected tools lock")
            .insert("codex-wait-second".to_string(), second_wait.clone());
        let cumulative_request = serde_json::json!({
            "prompt_cache_key": "parent-session",
            "input": [message.clone(), message],
        });
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &cumulative_request,
        );
        let second_events = drain_notifications(&mut rx);

        log.record("first request", &first_request);
        log.record("first notifications", &first_events);
        log.record("cumulative request", &cumulative_request);
        log.record("second notifications", &second_events);
        log.record("completed tools", &completed_tools);
        log.record("consumed messages", &consumed_messages);

        assert_eq!(
            first_events,
            vec![ExpectedEventRequest::ToolResult(first_wait)],
            "the first delivery must complete the first wait; log={}",
            log.path.display()
        );
        assert_eq!(
            second_events,
            vec![ExpectedEventRequest::ToolResult(second_wait)],
            "an identical later delivery must remain distinguishable from cumulative history; log={}",
            log.path.display()
        );
    }

    #[test]
    fn codex_child_completion_scopes_shared_prompt_cache_by_thread_id() {
        let mut log =
            TestLog::new("codex_child_completion_scopes_shared_prompt_cache_by_thread_id");
        let (tx, mut rx) = broadcast::channel(8);
        let first_wait = collaboration_event("wait_agent", "codex-wait-first-thread", 1);
        let second_wait = collaboration_event("wait_agent", "codex-wait-second-thread", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([(
            "codex-wait-first-thread".to_string(),
            first_wait.clone(),
        )])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
        let message = serde_json::json!({
            "type": "agent_message",
            "author": "/root/validation_tests",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: FINAL_ANSWER\nValidation completed."
            }]
        });
        let first_request = serde_json::json!({
            "client_metadata": {"thread_id": "codex-parent-thread-one"},
            "prompt_cache_key": "shared-codex-prompt-cache",
            "input": [message.clone()],
        });
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &first_request,
        );
        let first_events = drain_notifications(&mut rx);

        expected_tools
            .lock()
            .expect("expected tools lock")
            .insert("codex-wait-second-thread".to_string(), second_wait.clone());
        let second_request = serde_json::json!({
            "client_metadata": {"thread_id": "codex-parent-thread-two"},
            "prompt_cache_key": "shared-codex-prompt-cache",
            "input": [message],
        });
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &second_request,
        );
        let second_events = drain_notifications(&mut rx);

        log.record("first request", &first_request);
        log.record("first notifications", &first_events);
        log.record("second request", &second_request);
        log.record("second notifications", &second_events);
        log.record("completed tools", &completed_tools);
        log.record("consumed messages", &consumed_messages);

        assert_eq!(
            first_events,
            vec![ExpectedEventRequest::ToolResult(first_wait)],
            "the first thread must consume its own delivery; log={}",
            log.path.display()
        );
        assert_eq!(
            second_events,
            vec![ExpectedEventRequest::ToolResult(second_wait)],
            "a shared prompt-cache key must not hide an identical delivery from another Codex thread; log={}",
            log.path.display()
        );
        let consumed = consumed_messages.lock().expect("consumed messages lock");
        assert_eq!(
            consumed.keys().cloned().collect::<HashSet<_>>(),
            HashSet::from([
                "codex-parent-thread-one".to_string(),
                "codex-parent-thread-two".to_string(),
            ]),
            "mailbox consumption must be keyed by stable Codex thread identity; log={}",
            log.path.display()
        );
    }

    #[test]
    fn codex_child_completion_is_session_isolated_and_survives_early_request() {
        let mut log =
            TestLog::new("codex_child_completion_is_session_isolated_and_survives_early_request");
        let (tx, mut rx) = broadcast::channel(8);
        let first_wait = collaboration_event("wait_agent", "codex-wait-first", 1);
        let second_wait = collaboration_event("wait_agent", "codex-wait-second", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::new()));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let consumed_messages = Arc::new(Mutex::new(HashMap::new()));
        let message = serde_json::json!({
            "type": "agent_message",
            "author": "/root/validation_tests",
            "recipient": "/root",
            "content": [{
                "type": "input_text",
                "text": "Message Type: FINAL_ANSWER\nValidation completed."
            }]
        });
        let first_session_request =
            serde_json::json!({"prompt_cache_key": "session-a", "input": [message.clone()]});

        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &first_session_request,
        );
        let early_events = drain_notifications(&mut rx);

        expected_tools
            .lock()
            .expect("expected tools lock")
            .insert("codex-wait-first".to_string(), first_wait.clone());
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &first_session_request,
        );
        let first_events = drain_notifications(&mut rx);

        expected_tools
            .lock()
            .expect("expected tools lock")
            .insert("codex-wait-second".to_string(), second_wait.clone());
        let second_session_request =
            serde_json::json!({"prompt_cache_key": "session-b", "input": [message]});
        emit_codex_implicit_collaboration_result(
            &tx,
            &expected_tools,
            &completed_tools,
            &consumed_messages,
            "/v1/responses",
            &second_session_request,
        );
        let second_events = drain_notifications(&mut rx);

        log.record("early first-session request", &first_session_request);
        log.record("notifications before expected registration", &early_events);
        log.record(
            "first-session notifications after registration",
            &first_events,
        );
        log.record("second-session request", &second_session_request);
        log.record("second-session notifications", &second_events);
        log.record("expected tools", &expected_tools);
        log.record("completed tools", &completed_tools);
        log.record("consumed messages by session", &consumed_messages);

        assert!(
            early_events.is_empty(),
            "an early child message must wait for its response-side expected event"
        );
        assert_eq!(
            first_events,
            vec![ExpectedEventRequest::ToolResult(first_wait)],
            "replayed early evidence must complete once its wait event is registered"
        );
        assert_eq!(
            second_events,
            vec![ExpectedEventRequest::ToolResult(second_wait)],
            "identical collaboration messages from distinct sessions must not share state"
        );
    }

    #[test]
    fn deferred_spawn_result_guard_emits_once_when_request_handler_drops() {
        let mut log =
            TestLog::new("deferred_spawn_result_guard_emits_once_when_request_handler_drops");
        let (tx, mut rx) = broadcast::channel(8);
        let spawn = collaboration_event("spawn_agent", "codex-task-tests", 1);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([(
            "codex-task-tests".to_string(),
            spawn.clone(),
        )])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        log.record("expected tools before handler drop", &expected_tools);
        log.record("completed tools before handler drop", &completed_tools);

        {
            let _guard = DeferredRequestToolResultsGuard::new(
                tx.clone(),
                expected_tools.clone(),
                completed_tools.clone(),
                vec!["codex-task-tests".to_string()],
            );
        }
        let events = drain_notifications(&mut rx);
        log.record("notifications after handler drop", &events);
        log.record("expected tools", &expected_tools);
        log.record("completed tools", &completed_tools);

        assert_eq!(
            events,
            vec![ExpectedEventRequest::ToolResult(spawn)],
            "request evidence must survive upstream errors and handler cancellation"
        );
        assert_eq!(
            completed_tools.lock().expect("completed tools lock").len(),
            1,
            "dropping the guard must record the deferred result exactly once"
        );
    }

    #[test]
    fn codex_spawn_result_is_released_after_child_terminal_result() {
        let mut log = TestLog::new("codex_spawn_result_is_released_after_child_terminal_result");
        let (tx, mut rx) = broadcast::channel(8);
        let spawn = collaboration_event("spawn_agent", "codex-task-tests", 1);
        let child_terminal = collaboration_event("shell_command", "codex-sub-run-tests", 2);
        let expected_tools = Arc::new(Mutex::new(HashMap::from([
            ("codex-task-tests".to_string(), spawn.clone()),
            ("codex-sub-run-tests".to_string(), child_terminal.clone()),
        ])));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let spawn_acknowledgement = serde_json::json!({
            "input": [
                {
                    "type": "function_call",
                    "name": "spawn_agent",
                    "call_id": "codex-task-tests",
                    "arguments": "{\"task\":\"run tests\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-task-tests",
                    "output": "{\"task_name\":\"/root/validation_tests\"}"
                }
            ]
        });
        let spawn_request = serde_json::to_vec(&spawn_acknowledgement)
            .expect("serialize spawn acknowledgement request");

        let deferred = emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            "/v1/responses",
            &spawn_request,
        );
        let acknowledgement_events = drain_notifications(&mut rx);
        log.record("spawn acknowledgement request", &spawn_acknowledgement);
        log.record("deferred tool IDs", &deferred);
        log.record(
            "notifications after spawn acknowledgement",
            &acknowledgement_events,
        );
        log.record("completed after spawn acknowledgement", &completed_tools);
        assert_eq!(deferred, vec!["codex-task-tests"]);
        assert!(
            acknowledgement_events.is_empty(),
            "the task-name acknowledgement is not child terminal evidence"
        );
        assert!(
            completed_tools.lock().expect("completed tools lock").is_empty(),
            "a deferred spawn must remain pending until the gated response"
        );

        let child_terminal_request = serde_json::json!({
            "input": [
                {
                    "type": "function_call",
                    "name": "spawn_agent",
                    "call_id": "codex-task-tests",
                    "arguments": "{\"task\":\"run tests\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-task-tests",
                    "output": "{\"task_name\":\"/root/validation_tests\"}"
                },
                {
                    "type": "agent_message",
                    "author": "/root",
                    "recipient": "/root/validation_tests",
                    "content": [{
                        "type": "input_text",
                        "text": "Message Type: NEW_TASK\nRun the validation."
                    }]
                },
                {
                    "type": "function_call_output",
                    "call_id": "codex-sub-run-tests",
                    "output": "tests passed"
                }
            ]
        });
        let child_request =
            serde_json::to_vec(&child_terminal_request).expect("serialize child result request");
        let child_deferred = emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            "/v1/responses",
            &child_request,
        );
        let child_events = drain_notifications(&mut rx);
        log.record(
            "child terminal tool-result request",
            &child_terminal_request,
        );
        log.record("child deferred tool IDs", &child_deferred);
        log.record("notifications after child terminal result", &child_events);
        log.record("completed after child terminal result", &completed_tools);
        assert!(child_deferred.is_empty());
        assert_eq!(
            child_events,
            vec![ExpectedEventRequest::ToolResult(child_terminal)],
            "the child terminal result must be observed without consuming its inherited parent spawn"
        );

        emit_deferred_request_tool_results(&tx, &expected_tools, &completed_tools, &deferred);
        let released_events = drain_notifications(&mut rx);
        log.record(
            "notifications after gated parent response",
            &released_events,
        );
        log.record("completed after gated parent response", &completed_tools);
        assert_eq!(
            released_events,
            vec![ExpectedEventRequest::ToolResult(spawn)],
            "the request-local spawn result must release at the terminal-gated response"
        );
    }

    /// Gemini native wire: a `functionCall` with a `run_shell_command`-style
    /// `command` arg yields exactly the full command string for the allowlist.
    #[test]
    fn tool_commands_extract_gemini_function_call() {
        let body = br#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"run_shell_command","args":{"command":"printf 'edit+command marker %s\\n' \"$AH_REMOTE_EXEC_NONCE\" > 'm12_marker.txt'; cat 'm12_marker.txt'"}}}]}}]}"#;
        let cmds = tool_commands_from_response(body);
        assert_eq!(cmds.len(), 1, "one shell command extracted");
        assert!(cmds[0].contains("m12_marker.txt"));
        assert!(cmds[0].starts_with("printf"));
    }

    /// Gemini streaming (`streamGenerateContent`) SSE: the `functionCall` arrives
    /// inside a `data:` event and is extracted the same way.
    #[test]
    fn tool_commands_extract_gemini_sse_stream() {
        let body = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]}}]}\n\ndata: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"run_shell_command\",\"args\":{\"command\":\"echo hello > out.txt\"}}}]}}]}\n\ndata: [DONE]\n";
        let cmds = tool_commands_from_response(body);
        assert_eq!(cmds, vec!["echo hello > out.txt".to_string()]);
    }

    /// OpenAI chat completions: `tool_calls[].function.arguments` is a JSON
    /// string; the command inside it is extracted.
    #[test]
    fn tool_commands_extract_openai_tool_calls() {
        let body = br#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"run_shell_command","arguments":"{\"command\":\"ls -la /tmp\"}"}}]}}]}"#;
        assert_eq!(
            tool_commands_from_response(body),
            vec!["ls -la /tmp".to_string()]
        );
    }

    /// OpenAI chat completions STREAMING SSE: `choices[].delta.tool_calls[]` carry
    /// `function.arguments` FRAGMENTS across many frames (the shape qwen-code's
    /// DashScope OpenAI-compatible endpoint streams). The fragments must be
    /// reassembled by `index` and the command extracted once complete — no single
    /// frame contains the whole tool call.
    #[test]
    fn tool_commands_extract_openai_streaming_delta_tool_calls() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"run_shell_command\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"comm\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"and\\\":\\\"echo hi > out.txt\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n"
        );
        assert_eq!(
            tool_commands_from_response(body.as_bytes()),
            vec!["echo hi > out.txt".to_string()]
        );
    }

    /// A PARTIAL streaming buffer (arguments not yet complete) must yield NO
    /// command — the happens-before contract registers a command only once its
    /// tool_use is complete.
    #[test]
    fn tool_commands_streaming_partial_arguments_yield_nothing() {
        let body = "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"run_shell_command\",\"arguments\":\"{\\\"comm\"}}]}}]}\n\n";
        assert!(tool_commands_from_response(body.as_bytes()).is_empty());
    }

    /// Anthropic: `content[].tool_use.input.command` is extracted.
    #[test]
    fn tool_commands_extract_anthropic_tool_use() {
        let body = br#"{"content":[{"type":"text","text":"hi"},{"type":"tool_use","name":"bash","input":{"command":"git status"}}]}"#;
        assert_eq!(
            tool_commands_from_response(body),
            vec!["git status".to_string()]
        );
    }

    /// A partial tool_use buffer (JSON not yet complete) yields NO command — the
    /// streaming gate holds until the completing bytes arrive.
    #[test]
    fn tool_commands_partial_buffer_yields_nothing() {
        let partial = br#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"run_shell_command","args":{"command":"printf hi >"#;
        assert!(tool_commands_from_response(partial).is_empty());
    }

    /// A tool call with no shell command (e.g. a file read) contributes nothing.
    #[test]
    fn tool_commands_non_shell_tool_yields_nothing() {
        let body = br#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"file_path":"a.txt"}}}]}}]}"#;
        assert!(tool_commands_from_response(body).is_empty());
    }

    /// The happens-before handshake: [`AllowlistPopulator`] inserts a command into
    /// the shared allowlist BEFORE the completing chunk is released, and does so
    /// idempotently (a repeated observation is not re-inserted). We prove the
    /// ordering by driving the SAME `match_and_consume` the shim uses: after the
    /// populator observes the completing chunk, the allowlist matches+consumes the
    /// exec'd command exactly once, and a partial-only observation matches nothing.
    #[test]
    fn allowlist_populator_inserts_before_release_and_is_idempotent() {
        let allowlist: ah_command_trace_server::SharedAllowlist =
            Arc::new(Mutex::new(ah_cmdtrace_allowlist::Allowlist::new()));
        let mut populator = AllowlistPopulator::new(Arc::clone(&allowlist));

        // Chunk 1: partial tool_use — no complete command yet, nothing inserted,
        // so the shim (match_and_consume) would find nothing → run Local.
        let chunk1 = br#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"run_shell_command","args":{"command":"printf hi > "#;
        populator.observe_and_insert(chunk1);
        assert!(
            allowlist.lock().unwrap().is_empty(),
            "a partial tool_use must not register an allowlist entry"
        );

        // Chunk 2 completes the tool_use. observe_and_insert runs BEFORE this chunk
        // is forwarded to the agent (per the streaming loop), so by the time the
        // agent could exec, the entry is registered.
        let chunk2 = br#"m12_marker.txt'"}}}]}}]}"#;
        populator.observe_and_insert(chunk2);
        assert_eq!(
            allowlist.lock().unwrap().len(),
            1,
            "complete tool_use registered"
        );

        // The agent's shim now match_and_consumes the exec'd (eval-wrapped) command
        // — a hit that consumes exactly once.
        let exec_rendered = "/bin/bash -c printf hi >  m12_marker.txt";
        assert!(
            allowlist.lock().unwrap().take_match(exec_rendered),
            "the declared tool command must match its exec and route"
        );
        assert!(
            allowlist.lock().unwrap().is_empty(),
            "consume-on-match removed the entry"
        );

        // Re-observing the same completing buffer does NOT re-insert (idempotent by
        // the populator's own dedup AND the allowlist's signature dedup).
        populator.observe_and_insert(chunk2);
        assert!(
            allowlist.lock().unwrap().is_empty(),
            "a re-observed, already-consumed command is not re-inserted"
        );
    }

    fn test_capture() -> MitmCapture {
        MitmCapture {
            origin_host: "api.test.local".to_string(),
            upstream_url: "https://api.test.local/v1/messages".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            status: 200,
            request_body_bytes: 0,
            response_body_bytes: 0,
            timing: RequestTiming::default(),
            usage_headers: UsageHeaders::default(),
            local_answer: false,
        }
    }

    /// LRC-AREQ1: a call's record carries the provider's request id, the
    /// role the request's headers and body give it, the usage-window headers
    /// and, for a stream cut before its final usage, the estimate. Only the
    /// headers a usage record reads are kept from the exchange.
    #[test]
    fn calls_carry_what_their_usage_record_needs() {
        let request_headers = vec![
            ("x-api-key".to_string(), "sk-ant-not-kept".to_string()),
            ("x-claude-code-agent-id".to_string(), "agent-1".to_string()),
        ];
        let response_headers = vec![
            ("request-id".to_string(), "req_cut".to_string()),
            (
                "anthropic-ratelimit-unified-5h-utilization".to_string(),
                "0.4".to_string(),
            ),
            ("set-cookie".to_string(), "not-kept".to_string()),
        ];
        let capture = MitmCapture {
            usage_headers: UsageHeaders::keep(&request_headers, &response_headers),
            local_answer: false,
            ..test_capture()
        };
        assert_eq!(capture.usage_headers.request.len(), 1);
        assert_eq!(capture.usage_headers.response.len(), 2);
        let request = br#"{"model":"claude-sonnet-4-5","tools":[{"name":"Bash"}],"messages":[{"role":"user","content":"go"}]}"#;
        // Cut after its text: no `message_delta` usage.
        let response = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":9,\"cache_read_input_tokens\":50,\"output_tokens\":1}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"0123456789abcdef\"}}\n\n",
        );
        let call = llm_api_call_data(&capture, request, response.as_bytes());
        assert_eq!(call.usage_facts.request_id, b"req_cut");
        assert_eq!(call.usage_facts.role, b"subagent");
        assert!(call.usage_facts.estimated);
        assert_eq!(call.input_tokens, 9);
        assert_eq!(call.output_tokens, 4, "16 streamed characters");
        assert_eq!(call.cache_read_tokens, 50);
        let windows: serde_json::Value =
            serde_json::from_slice(&call.usage_facts.window_headers_json).expect("windows");
        assert_eq!(
            windows,
            serde_json::json!({"anthropic-ratelimit-unified-5h-utilization": "0.4"})
        );
    }

    /// HD-AREQ6 and LRC-AREQ1: Codex's TUI title call is marked only by the
    /// `thread_source` of its `x-codex-turn-metadata` (`system` on 0.154.0,
    /// `thread_title` on 0.167.1). The MITM keeps that header with the
    /// usage headers, so the call's usage record and the held overload
    /// sequence both see it as a side call; the main turn stays `main`.
    #[test]
    fn codex_turn_metadata_reaches_the_role_decision() {
        let title = vec![
            ("authorization".to_string(), "Bearer not-kept".to_string()),
            (
                "user-agent".to_string(),
                "codex-tui/0.154.0 (NixOS 26.5.0; x86_64) xterm-256color (codex-tui; 0.154.0)"
                    .to_string(),
            ),
            (
                "x-codex-turn-metadata".to_string(),
                r#"{"session_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119","request_kind":"turn","thread_source":"system"}"#
                    .to_string(),
            ),
        ];
        let kept = UsageHeaders::keep(&title, &[]);
        assert!(
            kept.request.iter().all(|(name, _)| name != "authorization"),
            "no credential is kept: {kept:?}"
        );
        assert!(
            !crate::overload_sequence::takes_part(&kept.request),
            "the title call does not take part in the held sequence: {kept:?}"
        );
        let capture = MitmCapture {
            usage_headers: kept,
            ..test_capture()
        };
        let call = llm_api_call_data(&capture, br#"{"model":"gpt-5.1-codex","input":[]}"#, b"");
        assert_eq!(call.usage_facts.role, b"auxiliary");
        let mut main = title.clone();
        main[2].1 = r#"{"request_kind":"turn","thread_source":"user"}"#.to_string();
        assert!(crate::overload_sequence::takes_part(
            &UsageHeaders::keep(&main, &[]).request
        ));
    }

    /// EP16: the MITM routes Codex's remote compaction endpoint like any
    /// inference request and records each remote compaction as one; an
    /// ordinary turn, and the turn that echoes the compacted context back,
    /// record none.
    #[test]
    fn remote_compactions_are_inference_and_are_recorded() {
        assert!(is_known_llm_inference_endpoint(
            "api.openai.com",
            "POST",
            "/v1/responses/compact"
        ));
        assert!(is_known_llm_inference_endpoint(
            "chatgpt.com",
            "POST",
            "/backend-api/codex/responses/compact"
        ));
        let response = br#"{"output":[{"type":"compaction","encrypted_content":"x"}]}"#;
        let mut capture = test_capture();
        capture.path = "/v1/responses/compact".to_string();
        let v1 = llm_api_call_data(&capture, br#"{"model":"gpt-5","input":[]}"#, response);
        assert_eq!(v1.remote_compaction, b"responses_compact");

        capture.path = "/v1/responses".to_string();
        let v2 = llm_api_call_data(
            &capture,
            br#"{"model":"gpt-5","input":[{"type":"compaction_trigger"}]}"#,
            response,
        );
        assert_eq!(v2.remote_compaction, b"compaction_trigger");
        let echoed = llm_api_call_data(
            &capture,
            br#"{"model":"gpt-5","input":[{"type":"compaction","encrypted_content":"x"}]}"#,
            response,
        );
        assert!(echoed.remote_compaction.is_empty());
    }

    #[test]
    fn llm_api_call_data_carries_capture_request_timing() {
        // Session-Analytics M0 (agent-wait-time capture): the emit reads the
        // per-request timing off the `MitmCapture` rather than hardcoding zeros.
        // A capture carrying a measured start/latency + simulated proxy waits
        // must surface on the record, and the proxy/model split must follow.
        let mut capture = test_capture();
        capture.timing = RequestTiming {
            request_started_at_ns: 1_700_000_000_000_000_000,
            latency_ms: 2_000,
            credential_wait_ms: 300,
            rate_limit_wait_ms: 700,
            first_usage_at_ns: 1_700_000_000_400_000_000,
        };
        let request = br#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
        let response = br#"{"usage":{"prompt_tokens":1,"completion_tokens":1},"choices":[]}"#;

        let data = llm_api_call_data(&capture, request, response);

        assert_eq!(data.request_started_at_ns, 1_700_000_000_000_000_000);
        assert_eq!(data.latency_ms, 2_000);
        assert_eq!(data.credential_wait_ms, 300);
        assert_eq!(data.rate_limit_wait_ms, 700);
        // The first usage event's time reaches the usage record's facts.
        assert_eq!(
            data.usage_facts.first_usage_at_ns,
            1_700_000_000_400_000_000
        );
        // The derivations Session-Analytics consumes.
        assert_eq!(data.proxy_wait_ms(), 1_000);
        assert_eq!(data.model_wait_ms(), 1_000);
    }

    #[test]
    fn llm_api_call_data_defaults_timing_to_zero_without_context() {
        // Construction sites without a live-forward window (WebSocket summary,
        // offline extraction) keep zeros — decompose then treats it as pure
        // (unknown) model-wait, never a spurious proxy-wait.
        let data = llm_api_call_data(
            &test_capture(),
            br#"{"model":"m","messages":[]}"#,
            br#"{"choices":[]}"#,
        );
        assert_eq!(data.request_started_at_ns, 0);
        assert_eq!(data.latency_ms, 0);
        assert_eq!(data.proxy_wait_ms(), 0);
        assert_eq!(data.model_wait_ms(), 0);
    }

    #[test]
    fn connect_authority_host_extracts_route_host() {
        assert_eq!(
            connect_authority_host("api.x.ai:443").as_deref(),
            Some("api.x.ai")
        );
        assert_eq!(
            connect_authority_host(" CLI-CHAT-PROXY.GROK.COM:443 ").as_deref(),
            Some("cli-chat-proxy.grok.com")
        );
        assert_eq!(
            connect_authority_host("[2001:db8::1]:443").as_deref(),
            Some("2001:db8::1")
        );

        assert_eq!(connect_authority_host("api.x.ai"), None);
        assert_eq!(connect_authority_host("api.x.ai:"), None);
        assert_eq!(connect_authority_host("2001:db8::1:443"), None);
    }

    #[test]
    fn sse_terminal_detector_recognizes_split_done_marker() {
        let mut detector = SseTerminalDetector::default();

        assert!(!detector.observe(b"event: response.output_text.delta\n"));
        assert!(
            !detector
                .observe(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n")
        );
        assert!(!detector.observe(b"data: [DO"));
        assert!(detector.observe(b"NE]\n\n"));
    }

    #[test]
    fn sse_terminal_detector_recognizes_split_responses_completed_event() {
        let mut detector = SseTerminalDetector::default();

        assert!(!detector.observe(b"event: response.output_item.done\n"));
        assert!(!detector.observe(b"event: response.completed\ndata: {\"type\":\"response.com"));
        assert!(detector.observe(b"pleted\",\"response\":{}}\n\n"));
    }

    #[test]
    fn sse_terminal_detector_recognizes_anthropic_message_stop_data() {
        let mut detector = SseTerminalDetector::default();

        assert!(!detector.observe(b"event: message_stop\n"));
        assert!(detector.observe(b"data: {\"type\":\"message_stop\"}\n\n"));
    }

    #[test]
    fn llm_api_call_data_preserves_detailed_json_usage() {
        let request = br#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
        let response = br#"{
            "usage": {
                "prompt_tokens": 200,
                "completion_tokens": 100,
                "total_tokens": 300,
                "prompt_tokens_details": {
                    "cached_tokens": 120,
                    "audio_tokens": 5
                },
                "completion_tokens_details": {
                    "reasoning_tokens": 40,
                    "audio_tokens": 7,
                    "accepted_prediction_tokens": 8,
                    "rejected_prediction_tokens": 3
                }
            },
            "choices": []
        }"#;

        let data = llm_api_call_data(&test_capture(), request, response);
        assert_eq!(data.input_tokens, 200);
        assert_eq!(data.output_tokens, 100);

        let usage: serde_json::Value =
            serde_json::from_slice(&data.raw_usage_json).expect("raw usage json");
        assert_eq!(usage["total_tokens"], 300);
        assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 120);
        assert_eq!(usage["completion_tokens_details"]["reasoning_tokens"], 40);
        assert_eq!(
            usage["completion_tokens_details"]["accepted_prediction_tokens"],
            8
        );
        assert_eq!(
            usage["completion_tokens_details"]["rejected_prediction_tokens"],
            3
        );
    }

    #[test]
    fn llm_api_call_data_reads_codex_websocket_create_wrapper() {
        let mut capture = test_capture();
        capture.method = "GET".to_string();
        capture.path = "/v1/responses".to_string();
        let request = br#"{
            "type": "response.create",
            "response": {
                "model": "gpt-5.5",
                "input": [
                    {"role": "user", "content": "hi"}
                ]
            }
        }"#;
        let response = br#"{"type":"response.completed","response":{"usage":{"input_tokens":11,"output_tokens":7}}}"#;

        let data = llm_api_call_data(&capture, request, response);

        assert_eq!(data.model_str().expect("model"), "gpt-5.5");
        assert_eq!(data.message_count, 1);
        assert_eq!(data.input_tokens, 11);
        assert_eq!(data.output_tokens, 7);
    }

    /// The upstream hooks of a test that records every
    /// [`UpstreamRequestHooks::record_usage`] call, and forwards the agent's
    /// headers unchanged.
    /// One [`UpstreamRequestHooks::record_usage`] call: the capture, the
    /// request body and the response body.
    type RecordedUsage = (MitmCapture, Vec<u8>, Vec<u8>);

    #[derive(Default)]
    struct UsageRecordingHooks {
        usage: std::sync::Mutex<Vec<RecordedUsage>>,
    }

    impl UpstreamRequestHooks for UsageRecordingHooks {
        fn rewrite_upstream_url(&self, _url: &mut reqwest::Url) {}

        fn rewrite_upstream_headers<'a>(
            &'a self,
            _origin_host: &'a str,
            headers: &'a [(String, String)],
        ) -> futures::future::BoxFuture<'a, std::result::Result<UpstreamHeaders, UpstreamRefusal>>
        {
            Box::pin(async move {
                Ok(UpstreamHeaders {
                    headers: headers.to_vec(),
                    credential_generation: None,
                })
            })
        }

        fn observe_upstream_status<'a>(
            &'a self,
            _origin_host: &'a str,
            _status: u16,
            _attempt: UpstreamAttempt<'a>,
        ) -> futures::future::BoxFuture<'a, ()> {
            Box::pin(async {})
        }

        fn record_exchange(
            &self,
            _capture: &MitmCapture,
            _detour: Option<&str>,
            _login_rejected: bool,
        ) {
        }

        fn record_usage(
            &self,
            capture: &MitmCapture,
            request_body: &[u8],
            response_body: &[u8],
            _detour: Option<&str>,
        ) {
            self.usage.lock().expect("usage records").push((
                capture.clone(),
                request_body.to_vec(),
                response_body.to_vec(),
            ));
        }
    }

    /// An OpenAI Responses WebSocket upstream like Codex's: its upgrade
    /// answer carries a request id and a usage-window header (once, for the
    /// whole socket). A warm-up `response.create` (`generate: false`) is
    /// answered `response.completed` with id `resp_warmup` and no tokens;
    /// every other one, the `N`th, with `response.created`, one text delta
    /// and its end (id `resp_turn<N>`, `100 × N` input tokens and `N` output
    /// tokens): `response.incomplete` when its text asks to be cut short,
    /// else `response.completed`.
    // The upgrade callback's `Err` is tungstenite's own handshake answer type
    // (`accept_hdr_async`), which this test cannot shrink.
    #[allow(clippy::result_large_err)]
    async fn spawn_codex_websocket_upstream() -> String {
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
        let address = listener.local_addr().expect("upstream address");
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let answer = |_: &Request, mut response: Response| {
                        let headers = response.headers_mut();
                        headers.insert("x-request-id", HeaderValue::from_static("req_upgrade"));
                        headers.insert(
                            "x-codex-primary-used-percent",
                            HeaderValue::from_static("12"),
                        );
                        Ok(response)
                    };
                    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(socket, answer).await
                    else {
                        return;
                    };
                    let mut turn = 0_u64;
                    while let Some(Ok(message)) = ws.next().await {
                        if !message.is_text() {
                            continue;
                        }
                        let text = message.to_text().unwrap_or_default().to_string();
                        if text.contains("\"generate\":false") {
                            let warmup = serde_json::json!({"type": "response.completed",
                                "response": {"id": "resp_warmup", "status": "completed",
                                    "output": [], "usage": {"input_tokens": 0,
                                        "output_tokens": 0, "total_tokens": 0}}});
                            if ws.send(WsMessage::Text(warmup.to_string())).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        turn += 1;
                        let id = format!("resp_turn{turn}");
                        let (end, status) = if text.contains("cut short") {
                            ("response.incomplete", "incomplete")
                        } else {
                            ("response.completed", "completed")
                        };
                        let usage = serde_json::json!({"input_tokens": 100 * turn,
                            "input_tokens_details": {"cached_tokens": 0},
                            "output_tokens": turn, "total_tokens": 101 * turn});
                        let events = [
                            serde_json::json!({"type": "response.created", "response": {
                                "id": id, "status": "in_progress", "output": []}}),
                            serde_json::json!({"type": "response.output_text.delta",
                                "item_id": "msg_1", "output_index": 0, "content_index": 0,
                                "delta": "done"}),
                            serde_json::json!({"type": end, "response": {
                                "id": id, "status": status, "output": [],
                                "usage": usage}}),
                        ];
                        for event in events {
                            if ws.send(WsMessage::Text(event.to_string())).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        format!("http://{address}")
    }

    /// LRC-AREQ1: every turn a Codex WebSocket serves is an inference request
    /// with its own usage record, exactly like a turn served over HTTP/1.1 or
    /// HTTP/2 — the remote proxy's usage feed reads them from
    /// [`UpstreamRequestHooks::record_usage`]. Each record names its own
    /// turn's response id as the request id (the hub refuses a batch with an
    /// empty one, and drops a repeated one as a duplicate), not the upgrade
    /// answer's request id that every turn of the socket shares, and reports
    /// none of the upgrade answer's usage windows (they are the socket's
    /// opening ones, stale by a later turn). A turn cut short
    /// (`response.incomplete`) is billed and recorded; Codex's warm-up
    /// (`generate: false`) is no inference request and is not.
    #[tokio::test]
    async fn every_websocket_turn_reaches_the_hooks_usage_record() {
        let mut log = TestLog::new("every_websocket_turn_reaches_the_hooks_usage_record");
        let backend_url = spawn_codex_websocket_upstream().await;
        let hooks = Arc::new(UsageRecordingHooks::default());
        let mut context = plain_context();
        context.routes = Arc::new(HashMap::from([(
            "api.openai.com".to_string(),
            MitmRoute {
                upstream_base_url: backend_url.clone(),
                custom_backend_base_url: Some(backend_url),
            },
        )]));
        context.upstream_hooks = Some(hooks.clone() as Arc<dyn UpstreamRequestHooks>);

        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server_task = tokio::spawn(async move {
            let mut server_io = server_io;
            handle_http11_connection(&mut server_io, context).await
        });
        let exchange = async move {
            let (mut ws, _) =
                tokio_tungstenite::client_async("ws://api.openai.com/v1/responses", client_io)
                    .await
                    .expect("upgrade through the MITM");
            let creates = [
                serde_json::json!({"type": "response.create", "model": "gpt-5.5",
                    "input": [], "generate": false}),
                serde_json::json!({"type": "response.create", "model": "gpt-5.5",
                    "input": [{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "question 1"}]}],
                    "stream": true}),
                serde_json::json!({"type": "response.create", "model": "gpt-5.5",
                    "input": [{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "question 2, cut short"}]}],
                    "stream": true}),
            ];
            for create in creates {
                ws.send(WsMessage::Text(create.to_string())).await.expect("send turn");
                loop {
                    let message = ws.next().await.expect("turn event").expect("read turn event");
                    if websocket_response_billed(&message) {
                        break;
                    }
                }
            }
            ws.close(None).await.expect("close the socket");
            while ws.next().await.is_some() {}
        };
        tokio::time::timeout(std::time::Duration::from_secs(15), exchange)
            .await
            .expect("two turns within 15 s");
        let relay = tokio::time::timeout(std::time::Duration::from_secs(15), server_task)
            .await
            .expect("the relay ends with the socket")
            .expect("relay task");
        log.record("relay", &relay);

        let usage = hooks.usage.lock().expect("usage records").clone();
        let calls: Vec<_> = usage
            .iter()
            .map(|(capture, request, response)| {
                llm_api_call_data_with(capture, request, response, None)
            })
            .collect();
        log.record("usage calls", &calls);
        assert_eq!(
            calls.len(),
            2,
            "one usage record per served turn, none for the warm-up"
        );
        for (index, (call, (capture, _, _))) in calls.iter().zip(&usage).enumerate() {
            let turn = index as u64 + 1;
            assert_eq!(
                String::from_utf8_lossy(&call.usage_facts.request_id),
                format!("resp_turn{turn}"),
                "turn {turn}: its own response id, not the upgrade's request id"
            );
            assert_eq!(call.model_str().expect("model"), "gpt-5.5");
            assert_eq!(call.input_tokens, 100 * turn);
            assert_eq!(call.output_tokens, turn);
            assert_eq!(capture.origin_host, "api.openai.com");
            assert_eq!(capture.path, "/v1/responses");
            assert!(
                capture.timing.request_started_at_ns > 0
                    && capture.timing.first_usage_at_ns >= capture.timing.request_started_at_ns,
                "turn {turn}: timed from its response.create: {:?}",
                capture.timing
            );
            assert!(
                call.usage_facts.window_headers_json.is_empty(),
                "turn {turn}: none of the socket's opening windows: {}",
                String::from_utf8_lossy(&call.usage_facts.window_headers_json)
            );
        }
    }

    /// LRC-AREQ8: with request fixtures asked for, the request log keeps each
    /// turn of a Responses WebSocket whole, as it keeps an HTTP inference
    /// request: one `request` record per served turn carrying its
    /// `response.create`, in order, and none for Codex's warm-up
    /// (`generate: false`). The SAC-M8 matrix reads Codex's requests from
    /// this log.
    #[tokio::test]
    async fn every_websocket_turn_reaches_the_request_log() {
        let mut log = TestLog::new("every_websocket_turn_reaches_the_request_log");
        let backend_url = spawn_codex_websocket_upstream().await;
        let dir = tempfile::tempdir().expect("request log dir");
        let request_log = dir.path().join("requests.jsonl");
        let mut context = plain_context();
        context.routes = Arc::new(HashMap::from([(
            "api.openai.com".to_string(),
            MitmRoute {
                upstream_base_url: backend_url.clone(),
                custom_backend_base_url: Some(backend_url),
            },
        )]));
        context.request_record_tee = Some(RequestRecordTee {
            recorder: crate::request_recorder::RequestRecorder::new(Some(
                request_log.to_string_lossy().to_string(),
            )),
            agent: "codex".to_string(),
            version: "0.167.1".to_string(),
        });

        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server_task = tokio::spawn(async move {
            let mut server_io = server_io;
            handle_http11_connection(&mut server_io, context).await
        });
        let exchange = async move {
            let (mut ws, _) =
                tokio_tungstenite::client_async("ws://api.openai.com/v1/responses", client_io)
                    .await
                    .expect("upgrade through the MITM");
            let creates = [
                serde_json::json!({"type": "response.create", "model": "gpt-5.5",
                    "input": [], "generate": false}),
                serde_json::json!({"type": "response.create", "model": "gpt-5.5",
                    "input": [{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "question 1"}]}],
                    "stream": true}),
                serde_json::json!({"type": "response.create", "model": "gpt-5.5",
                    "input": [{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "question 2"}]}],
                    "stream": true}),
            ];
            for create in creates {
                ws.send(WsMessage::Text(create.to_string())).await.expect("send turn");
                loop {
                    let message = ws.next().await.expect("turn event").expect("read turn event");
                    if websocket_turn_ended(&message) {
                        break;
                    }
                }
            }
            ws.close(None).await.expect("close the socket");
            while ws.next().await.is_some() {}
        };
        tokio::time::timeout(std::time::Duration::from_secs(15), exchange)
            .await
            .expect("three turns within 15 s");
        let relay = tokio::time::timeout(std::time::Duration::from_secs(15), server_task)
            .await
            .expect("the relay ends with the socket")
            .expect("relay task");
        log.record("relay", &relay);

        let text = std::fs::read_to_string(&request_log).expect("the request log");
        log.record("request log", &text);
        let records: Vec<serde_json::Value> = serde_json::Deserializer::from_str(&text)
            .into_iter::<serde_json::Value>()
            .collect::<std::result::Result<_, _>>()
            .expect("the request log parses");
        let questions: Vec<&str> = records
            .iter()
            .map(|record| {
                assert_eq!(record["type"], "request", "{record}");
                assert_eq!(record["agent"], "codex", "{record}");
                record["body"]
                    .pointer("/input/0/content/0/text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_else(|| panic!("a whole response.create: {record}"))
            })
            .collect();
        assert_eq!(
            questions,
            ["question 1", "question 2"],
            "one record per served turn, in order, none for the warm-up"
        );
    }

    /// A client that offers WebSocket subprotocols gets the one the upstream
    /// selected back in the relay's 101. Amp's thread socket offers `rivet,
    /// …` and fails its handshake when the 101 names none (SAC-M8, 2026-12-09:
    /// "WebSocket connection failed" through the capture); a tungstenite
    /// client fails the same way, so the upgrade itself is the assertion.
    #[allow(clippy::result_large_err)]
    #[tokio::test]
    async fn a_websocket_upgrade_carries_the_upstream_subprotocol() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
        let mut log = TestLog::new("a_websocket_upgrade_carries_the_upstream_subprotocol");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
        let address = listener.local_addr().expect("upstream address");
        tokio::spawn(async move {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let answer = |request: &Request, mut response: Response| {
                let offered = request
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                if offered.split(',').any(|protocol| protocol.trim() == "rivet") {
                    response
                        .headers_mut()
                        .insert("sec-websocket-protocol", HeaderValue::from_static("rivet"));
                }
                Ok(response)
            };
            if let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(socket, answer).await {
                while let Some(Ok(message)) = ws.next().await {
                    if message.is_text() && ws.send(message).await.is_err() {
                        return;
                    }
                }
            }
        });
        let upstream = format!("http://{address}");
        let mut context = plain_context();
        context.routes = Arc::new(HashMap::from([(
            "ampcode.com".to_string(),
            MitmRoute {
                upstream_base_url: upstream.clone(),
                custom_backend_base_url: None,
            },
        )]));
        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server_task = tokio::spawn(async move {
            let mut server_io = server_io;
            handle_http11_connection(&mut server_io, context).await
        });
        let exchange = async move {
            let mut request = "ws://ampcode.com/actors/gateway/threadActor/websocket/"
                .into_client_request()
                .expect("a client request");
            request.headers_mut().insert(
                "sec-websocket-protocol",
                HeaderValue::from_static("rivet, rivet_encoding.bare"),
            );
            let (mut ws, response) = tokio_tungstenite::client_async(request, client_io)
                .await
                .expect("the client accepts the relay's 101");
            let selected = response
                .headers()
                .get("sec-websocket-protocol")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            ws.send(WsMessage::Text("ping".into())).await.expect("send");
            let echo = ws.next().await.expect("an echo").expect("read the echo");
            ws.close(None).await.expect("close");
            while ws.next().await.is_some() {}
            (selected, echo)
        };
        let (selected, echo) = tokio::time::timeout(std::time::Duration::from_secs(15), exchange)
            .await
            .expect("the upgrade within 15 s");
        log.record("selected", &selected);
        assert_eq!(selected.as_deref(), Some("rivet"));
        assert_eq!(echo.to_text().expect("text"), "ping");
        let relay = tokio::time::timeout(std::time::Duration::from_secs(15), server_task)
            .await
            .expect("the relay ends with the socket")
            .expect("relay task");
        log.record("relay", &relay);
    }

    /// The relay echoes the upstream's subprotocol only when the client
    /// offered it, in any of its `Sec-WebSocket-Protocol` lines.
    #[test]
    fn only_an_offered_websocket_subprotocol_is_echoed() {
        let selected = |client: &[(&str, &str)], upstream: Option<&'static str>| {
            let client: Vec<(String, String)> = client
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            let mut headers = http::HeaderMap::new();
            if let Some(protocol) = upstream {
                headers.insert(
                    http::header::SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static(protocol),
                );
            }
            let mut response = http::Response::new(());
            copy_selected_websocket_subprotocol(&client, &headers, &mut response);
            response
                .headers()
                .get(http::header::SEC_WEBSOCKET_PROTOCOL)
                .map(|value| value.to_str().unwrap().to_string())
        };
        let offered = [("Sec-WebSocket-Protocol", "rivet, rivet_encoding.bare")];
        assert_eq!(selected(&offered, Some("rivet")).as_deref(), Some("rivet"));
        assert_eq!(
            selected(
                &[
                    ("sec-websocket-protocol", "a"),
                    ("Sec-WebSocket-Protocol", "rivet")
                ],
                Some("rivet")
            )
            .as_deref(),
            Some("rivet")
        );
        assert_eq!(selected(&offered, Some("other")), None, "not offered");
        assert_eq!(selected(&[], Some("rivet")), None, "nothing offered");
        assert_eq!(selected(&offered, None), None, "nothing selected");
    }

    #[test]
    fn llm_api_call_data_reads_openai_responses_sse_completed_usage() {
        let mut capture = test_capture();
        capture.path = "/v1/responses".to_string();
        let request = br#"{"model":"gpt-4o","input":[{"role":"user","content":"hi"}]}"#;
        let response = br#"event: response.created
data: {"type":"response.created","response":{"id":"resp_1","status":"in_progress"}}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":23,"output_tokens":17,"total_tokens":40}}}

"#;

        let data = llm_api_call_data(&capture, request, response);

        assert_eq!(data.input_tokens, 23);
        assert_eq!(data.output_tokens, 17);
        let usage: serde_json::Value =
            serde_json::from_slice(&data.raw_usage_json).expect("raw usage json");
        assert_eq!(usage["total_tokens"], 40);
    }

    #[test]
    fn llm_api_call_data_reads_grok_xai_responses_usage() {
        let mut capture = test_capture();
        capture.origin_host = "api.x.ai".to_string();
        capture.upstream_url = "https://api.x.ai/v1/responses".to_string();
        capture.path = "/v1/responses".to_string();
        let request = br#"{
            "model": "grok-build",
            "input": [
                {"role": "user", "content": "write a file"},
                {"type": "function_call_output", "call_id": "grok-write-1", "output": "ok"}
            ]
        }"#;
        let response = br#"{
            "id": "resp_grok_usage",
            "object": "response",
            "model": "grok-build",
            "output": [
                {"type": "message", "content": [{"type": "output_text", "text": "done"}]}
            ],
            "usage": {
                "prompt_tokens": 31,
                "completion_tokens": 12,
                "total_tokens": 43
            }
        }"#;

        let data = llm_api_call_data(&capture, request, response);

        assert_eq!(data.model_str().expect("model"), "grok-build");
        assert_eq!(data.message_count, 2);
        assert_eq!(data.input_tokens, 31);
        assert_eq!(data.output_tokens, 12);
        let usage: serde_json::Value =
            serde_json::from_slice(&data.raw_usage_json).expect("raw usage json");
        assert_eq!(usage["total_tokens"], 43);
    }

    #[test]
    fn inference_classifier_recognizes_codex_subscription_endpoint() {
        assert!(is_known_llm_inference_endpoint(
            "chatgpt.com",
            "POST",
            "/backend-api/codex/responses"
        ));
        assert!(is_known_llm_inference_endpoint(
            "chatgpt.com",
            "GET",
            "/backend-api/codex/responses"
        ));
        assert!(!is_known_llm_inference_endpoint(
            "chatgpt.com",
            "GET",
            "/backend-api/accounts/check"
        ));
    }

    #[test]
    fn inference_classifier_recognizes_grok_xai_endpoints() {
        for (host, path) in [
            ("cli-chat-proxy.grok.com", "/v1/chat/completions"),
            ("cli-chat-proxy.grok.com", "/v1/responses"),
            ("cli-chat-proxy.grok.com", "/responses"),
            ("cli-chat-proxy.grok.com", "/rpc/chat/completions"),
            ("api.x.ai", "/v1/chat/completions"),
            ("api.x.ai", "/api/v1/responses"),
        ] {
            assert!(
                is_known_llm_inference_endpoint(host, "POST", path),
                "{host} {path} should be classified as Grok/xAI inference"
            );
        }

        assert!(is_known_llm_inference_endpoint(
            "api.x.ai",
            "GET",
            "/responses/resp_123/events"
        ));
        assert!(!is_known_llm_inference_endpoint(
            "auth.x.ai",
            "POST",
            "/oauth/token"
        ));
        assert!(!is_known_llm_inference_endpoint(
            "cli-chat-proxy.grok.com",
            "GET",
            "/v1/models"
        ));
    }

    #[test]
    fn inference_classifier_recognizes_minimax_anthropic_endpoints() {
        for host in ["api.minimax.io", "api.minimaxi.com"] {
            for path in ["/anthropic/v1/messages", "/v1/chat/completions"] {
                assert!(
                    is_known_llm_inference_endpoint(host, "POST", path),
                    "{host} {path} should be classified as MiniMax inference"
                );
            }
            assert!(!is_known_llm_inference_endpoint(
                host,
                "GET",
                "/anthropic/v1/messages"
            ));
            assert!(!is_known_llm_inference_endpoint(
                host,
                "POST",
                "/anthropic/v1/models"
            ));
        }
        // The `/anthropic` prefix is MiniMax's mount, not a generic one.
        assert!(!is_known_llm_inference_endpoint(
            "api.example.com",
            "POST",
            "/anthropic/v1/messages"
        ));
        // Account and agent-service hosts are forwarded, never inference.
        assert!(!is_known_llm_inference_endpoint(
            "account.minimax.io",
            "POST",
            "/anthropic/v1/messages"
        ));
    }

    /// RA-Cursor (ACP): `cursor-agent acp`'s `session/new` runs
    /// `initSharedServices()`, which calls the cursor `aiserver.v1.*` /
    /// `agent.v1.*` Connect-RPC bootstrap services. These MUST classify as
    /// inference endpoints so they route to the cursor_proto mock backend (not the
    /// real api2.cursor.sh upstream, which 401s under a mock token → `session/new`
    /// fails "Failed to initialize session services"). The tool wire
    /// (RunSSE/BidiAppend/StreamChat) still classifies too.
    #[test]
    fn inference_classifier_routes_all_cursor_service_endpoints_to_backend() {
        for path in [
            // ACP-mode bootstrap (initSharedServices) — previously went upstream.
            "/aiserver.v1.DashboardService/GetMe",
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            "/aiserver.v1.AiService/GetUsableModels",
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            "/aiserver.v1.AnalyticsService/BootstrapStatsig",
            "/aiserver.v1.AnalyticsService/TrackEvents",
            // The tool/inference wire.
            "/agent.v1.AgentService/RunSSE",
            "/aiserver.v1.BidiService/BidiAppend",
        ] {
            assert!(
                is_known_llm_inference_endpoint("api2.cursor.sh", "POST", path),
                "cursor {path} must route to the mock backend"
            );
        }
        // Non-cursor-service POSTs on a cursor host stay upstream (no over-capture).
        assert!(!is_known_llm_inference_endpoint(
            "api2.cursor.sh",
            "POST",
            "/auth/full_stripe_profile"
        ));
        // Only cursor hosts get the broad service routing.
        assert!(!is_known_llm_inference_endpoint(
            "api.openai.com",
            "POST",
            "/aiserver.v1.DashboardService/GetMe"
        ));
    }

    #[test]
    fn custom_backend_routing_rewrites_absolute_form_targets() {
        let route = MitmRoute {
            upstream_base_url: "https://api.openai.com".to_string(),
            custom_backend_base_url: Some("http://127.0.0.1:18081".to_string()),
        };

        let (url, is_inference) = upstream_url_for_request(
            &route,
            "api.openai.com",
            "POST",
            "https://api.openai.com/v1/responses?trace=1",
        )
        .expect("upstream url");

        assert!(is_inference);
        assert_eq!(url.as_str(), "http://127.0.0.1:18081/v1/responses?trace=1");
    }

    #[test]
    fn antigravity_bootstrap_routes_to_backend_without_becoming_inference() {
        let mut log = TestLog::new("antigravity_backend_support_routing");
        let route = MitmRoute {
            upstream_base_url: "https://cloudcode-pa.googleapis.com".to_string(),
            custom_backend_base_url: Some("http://127.0.0.1:18081".to_string()),
        };

        for path in [
            "/v1internal:loadCodeAssist",
            "/v1internal:retrieveUserQuotaSummary",
            "/v1internal:fetchAvailableModels",
            "/v1internal:fetchUserInfo",
            "/v1internal:fetchAdminControls",
            "/v1internal:setUserSettings",
            "/v1internal:listExperiments",
            "/v1internal:writeTrajectoryAcls",
            "/v1internal:recordCodeAssistMetrics",
        ] {
            assert!(
                is_known_llm_backend_support_endpoint("cloudcode-pa.googleapis.com", "POST", path),
                "missing AntiGravity bootstrap classification for {path}; log={}",
                log.path.display()
            );
            assert!(
                !is_known_llm_inference_endpoint("cloudcode-pa.googleapis.com", "POST", path),
                "bootstrap call must not be recorded as inference: {path}; log={}",
                log.path.display()
            );
        }

        let (url, is_inference) = upstream_url_for_request(
            &route,
            "cloudcode-pa.googleapis.com",
            "POST",
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist?trace=1",
        )
        .expect("bootstrap upstream URL");
        log.record("bootstrap_url", &url);
        assert!(!is_inference);
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:18081/v1internal:loadCodeAssist?trace=1"
        );

        assert!(is_known_llm_inference_endpoint(
            "cloudcode-pa.googleapis.com",
            "POST",
            "/v1internal:streamGenerateContent?alt=sse"
        ));
        assert!(is_known_llm_backend_support_endpoint(
            "oauth2.googleapis.com",
            "POST",
            "/token"
        ));

        for (host, method, path) in [
            ("www.googleapis.com", "GET", "/oauth2/v2/userinfo"),
            (
                "antigravity-unleash.goog",
                "GET",
                "/api/client/features?project=antigravity",
            ),
            ("antigravity-unleash.goog", "POST", "/api/client/register"),
            ("antigravity-unleash.goog", "POST", "/api/client/metrics"),
        ] {
            assert!(
                is_known_llm_backend_support_endpoint(host, method, path),
                "missing hermetic AntiGravity bootstrap route for {method} {host}{path}; log={}",
                log.path.display()
            );
        }
    }

    #[test]
    fn llm_api_call_data_detects_gemini_tool_calls_with_path_context() {
        let mut capture = test_capture();
        capture.path = "/v1beta/models/gemini-test:generateContent".to_string();
        let request = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
        let response = br#"{
            "candidates": [{
                "content": {
                    "parts": [{
                        "functionCall": {
                            "id": "gemini-tool-1",
                            "name": "write_file",
                            "args": {"file_path": "demo.txt"}
                        }
                    }]
                }
            }],
            "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 2}
        }"#;

        let data = llm_api_call_data(&capture, request, response);

        assert_eq!(data.model_str().expect("model"), "gemini-test");
        assert_eq!(data.message_count, 1);
        assert!(data.has_tool_calls);
        assert_eq!(data.input_tokens, 1);
        assert_eq!(data.output_tokens, 2);
    }

    #[test]
    fn llm_api_call_data_decodes_antigravity_cloud_code_envelopes() {
        let mut log = TestLog::new("antigravity_cloud_code_capture");
        let mut capture = test_capture();
        capture.origin_host = "cloudcode-pa.googleapis.com".to_string();
        capture.path = "/v1internal:streamGenerateContent?alt=sse".to_string();
        let request = br#"{
            "model": "agent-harbor-test",
            "request": {
                "contents": [{"role":"user","parts":[{"text":"hi"}]}]
            }
        }"#;
        let response = br#"data: {"response":{"candidates":[{"content":{"parts":[{"functionCall":{"id":"agy-tool-1","name":"write_file","args":{"file_path":"demo.txt"}}}]}}],"usageMetadata":{"promptTokenCount":17,"candidatesTokenCount":5,"totalTokenCount":22}},"traceId":"","metadata":{}}

"#;

        let data = llm_api_call_data(&capture, request, response);
        log.record("model", &data.model_str());
        log.record("message_count", &data.message_count);
        log.record("has_tool_calls", &data.has_tool_calls);
        log.record("input_tokens", &data.input_tokens);
        log.record("output_tokens", &data.output_tokens);

        assert_eq!(data.model_str().expect("model"), "agent-harbor-test");
        assert_eq!(data.message_count, 1);
        assert!(data.has_tool_calls);
        assert_eq!(data.input_tokens, 17);
        assert_eq!(data.output_tokens, 5);
    }

    #[test]
    fn llm_api_call_data_counts_cursor_runsse_as_single_message() {
        let mut capture = test_capture();
        capture.origin_host = "api2.cursor.sh".to_string();
        capture.path = "/agent.v1.AgentService/RunSSE".to_string();

        let data = llm_api_call_data(
            &capture,
            &test_cursor_run_request_body("cursor-request"),
            b"",
        );

        assert_eq!(data.message_count, 1);
    }

    #[test]
    fn llm_api_call_data_estimates_cursor_runsse_output_tokens() {
        let mut capture = test_capture();
        capture.origin_host = "api2.cursor.sh".to_string();
        capture.path = "/agent.v1.AgentService/RunSSE".to_string();

        let response = crate::cursor_proto::encode_connect_frame(
            0x00,
            &crate::cursor_proto::encode_agent_text_delta("hello cursor"),
        );
        let data = llm_api_call_data(
            &capture,
            &test_cursor_run_request_body("cursor-request"),
            &response,
        );

        assert!(data.output_tokens > 0);
    }

    #[test]
    fn llm_api_call_data_merges_stream_usage_chunks() {
        let request = br#"{"model":"claude-test","messages":[{"role":"user","content":"hi"}]}"#;
        let response = br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":4}}}

event: message_delta
data: {"type":"message_delta","usage":{"output_tokens":3}}

data: [DONE]
"#;

        let data = llm_api_call_data(&test_capture(), request, response);
        assert_eq!(data.input_tokens, 10);
        assert_eq!(data.output_tokens, 3);

        let usage: serde_json::Value =
            serde_json::from_slice(&data.raw_usage_json).expect("raw usage json");
        assert_eq!(usage["input_tokens"], 10);
        assert_eq!(usage["cache_read_input_tokens"], 4);
        assert_eq!(usage["output_tokens"], 3);
    }

    #[test]
    fn emit_mitm_events_reuses_expected_tool_metadata_for_tool_results() {
        let (tx, mut rx) = broadcast::channel(8);
        let expected_tools = Arc::new(Mutex::new(HashMap::new()));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let capture = test_capture();
        let request = br#"{"model":"claude-test","messages":[{"role":"user","content":"write"}]}"#;
        let response = br#"{
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_write",
                    "name": "write_file",
                    "input": {"file_path": "demo.txt"}
                }
            ],
            "usage": {"input_tokens": 1, "output_tokens": 2}
        }"#;

        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            request,
            response,
        );
        match rx.try_recv().expect("expected event") {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(data.tool_name_str().expect("tool name"), "write_file");
                assert_eq!(data.tool_use_id_str().expect("tool id"), "toolu_write");
                assert!(data.may_modify_fs);
            }
            other => panic!("expected Event, got {other:?}"),
        }
        let _ = rx.try_recv().expect("llm api call event");

        let tool_result_request = br#"{
            "model": "claude-test",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_write",
                            "content": "ok"
                        }
                    ]
                }
            ]
        }"#;
        emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture.path,
            tool_result_request,
        );
        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            tool_result_request,
            br#"{"content":[]}"#,
        );

        match rx.try_recv().expect("tool result event") {
            ExpectedEventRequest::ToolResult(data) => {
                assert_eq!(data.tool_name_str().expect("tool name"), "write_file");
                assert_eq!(data.tool_use_id_str().expect("tool id"), "toolu_write");
                assert!(data.may_modify_fs);
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    fn emit_mitm_events_replays_early_grok_responses_tool_result_by_call_id() {
        let (tx, mut rx) = broadcast::channel(8);
        let expected_tools = Arc::new(Mutex::new(HashMap::new()));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let mut capture = test_capture();
        capture.origin_host = "cli-chat-proxy.grok.com".to_string();
        capture.upstream_url = "https://cli-chat-proxy.grok.com/v1/responses".to_string();
        capture.path = "/v1/responses".to_string();
        let request =
            br#"{"model":"grok-build","input":[{"role":"user","content":"write strings"}]}"#;
        let response = br#"{
            "id": "resp_grok_tool",
            "object": "response",
            "model": "grok-build",
            "output": [
                {
                    "type": "function_call",
                    "call_id": "grok-write-strings",
                    "name": "write",
                    "arguments": "{\"path\":\"src/strings.rs\"}"
                }
            ],
            "usage": {"input_tokens": 10, "output_tokens": 4, "total_tokens": 14}
        }"#;

        let tool_result_request = br#"{
            "model": "grok-build",
            "input": [
                {
                    "type": "function_call_output",
                    "call_id": "grok-write-strings",
                    "output": "File written"
                }
            ]
        }"#;
        emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture.path,
            tool_result_request,
        );
        assert!(
            rx.try_recv().is_err(),
            "result must wait for response-side tool metadata"
        );

        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            request,
            response,
        );

        match rx.try_recv().expect("expected event") {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(data.tool_name_str().expect("tool name"), "write");
                assert_eq!(
                    data.tool_use_id_str().expect("tool id"),
                    "grok-write-strings"
                );
                assert!(data.may_modify_fs);
            }
            other => panic!("expected Event, got {other:?}"),
        }
        match rx.try_recv().expect("tool result event") {
            ExpectedEventRequest::ToolResult(data) => {
                assert_eq!(data.tool_name_str().expect("tool name"), "write");
                assert_eq!(
                    data.tool_use_id_str().expect("tool id"),
                    "grok-write-strings"
                );
                assert!(data.may_modify_fs);
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        assert!(
            matches!(
                rx.try_recv().expect("llm api call event"),
                ExpectedEventRequest::LlmApiCall(_)
            ),
            "LLM call must follow the correlated tool boundary"
        );
    }

    #[test]
    fn emit_mitm_events_suppresses_grok_session_title_expected_event() {
        let (tx, mut rx) = broadcast::channel(8);
        let expected_tools = Arc::new(Mutex::new(HashMap::new()));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let mut capture = test_capture();
        capture.origin_host = "api.x.ai".to_string();
        capture.upstream_url = "https://api.x.ai/v1/responses".to_string();
        capture.path = "/v1/responses".to_string();
        let request = br#"{
            "model": "grok-build",
            "stream": true,
            "tool_choice": {"type": "function", "name": "session_title"},
            "tools": [
                {"type": "function", "name": "session_title", "parameters": {"type": "object"}}
            ],
            "input": [
                {"type": "message", "role": "user", "content": "title this session"}
            ]
        }"#;
        let response = br#"event: response.output_item.done
data: {"type":"response.output_item.done","response_id":"resp_title","output_index":0,"item":{"type":"function_call","id":"fc_title","call_id":"call_title","name":"session_title","arguments":"{\"session_title\":\"Test session\"}","status":"completed"}}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_title","object":"response","status":"completed","output":[{"type":"function_call","id":"fc_title","call_id":"call_title","name":"session_title","arguments":"{\"session_title\":\"Test session\"}","status":"completed"}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}

data: [DONE]
"#;

        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            request,
            response,
        );

        match rx.try_recv().expect("llm api call event") {
            ExpectedEventRequest::LlmApiCall(data) => {
                // EP14: the provider host has its own field; the session field carries
                // the AH session, which this capture was not given.
                assert_eq!(data.provider_host.as_slice(), b"api.x.ai");
                assert!(data.session_id.is_empty());
                assert_eq!(data.model_str().expect("model"), "grok-build");
            }
            other => panic!("session_title should only emit LlmApiCall, got {other:?}"),
        }
        assert!(
            rx.try_recv().is_err(),
            "session_title utility must not register a pending expected tool event"
        );
        assert!(
            expected_tools.lock().expect("expected tools").is_empty(),
            "session_title utility must not be available for later tool-result correlation"
        );
    }

    fn test_proto_key(out: &mut Vec<u8>, field: u32, wire_type: u8) {
        test_proto_varint(out, (u64::from(field) << 3) | u64::from(wire_type));
    }

    fn test_proto_varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn test_proto_len(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
        test_proto_key(out, field, 2);
        test_proto_varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }

    fn test_proto_string(out: &mut Vec<u8>, field: u32, value: &str) {
        test_proto_len(out, field, value.as_bytes());
    }

    fn test_cursor_run_request_body(request_id: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        test_proto_string(&mut payload, 1, request_id);
        crate::cursor_proto::encode_connect_frame(0x00, &payload)
    }

    fn test_cursor_write_success_append_body(
        request_id: &str,
        exec_id: u32,
        path: &str,
    ) -> Vec<u8> {
        let mut success = Vec::new();
        test_proto_string(&mut success, 1, path);

        let mut write_result = Vec::new();
        test_proto_len(&mut write_result, 1, &success);

        let mut exec_client = Vec::new();
        test_proto_key(&mut exec_client, 1, 0);
        test_proto_varint(&mut exec_client, u64::from(exec_id));
        test_proto_len(&mut exec_client, 3, &write_result);

        let mut client_message = Vec::new();
        test_proto_len(&mut client_message, 2, &exec_client);

        let hex = client_message.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let mut append = Vec::new();
        test_proto_string(&mut append, 1, &hex);
        let mut wrapped_request_id = Vec::new();
        test_proto_string(&mut wrapped_request_id, 1, request_id);
        test_proto_len(&mut append, 2, &wrapped_request_id);
        test_proto_key(&mut append, 3, 0);
        test_proto_varint(&mut append, 1);
        crate::cursor_proto::encode_connect_frame(0x00, &append)
    }

    #[test]
    fn emit_mitm_events_correlates_cursor_write_result_by_request_and_exec_id() {
        let (tx, mut rx) = broadcast::channel(8);
        let expected_tools = Arc::new(Mutex::new(HashMap::new()));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let mut capture = test_capture();
        capture.origin_host = "api2.cursor.sh".to_string();
        capture.path = "/agent.v1.AgentService/RunSSE".to_string();

        let command = crate::cursor_proto::CursorWriteCommand {
            exec_id: 7,
            tool_call_id: "cursor-write-test".to_string(),
            tool_name: "write_file".to_string(),
            path: "test.txt".to_string(),
            file_text: "hello cursor".to_string(),
            expected_args: serde_json::json!({
                "path": "test.txt",
                "file_text": "hello cursor",
            }),
        };
        let mut response = Vec::new();
        response.extend(crate::cursor_proto::encode_connect_frame(
            0x00,
            &crate::cursor_proto::encode_agent_write_command(&command),
        ));

        let run_request = test_cursor_run_request_body("cursor-request");
        emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture.path,
            &run_request,
        );
        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            &run_request,
            &response,
        );

        match rx.try_recv().expect("cursor expected event") {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(
                    data.tool_use_id_str().expect("tool id"),
                    "cursor-write-test"
                );
                assert_eq!(data.tool_name_str().expect("tool name"), "write_file");
                assert!(data.may_modify_fs);
            }
            other => panic!("expected Event, got {other:?}"),
        }
        let _ = rx.try_recv().expect("llm api call event");

        capture.path = "/aiserver.v1.BidiService/BidiAppend".to_string();
        let append_request = test_cursor_write_success_append_body("cursor-request", 7, "test.txt");
        emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture.path,
            &append_request,
        );
        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            &append_request,
            b"",
        );

        match rx.try_recv().expect("cursor tool result event") {
            ExpectedEventRequest::ToolResult(data) => {
                assert_eq!(
                    data.tool_use_id_str().expect("tool id"),
                    "cursor-write-test"
                );
                assert_eq!(data.tool_name_str().expect("tool name"), "write_file");
                assert!(data.may_modify_fs);
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    fn emit_mitm_events_completes_cursor_write_when_result_arrives_before_runsse() {
        let (tx, mut rx) = broadcast::channel(8);
        let expected_tools = Arc::new(Mutex::new(HashMap::new()));
        let completed_tools = Arc::new(Mutex::new(HashSet::new()));
        let mut capture = test_capture();
        capture.origin_host = "api2.cursor.sh".to_string();
        capture.path = "/aiserver.v1.BidiService/BidiAppend".to_string();

        let append_request = test_cursor_write_success_append_body("cursor-request", 7, "test.txt");
        emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture.path,
            &append_request,
        );
        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            &append_request,
            b"",
        );
        assert!(
            rx.try_recv().is_err(),
            "cursor write-result BidiAppend must not emit an LlmRequest"
        );

        capture.path = "/agent.v1.AgentService/RunSSE".to_string();
        let command = crate::cursor_proto::CursorWriteCommand {
            exec_id: 7,
            tool_call_id: "cursor-write-test".to_string(),
            tool_name: "write_file".to_string(),
            path: "test.txt".to_string(),
            file_text: "hello cursor".to_string(),
            expected_args: serde_json::json!({
                "path": "test.txt",
                "file_text": "hello cursor",
            }),
        };
        let response = crate::cursor_proto::encode_connect_frame(
            0x00,
            &crate::cursor_proto::encode_agent_write_command(&command),
        );

        let run_request = test_cursor_run_request_body("cursor-request");
        emit_mitm_request_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture.path,
            &run_request,
        );
        emit_mitm_events(
            &tx,
            &expected_tools,
            &completed_tools,
            &capture,
            &run_request,
            &response,
        );

        match rx.try_recv().expect("cursor expected event") {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(
                    data.tool_use_id_str().expect("tool id"),
                    "cursor-write-test"
                );
            }
            other => panic!("expected Event, got {other:?}"),
        }
        match rx.try_recv().expect("deferred cursor tool result event") {
            ExpectedEventRequest::ToolResult(data) => {
                assert_eq!(
                    data.tool_use_id_str().expect("tool id"),
                    "cursor-write-test"
                );
                assert_eq!(data.tool_name_str().expect("tool name"), "write_file");
                assert!(data.may_modify_fs);
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn read_http11_request_decodes_chunked_body() {
        let raw = b"POST /v1/messages HTTP/1.1\r\nhost: api.test.local\r\ntransfer-encoding: chunked\r\n\r\n4\r\nWiki\r\n5;ext=value\r\npedia\r\n0\r\nx-trailer: ignored\r\n\r\n";
        let mut reader = std::io::Cursor::new(raw.to_vec());

        let request = read_http11_request(&mut reader).await.unwrap();

        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "/v1/messages");
        assert_eq!(request.host, "api.test.local");
        assert_eq!(request.body, b"Wikipedia");
    }

    /// RLP-AREQ9: a gRPC client's `te: trailers` reaches the upstream; any
    /// other `TE` stays hop-by-hop.
    #[test]
    fn te_trailers_is_the_one_te_forwarded() {
        assert!(is_te_trailers("te", "trailers"));
        assert!(is_te_trailers("TE", " Trailers "));
        assert!(!is_te_trailers("te", "gzip"));
        assert!(!is_te_trailers("te", "trailers, deflate"));
        assert!(!is_te_trailers("trailer", "trailers"));
        assert!(!should_forward_request_header("te"));
    }

    #[test]
    fn request_header_forwarding_drops_http2_pseudo_headers() {
        assert!(!should_forward_request_header(":authority"));
        assert!(!should_forward_request_header(":method"));
        assert!(should_forward_request_header("x-goog-api-client"));
    }

    /// OpenTelemetry M1: no trace-context header — Agent Harbor's internal
    /// `ah-traceparent` pair or the agent's own W3C pair — leaves the MITM
    /// for the provider, on the HTTP or the WebSocket path
    /// (`specs/OpenTelemetry-Observability-Export.md` § "Trace Context
    /// Isolation from Upstream LLM Providers").
    #[test]
    fn request_header_forwarding_drops_trace_context_headers() {
        for header in [
            "ah-traceparent",
            "AH-TraceParent",
            "ah-tracestate",
            "traceparent",
            "Traceparent",
            "tracestate",
        ] {
            assert!(!should_forward_request_header(header), "{header}");
            assert!(!should_forward_websocket_request_header(header), "{header}");
        }
        // Positive control: ordinary agent headers still pass.
        assert!(should_forward_request_header("x-request-id"));
        assert!(should_forward_websocket_request_header("x-request-id"));
    }

    #[test]
    fn upstream_url_preserves_origin_form_paths_with_colons() {
        let url = upstream_url(
            "https://cloudcode-pa.googleapis.com",
            "/v1internal:loadCodeAssist",
        )
        .unwrap();

        assert_eq!(
            url.as_str(),
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );
    }

    // ---- M5 follow-up: gzip/deflate Content-Encoding handling -----------------

    /// Decision Q116: a buffered fault body is classified on its decoded
    /// content and passed on as the provider's bytes. Several
    /// `content-encoding` lines form one list; an undecodable body is empty
    /// content (it matches no rule), and the response still carries it.
    #[tokio::test]
    async fn a_fault_body_is_classified_decoded_and_passed_on_encoded() {
        use std::io::Write as _;
        let plain = br#"{"type":"error","error":{"message":"OAuth authentication is currently not allowed for this organization."}}"#;
        let gzip_then_zstd = {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(plain).unwrap();
            zstd::stream::encode_all(&encoder.finish().unwrap()[..], 3).unwrap()
        };
        let mut response = http::Response::new(reqwest::Body::from(gzip_then_zstd.clone()));
        *response.status_mut() = http::StatusCode::FORBIDDEN;
        response
            .headers_mut()
            .append("content-encoding", HeaderValue::from_static("gzip"));
        response
            .headers_mut()
            .append("content-encoding", HeaderValue::from_static("zstd"));
        let (passed_on, content) =
            buffer_fault_body(reqwest::Response::from(response)).await.unwrap();
        assert_eq!(content.as_deref(), Some(&plain[..]));
        assert_eq!(
            passed_on.headers().get_all("content-encoding").iter().count(),
            2
        );
        assert_eq!(
            passed_on.bytes().await.unwrap().as_ref(),
            &gzip_then_zstd[..]
        );

        let mut corrupt = http::Response::new(reqwest::Body::from(&b"not brotli"[..]));
        corrupt.headers_mut().insert("content-encoding", HeaderValue::from_static("br"));
        let (passed_on, content) =
            buffer_fault_body(reqwest::Response::from(corrupt)).await.unwrap();
        assert_eq!(content.as_deref(), Some(&b""[..]));
        assert_eq!(passed_on.bytes().await.unwrap().as_ref(), b"not brotli");
    }

    /// Decision Q116: a body the proxy rewrites is written from the decoded
    /// content, so it is passed on without the provider's coding; a rewrite
    /// of headers alone keeps the provider's bytes and coding.
    #[test]
    fn a_rewritten_fault_body_drops_the_providers_coding() {
        let encoded = |headers_only: bool| {
            let mut response = http::Response::new(reqwest::Body::from(&b"\x1b\x00"[..]));
            response
                .headers_mut()
                .insert("content-encoding", HeaderValue::from_static("br"));
            PassOnRewrite {
                headers: vec![(http::header::RETRY_AFTER, HeaderValue::from(5_u64))],
                body: (!headers_only).then(|| b"{}".to_vec()),
            }
            .apply(reqwest::Response::from(response))
        };
        let rewritten = encoded(false);
        assert!(rewritten.headers().get("content-encoding").is_none());
        assert_eq!(rewritten.headers()["retry-after"], "5");
        let headers_only = encoded(true);
        assert_eq!(headers_only.headers()["content-encoding"], "br");
    }

    /// `BodyCodec::from_header` classifies only the single-step codings the
    /// rewriting stages re-apply; identity / other / stacked codings are not.
    #[test]
    fn body_codec_classifies_content_encoding() {
        assert_eq!(BodyCodec::from_header(Some("gzip")), Some(BodyCodec::Gzip));
        assert_eq!(BodyCodec::from_header(Some("GZIP")), Some(BodyCodec::Gzip));
        assert_eq!(
            BodyCodec::from_header(Some(" x-gzip ")),
            Some(BodyCodec::Gzip)
        );
        assert_eq!(
            BodyCodec::from_header(Some("deflate")),
            Some(BodyCodec::Deflate)
        );
        assert_eq!(BodyCodec::from_header(Some("identity")), None);
        assert_eq!(BodyCodec::from_header(Some("br")), None);
        assert_eq!(BodyCodec::from_header(Some("zstd")), None);
        // Stacked list: not re-applied by a rewriting stage.
        assert_eq!(BodyCodec::from_header(Some("gzip, br")), None);
        assert_eq!(BodyCodec::from_header(Some("")), None);
        assert_eq!(BodyCodec::from_header(None), None);
    }

    /// What a stage re-applies with `BodyCodec::encode` decodes back with the
    /// proxy's one decoder, under the coding's own header name.
    #[test]
    fn body_codec_encode_decodes_with_the_shared_decoder() {
        let payload = br#"{"messages":[{"role":"user","content":"hello world payload"}]}"#;
        for (codec, name) in [(BodyCodec::Gzip, "gzip"), (BodyCodec::Deflate, "deflate")] {
            let encoded = codec.encode(payload).unwrap();
            assert_ne!(
                encoded.as_slice(),
                payload.as_slice(),
                "{codec:?}: not compressed"
            );
            let decoded = crate::content_coding::decode_content_coding(
                Some(name),
                &encoded,
                MAX_DECODED_REQUEST_BODY_BYTES,
            )
            .unwrap();
            assert_eq!(decoded.as_ref(), payload, "{codec:?}: round-trip mismatch");
        }
    }

    /// A rewriting stage reads a body only in a coding it re-applies: a
    /// `zstd` body is left to the stage as unreadable (forwarded untouched),
    /// a `gzip` one is decoded, an uncoded one is read as it is.
    #[test]
    fn decode_request_body_reads_only_codings_a_stage_reapplies() {
        let payload = br#"{"model":"m"}"#;
        let headers = |coding: &str| vec![("content-encoding".to_string(), coding.to_string())];
        let gzipped = BodyCodec::Gzip.encode(payload).unwrap();
        let (codec, decoded) = decode_request_body(&headers("gzip"), &gzipped).unwrap();
        assert_eq!(
            (codec, decoded.as_ref()),
            (Some(BodyCodec::Gzip), payload.as_slice())
        );
        let zstd = zstd::stream::encode_all(payload.as_slice(), 3).unwrap();
        assert!(decode_request_body(&headers("zstd"), &zstd).is_none());
        let (codec, decoded) = decode_request_body(&[], payload).unwrap();
        assert_eq!((codec, decoded.as_ref()), (None, payload.as_slice()));
        assert!(decode_request_body(&headers("gzip"), b"\x00\x01not gzip").is_none());
    }

    /// A body forwarded uncoded after shielding loses every
    /// `Content-Encoding` and declares its own length; other headers stay.
    #[test]
    fn declare_uncoded_request_body_drops_the_coding_and_sets_the_length() {
        let mut headers = vec![
            ("Content-Encoding".to_string(), "gzip".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
            ("Content-Length".to_string(), "12".to_string()),
            ("content-encoding".to_string(), "zstd".to_string()),
        ];
        declare_uncoded_request_body(&mut headers, 345);
        assert_eq!(
            headers,
            vec![
                ("content-type".to_string(), "application/json".to_string()),
                ("Content-Length".to_string(), "345".to_string()),
            ]
        );
        // An HTTP/2 request may carry no length; one is declared.
        let mut headers = vec![("content-encoding".to_string(), "br".to_string())];
        declare_uncoded_request_body(&mut headers, 7);
        assert_eq!(
            headers,
            vec![("content-length".to_string(), "7".to_string())]
        );
    }

    fn shield_context_with_runtime(
        runtime: crate::request_shield::RequestShieldRuntime,
    ) -> MitmProxyContext {
        MitmProxyContext {
            request_shield_runtime: Some(Arc::new(runtime)),
            ..plain_context()
        }
    }

    /// A context with no routes, no hooks and nothing observing it.
    fn plain_context() -> MitmProxyContext {
        MitmProxyContext {
            routes: Arc::new(HashMap::new()),
            http_client: reqwest::Client::new(),
            upstream_ca_cert_path: None,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            expected_tools: Arc::new(Mutex::new(HashMap::new())),
            completed_tools: Arc::new(Mutex::new(HashSet::new())),
            consumed_codex_collaboration_messages: Arc::new(Mutex::new(HashMap::new())),
            allowlist: None,
            plaintext_recorder: None,
            credential_broker: None,
            request_record_tee: None,
            cost_capture: Arc::new(CostCapture::new(CaptureAttribution::default())),
            account_cache: AccountCacheCapture::default(),
            monitor_bootstrap: None,
            manager_feed: None,
            prefix_normalization: None,
            pin_upstream_origin: false,
            tunnel_host: None,
            spend_gate: None,
            notification_injector: None,
            question_rewriter: None,
            recorded_notes: None,
            upstream_hooks: None,
            collection_mode: None,
            overload_policy: crate::overload::OverloadPolicy::default(),
            overload_sequences: crate::overload_sequence::OverloadHoldSequences::default(),
            agent_overload_timing: None,
            monitors: crate::traffic_capture::ExchangeMonitors::default(),
            context_holder: None,
            agent_config_delivery: None,
        }
    }

    /// An agent-facing writer that closes, as Codex does, once it has read
    /// the Responses API's `response.completed` event: every later write,
    /// flush or shutdown fails with a broken pipe.
    struct ClosesAfterCompleted {
        written: Vec<u8>,
        closed: bool,
    }

    impl ClosesAfterCompleted {
        fn broken() -> std::io::Error {
            std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "agent closed the connection",
            )
        }
    }

    impl tokio::io::AsyncWrite for ClosesAfterCompleted {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.closed {
                return std::task::Poll::Ready(Err(Self::broken()));
            }
            self.written.extend_from_slice(buf);
            if String::from_utf8_lossy(&self.written).contains("\"response.completed\"") {
                self.closed = true;
            }
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(if self.closed {
                Err(Self::broken())
            } else {
                Ok(())
            })
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(if self.closed {
                Err(Self::broken())
            } else {
                Ok(())
            })
        }
    }

    /// Regression: an HTTP/1.1 agent that closes its connection as soon as it
    /// has read `response.completed` (Codex `exec`, which then exits) still
    /// leaves the exchange recorded. The response is complete from the
    /// agent's side; only the redundant chunked terminator and the shutdown
    /// fail. Before, that failure discarded the exchange before its capture
    /// was published, so `captures.ndjson` and `requests.jsonl` of a Codex
    /// run under `raw-tls-mitm-launch` lacked most of its inference requests
    /// (the HTTP/2 path already tolerated the same reset).
    #[tokio::test]
    async fn http11_agent_closing_after_the_sse_terminal_keeps_the_exchange() {
        let mut log = TestLog::new("http11_agent_closing_after_the_sse_terminal");
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\"}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",",
            "\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n",
        );
        let response = reqwest::Response::from(
            http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(sse)
                .expect("upstream response"),
        );
        let headers = response.headers().clone();
        let mut agent = ClosesAfterCompleted {
            written: Vec::new(),
            closed: false,
        };
        let context = plain_context();
        let result = write_http11_upstream_response_stream(
            &mut agent,
            reqwest::StatusCode::OK,
            &headers,
            response,
            None,
            None,
            None,
            None,
            None,
            true,
            None,
            None,
            &context,
            "session",
            None,
        )
        .await;
        log.record(
            "result",
            &result.as_ref().map(|streamed| (streamed.body_bytes, streamed.cut.is_some())),
        );
        log.record("agent_saw", &String::from_utf8_lossy(&agent.written));
        let StreamedResponse {
            body_bytes: response_body_bytes,
            summary,
            cut,
            ..
        } = result.expect("an agent closing after the SSE terminal keeps the exchange");
        assert!(
            cut.is_none(),
            "a close after the SSE terminal is no cut: {cut:?}"
        );
        assert_eq!(response_body_bytes, sse.len());
        assert!(
            String::from_utf8_lossy(&summary).contains("response.completed"),
            "the exchange's summary holds the whole response"
        );
    }

    /// The counterpart: an agent gone before even the response head reached
    /// it fails the exchange, as an interrupted response. (One that leaves
    /// after the stream began is a cut stream, still published:
    /// `tests/remote_cancelled_streams.rs`.)
    #[tokio::test]
    async fn http11_agent_closing_before_the_sse_terminal_fails_the_exchange() {
        let mut log = TestLog::new("http11_agent_closing_before_the_sse_terminal");
        let response = reqwest::Response::from(
            http::Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body("event: response.created\ndata: {\"type\":\"response.created\"}\n\n")
                .expect("upstream response"),
        );
        let headers = response.headers().clone();
        let mut agent = ClosesAfterCompleted {
            written: Vec::new(),
            closed: true,
        };
        let context = plain_context();
        let result = write_http11_upstream_response_stream(
            &mut agent,
            reqwest::StatusCode::OK,
            &headers,
            response,
            None,
            None,
            None,
            None,
            None,
            true,
            None,
            None,
            &context,
            "session",
            None,
        )
        .await;
        log.record("is_err", &result.is_err());
        assert!(
            result.is_err(),
            "nothing reached the agent: the exchange failed"
        );
    }

    fn runtime_with_secret(
        mode: SecretShieldMode,
        secret: &str,
    ) -> crate::request_shield::RequestShieldRuntime {
        use crate::secret_shielding::ResolvedSecrets;
        use ah_config_types::secret_shielding::{SecretShieldingConfig, SecretSource};
        let config = SecretShieldingConfig {
            mode: Some(mode),
            patterns: Some(false),
            secrets: vec![SecretSource {
                values: vec![secret.to_string()],
                min_length: Some(4),
                ..Default::default()
            }],
        };
        crate::request_shield::RequestShieldRuntime::from_resolved(&ResolvedSecrets::resolve(
            &config,
        ))
    }

    /// A content-coded request body with an embedded known secret is
    /// decoded, tokenized, and forwarded uncoded, whatever the coding (`gzip`
    /// and Copilot CLI's `zstd` among them, and a stacked list): the relayed
    /// bytes hold the placeholder and NOT the raw secret or a fragment of it.
    #[test]
    fn coded_request_body_secret_is_tokenized_and_forwarded_uncoded() {
        let secret = "supersecret-db-password-1234";
        let runtime = runtime_with_secret(SecretShieldMode::On, secret);
        let context = shield_context_with_runtime(runtime);

        // The plaintext request body the agent would send, compressed.
        let plaintext =
            format!(r#"{{"messages":[{{"role":"user","content":"connect with {secret}"}}]}}"#);
        let gzipped = BodyCodec::Gzip.encode(plaintext.as_bytes()).unwrap();
        let zstd = zstd::stream::encode_all(plaintext.as_bytes(), 3).unwrap();
        let gzip_then_zstd = zstd::stream::encode_all(gzipped.as_slice(), 3).unwrap();
        for (coding, coded) in [
            ("gzip", &gzipped),
            ("zstd", &zstd),
            ("gzip, zstd", &gzip_then_zstd),
        ] {
            // Sanity: the raw secret bytes are NOT literally present in the
            // coded stream (so a naive scan-as-is would miss them).
            assert!(
                !coded.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{coding}: secret bytes unexpectedly literal in the coded stream"
            );
            let relayed = match shield_outbound_request_body(
                &context,
                true,
                "api.test.local",
                coded,
                Some(coding),
            ) {
                OutboundShieldResult::ForwardDecoded(bytes) => bytes,
                other => panic!("{coding}: expected an uncoded rewrite, got {other:?}"),
            };
            // The relayed body is the shielded plaintext itself.
            let text = String::from_utf8(relayed).expect("the relayed body is plain text");
            serde_json::from_str::<serde_json::Value>(&text).expect("the relayed body is JSON");
            assert!(
                !text.contains(secret),
                "{coding}: raw secret leaked into the relayed body: {text}"
            );
            assert!(
                !text.contains("supersecretpw") && !text.contains("password-1234"),
                "{coding}: secret fragment leaked: {text}"
            );
            assert!(
                text.contains("[AH_TKN_"),
                "{coding}: placeholder missing from the relayed body: {text}"
            );
        }
    }

    /// A coded body the shield does not change is forwarded as the agent sent
    /// it, so the caller keeps its `Content-Encoding`.
    #[test]
    fn unchanged_coded_request_body_is_forwarded_as_sent() {
        let runtime = runtime_with_secret(SecretShieldMode::On, "a-declared-secret");
        let context = shield_context_with_runtime(runtime);
        let coded = zstd::stream::encode_all(
            br#"{"messages":[{"content":"nothing here"}]}"#.as_slice(),
            3,
        )
        .unwrap();
        match shield_outbound_request_body(&context, true, "api.test.local", &coded, Some("zstd")) {
            OutboundShieldResult::Forward(bytes) => assert_eq!(bytes, coded),
            other => panic!("expected the body as sent, got {other:?}"),
        }
    }

    /// A body declaring a coding the proxy cannot decode (an unknown coding,
    /// a corrupt stream, a decompression bomb) is blocked in `on` mode as in
    /// `strict`, rather than relayed; the reason names no secret.
    #[test]
    fn undecodable_coded_request_body_is_blocked_in_every_mode() {
        let bomb =
            zstd::stream::encode_all(vec![b' '; MAX_DECODED_REQUEST_BODY_BYTES + 1].as_slice(), 3)
                .unwrap();
        let cases: [(&str, &[u8]); 4] = [
            ("gzip", b"\x00\x01 this is not a valid gzip stream at all"),
            ("zstd", b"\x28\xb5\x2f\xfd this is not a valid zstd frame"),
            ("x-custom", br#"{"messages":[]}"#),
            ("zstd", bomb.as_slice()),
        ];
        for mode in [SecretShieldMode::On, SecretShieldMode::Strict] {
            let runtime = runtime_with_secret(mode, "a-declared-secret");
            let context = shield_context_with_runtime(runtime);
            for (coding, body) in cases {
                match shield_outbound_request_body(
                    &context,
                    true,
                    "api.test.local",
                    body,
                    Some(coding),
                ) {
                    OutboundShieldResult::Blocked(reason) => {
                        assert!(reason.contains(coding), "{mode:?} {coding}: {reason}");
                        assert!(!reason.contains("declared-secret"));
                    }
                    other => panic!("{mode:?} {coding}: must block, got {other:?}"),
                }
            }
        }
    }

    /// RAR1: the raw TLS MITM, forwarding real HTTP over loopback to the
    /// multi-account provider simulator, measures prompt-cache account
    /// affinity end to end — A -> A control, A -> B cross-account switch by
    /// header rewriting (and the refused Authorization-only rewrite), the
    /// same-organization shared cache, and A -> (429, wait) -> A with TTL
    /// expiry — and its ledger and summary attribute every turn to the
    /// credential that was active for it.
    #[tokio::test]
    async fn test_mitm_two_account_cache_isolation_probe_end_to_end() {
        use crate::account_cache::{
            AccountCacheLedgerEntry, AccountCacheSummary, AccountCredentialProfile,
            CredentialSource,
        };
        use crate::account_cache_simulator::{
            FAULT_HEADER, RESET_SECONDS_HEADER, SimulatedCredential, SimulatorConfig,
        };

        let mut log = TestLog::new("mitm_two_account_cache_isolation_probe");
        const PREFIX_TOKENS: u64 = 4096;
        // The Codex subscription host: `/backend-api/codex/responses` is an inference
        // endpoint only there (`is_known_llm_inference_endpoint`). The client resolves
        // it to the loopback MITM, so nothing leaves the machine.
        const HOST: &str = "chatgpt.com";
        let temp = tempfile::tempdir().expect("tempdir");

        // The provider: four credentials in three cache partitions. Two
        // ChatGPT subscription accounts (each its own partition, each bound to
        // its `chatgpt-account-id`) and two API keys of ONE organization.
        let credential =
            |token: &str, account: &str, org: Option<&str>, partition: &str| SimulatedCredential {
                token: token.to_string(),
                account_id: account.to_string(),
                organization: org.map(ToOwned::to_owned),
                cache_partition: partition.to_string(),
                require_account_header: org.is_none(),
            };
        let simulator = crate::account_cache_simulator::spawn(
            SimulatorConfig {
                ttl_seconds: 300,
                min_cacheable_tokens: 1024,
                time_scale: 0.0,
                credentials: vec![
                    credential("tok-a", "acct-a", None, "chatgpt:acct-a"),
                    credential("tok-b", "acct-b", None, "chatgpt:acct-b"),
                    credential("sk-org1-key1", "org1-key1", Some("org-1"), "org:org-1"),
                    credential("sk-org1-key2", "org1-key2", Some("org-1"), "org:org-1"),
                ],
            },
            "127.0.0.1:0".parse().expect("simulator addr"),
        )
        .await
        .expect("spawn simulator");
        log.record("simulator", &simulator.base_url());

        // The credential profiles the MITM can switch between.
        let profile =
            |id: &str, fingerprint: &str, headers: &[(&str, &str)]| AccountCredentialProfile {
                id: id.to_string(),
                upstream_account_fingerprint: fingerprint.to_string(),
                headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
                rewrite_only: None,
            };
        let mut authorization_only = profile(
            "codex-b-authorization-only",
            "chatgpt:acct-b",
            &[
                ("authorization", "Bearer tok-b"),
                ("chatgpt-account-id", "acct-b"),
            ],
        );
        authorization_only.rewrite_only = Some(vec!["authorization".to_string()]);
        let rewriter = Arc::new(
            AccountCredentialRewriter::new(
                vec![
                    profile(
                        "codex-a",
                        "chatgpt:acct-a",
                        &[
                            ("authorization", "Bearer tok-a"),
                            ("chatgpt-account-id", "acct-a"),
                        ],
                    ),
                    profile(
                        "codex-b",
                        "chatgpt:acct-b",
                        &[
                            ("authorization", "Bearer tok-b"),
                            ("chatgpt-account-id", "acct-b"),
                        ],
                    ),
                    authorization_only,
                    profile(
                        "api-org1-key1",
                        "org:org-1",
                        &[
                            ("authorization", "Bearer sk-org1-key1"),
                            ("openai-organization", "org-1"),
                        ],
                    ),
                    profile(
                        "api-org1-key2",
                        "org:org-1",
                        &[
                            ("authorization", "Bearer sk-org1-key2"),
                            ("openai-organization", "org-1"),
                        ],
                    ),
                ],
                Some("codex-a".to_string()),
                None,
            )
            .expect("rewriter"),
        );
        let ledger_path = temp.path().join("cache-affinity-ledger.jsonl");
        let ledger = Arc::new(AccountCacheLedger::create(&ledger_path).expect("ledger"));

        // The MITM: real TLS on a loopback port, routed to the simulator.
        let mitm_ca = generate_ca("rar1-mitm-test-ca").expect("generate ca");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&mitm_ca, temp.path()).expect("write ca");
        let (capture_tx, mut capture_rx) = broadcast::channel(32);
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen addr"),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                HOST.to_string(),
                MitmRoute {
                    upstream_base_url: simulator.base_url(),
                    custom_backend_base_url: None,
                },
            )]),
            upstream_ca_cert_path: None,
            enable_http2: false,
            capture_tx: Some(capture_tx),
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: CaptureAttribution {
                ah_session_id: Some("rar1-session".to_string()),
                ..CaptureAttribution::default()
            },
            account_cache: AccountCacheCapture {
                rewriter: Some(rewriter.clone()),
                ledger: Some(ledger.clone()),
                limits: None,
            },
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .expect("bind mitm");
        let mitm_addr = mitm.local_addr().expect("mitm addr");
        let mitm_task = tokio::spawn(mitm.run());
        let client = reqwest::Client::builder()
            // Connect straight to the local listener: an ambient HTTPS_PROXY must
            // not intercept the client.
            .no_proxy()
            .use_rustls_tls()
            .http1_only()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(mitm_ca.cert_pem.as_bytes()).expect("ca"),
            )
            .resolve(HOST, mitm_addr)
            .build()
            .expect("client");

        // The agent is logged in as account A and replays one byte-identical
        // 4096-token prefix every turn; only the question changes.
        let prefix = (0..PREFIX_TOKENS).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        let mut turn_number = 0;
        let mut turn = |fault: Option<&str>| {
            turn_number += 1;
            let mut request = client
                .post(format!("https://{HOST}/backend-api/codex/responses"))
                .header("authorization", "Bearer tok-a")
                .header("chatgpt-account-id", "acct-a")
                .json(&serde_json::json!({
                    "model": "gpt-sim",
                    "prompt_cache_key": "rar1-session",
                    "input": [
                        {"role": "developer", "content": prefix.clone()},
                        {"role": "user", "content": format!("question {turn_number}")},
                    ],
                }));
            if let Some(fault) = fault {
                request = request.header(FAULT_HEADER, fault).header(RESET_SECONDS_HEADER, "120");
            }
            request.send()
        };
        let status = |response: reqwest::Result<reqwest::Response>| {
            response.expect("send through mitm").status().as_u16()
        };

        // 1-2. A -> A control: cold write, then a read of the whole prefix.
        assert_eq!(status(turn(None).await), 200);
        assert_eq!(status(turn(None).await), 200);
        // 3. Negative control: rewriting only Authorization leaves account A's
        // chatgpt-account-id on account B's bearer, and the provider refuses it.
        rewriter.switch_to(Some("codex-b-authorization-only")).expect("switch");
        assert_eq!(status(turn(None).await), 403);
        // 4. A -> B with every account-bound header rewritten: served, cold.
        rewriter.switch_to(Some("codex-b")).expect("switch");
        assert_eq!(status(turn(None).await), 200);
        // 5-6. Two keys of one organization share the organization's cache.
        rewriter.switch_to(Some("api-org1-key1")).expect("switch");
        assert_eq!(status(turn(None).await), 200);
        rewriter.switch_to(Some("api-org1-key2")).expect("switch");
        assert_eq!(status(turn(None).await), 200);
        // 7-8. Back on A: a 429, a 120-second wait-out, and A's prefix is still
        // warm (TTL 300s, last used at turn 2 + 0s virtual).
        rewriter.switch_to(Some("codex-a")).expect("switch");
        assert_eq!(status(turn(Some("rate_limit")).await), 429);
        simulator.advance_clock(120);
        assert_eq!(status(turn(None).await), 200);
        // 9. Past the lifetime the same account writes the prefix again.
        simulator.advance_clock(301);
        assert_eq!(status(turn(None).await), 200);

        // Real HTTP over loopback: every exchange reached the simulator through
        // the MITM.
        let mut captures = Vec::new();
        while let Ok(capture) = capture_rx.try_recv() {
            captures.push(capture);
        }
        log.record("captures", &captures);
        assert_eq!(captures.len(), 9, "{captures:#?}");
        assert!(captures.iter().all(|c| c.upstream_url.starts_with(&simulator.base_url())));
        let served = simulator.exchanges();
        log.record("simulator_exchanges", &served);
        assert_eq!(served.len(), 9);
        let served_accounts: Vec<_> = served.iter().map(|e| e.account_id.as_deref()).collect();
        assert_eq!(
            served_accounts,
            [
                Some("acct-a"),
                Some("acct-a"),
                Some("acct-b"),
                Some("acct-b"),
                Some("org1-key1"),
                Some("org1-key2"),
                Some("acct-a"),
                Some("acct-a"),
                Some("acct-a"),
            ]
        );
        assert_eq!(served[2].error.as_deref(), Some("AccountMismatch"));

        // The ledger: one JSONL record per request/response pair.
        let lines = std::fs::read_to_string(&ledger_path).expect("read ledger");
        let entries: Vec<AccountCacheLedgerEntry> = lines
            .lines()
            .map(|line| serde_json::from_str(line).expect("ledger line"))
            .collect();
        log.record("ledger", &entries);
        assert!(entries.len() >= 8);
        assert_eq!(entries.len(), 9);
        assert_eq!(entries, ledger.entries());
        let column =
            |f: fn(&AccountCacheLedgerEntry) -> u64| entries.iter().map(f).collect::<Vec<_>>();
        assert_eq!(
            column(|e| u64::from(e.status)),
            [200, 200, 403, 200, 200, 200, 429, 200, 200]
        );
        assert_eq!(
            column(|e| e.cache_read_tokens),
            [
                0,
                PREFIX_TOKENS,
                0,
                0,
                0,
                PREFIX_TOKENS,
                0,
                PREFIX_TOKENS,
                0
            ]
        );
        assert_eq!(
            column(|e| e.cache_creation_tokens),
            [
                PREFIX_TOKENS,
                0,
                0,
                PREFIX_TOKENS,
                PREFIX_TOKENS,
                0,
                0,
                0,
                PREFIX_TOKENS
            ]
        );
        // A -> A turn 2 read the prefix; cross-account A -> B turn 2 wrote it.
        assert_eq!(entries[1].cache_read_tokens, 4096);
        assert_eq!(entries[3].cache_read_tokens, 0);
        assert_eq!(entries[3].cache_creation_tokens, 4096);
        assert_eq!(entries[2].error_type.as_deref(), Some("AccountMismatch"));
        assert_eq!(entries[2].rewritten_headers, ["authorization"]);
        assert_eq!(
            entries[3].rewritten_headers,
            ["authorization", "chatgpt-account-id"]
        );
        assert_eq!(
            entries[6].error_type.as_deref(),
            Some("rate_limit_exceeded")
        );
        assert_eq!(entries[6].retry_after.as_deref(), Some("120"));
        assert!(entries.iter().all(|e| e.session_id == "rar1-session"));
        assert!(entries.iter().all(|e| e.credential_source == CredentialSource::Rewrite));
        // Every turn replayed one identical cacheable prefix.
        let prefix_fingerprint = entries[0].prefix_fingerprint.clone().expect("fingerprint");
        assert!(
            entries
                .iter()
                .all(|e| e.prefix_fingerprint.as_ref() == Some(&prefix_fingerprint))
        );

        // Account attribution: the switch to B and to the organization are
        // cold resets; the same-organization key switch and the return to A
        // (whose partition is still warm) are switches without a reset.
        let switched = entries.iter().map(|e| e.account.account_switched).collect::<Vec<_>>();
        let cold = entries
            .iter()
            .map(|e| e.account.cross_account_cache_cold_reset)
            .collect::<Vec<_>>();
        assert_eq!(
            switched,
            [false, false, true, true, true, true, true, true, false]
        );
        assert_eq!(
            cold,
            [false, false, false, true, true, false, false, false, false]
        );
        assert_eq!(
            entries[3].account.previous_account_id.as_deref(),
            Some("codex-a")
        );
        assert_eq!(
            entries[3].account.abandoned_warm_prefix_tokens,
            PREFIX_TOKENS
        );
        assert_eq!(
            entries[5].account.previous_account_id.as_deref(),
            Some("api-org1-key1")
        );
        assert_eq!(
            entries[7].account.expected_warm_prefix_tokens,
            PREFIX_TOKENS
        );

        // The summary attributes each turn to the credential active for it.
        let summary_path = temp.path().join("cache-affinity-summary.json");
        let written = ledger.write_summary(&summary_path).expect("write summary");
        let summary: AccountCacheSummary =
            serde_json::from_slice(&std::fs::read(&summary_path).expect("read summary"))
                .expect("parse summary");
        assert_eq!(summary, written);
        log.record("summary", &summary);
        let credential_ids =
            summary.turns.iter().map(|t| t.credential_id.as_str()).collect::<Vec<_>>();
        assert_eq!(
            credential_ids,
            [
                "codex-a",
                "codex-a",
                "codex-b-authorization-only",
                "codex-b",
                "api-org1-key1",
                "api-org1-key2",
                "codex-a",
                "codex-a",
                "codex-a",
            ]
        );
        let codex_a = &summary.credentials["codex-a"];
        assert_eq!((codex_a.turns, codex_a.successful_turns), (5, 4));
        assert_eq!(codex_a.cache_read_tokens, 2 * PREFIX_TOKENS);
        assert_eq!(codex_a.cache_creation_tokens, 2 * PREFIX_TOKENS);
        assert_eq!(codex_a.statuses.get(&429), Some(&1));
        assert_eq!(
            summary.credentials["codex-b-authorization-only"].statuses.get(&403),
            Some(&1)
        );
        assert_eq!(
            summary.credentials["api-org1-key2"].cache_read_tokens,
            PREFIX_TOKENS
        );
        assert_eq!(summary.account_switches, 4);
        assert_eq!(summary.cross_account_cold_resets, 2);

        mitm_task.abort();
    }

    // -----------------------------------------------------------------------
    // SAC-AREQ8: Antigravity CLI's experiment flag (`crate::agent_config_delivery`)
    // -----------------------------------------------------------------------

    const CLOUD_CODE_HOST: &str = "daily-cloudcode-pa.googleapis.com";
    const LIST_EXPERIMENTS: &str = "/v1internal:listExperiments";

    /// A backend that takes one HTTP/1.1 request and answers it with
    /// `content_encoding` (if any) and `body`, returning the request's head
    /// and body as it received them.
    async fn one_answer_backend(
        content_encoding: Option<&'static str>,
        body: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
        let url = format!("http://{}", listener.local_addr().expect("backend address"));
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            let head_end = loop {
                let read = stream.read(&mut chunk).await.expect("read request");
                assert!(read > 0, "the backend's request ended inside its head");
                seen.extend_from_slice(&chunk[..read]);
                if let Some(end) = find_header_end(&seen) {
                    break end;
                }
            };
            let head = String::from_utf8_lossy(&seen[..head_end]).to_string();
            let length: usize = head
                .split("\r\n")
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            let body_start = head_end + 4;
            while seen.len() < body_start + length {
                let read = stream.read(&mut chunk).await.expect("read request body");
                assert!(read > 0, "the backend's request ended inside its body");
                seen.extend_from_slice(&chunk[..read]);
            }
            let mut answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                body.len()
            );
            if let Some(coding) = content_encoding {
                answer.push_str(&format!("content-encoding: {coding}\r\n"));
            }
            answer.push_str("\r\n");
            stream.write_all(answer.as_bytes()).await.expect("write answer head");
            stream.write_all(&body).await.expect("write answer body");
            stream.shutdown().await.ok();
            (head, seen[body_start..body_start + length].to_vec())
        });
        (url, task)
    }

    /// A context routing the Cloud Code host to `backend`, with `stage`.
    fn cloud_code_context(
        backend: &str,
        stage: Option<Arc<crate::agent_config_delivery::AgentConfigDelivery>>,
    ) -> MitmProxyContext {
        MitmProxyContext {
            routes: Arc::new(HashMap::from([(
                CLOUD_CODE_HOST.to_string(),
                MitmRoute {
                    upstream_base_url: backend.to_string(),
                    custom_backend_base_url: Some(backend.to_string()),
                },
            )])),
            agent_config_delivery: stage,
            ..plain_context()
        }
    }

    fn flag_stage(dir: &Path) -> Arc<crate::agent_config_delivery::AgentConfigDelivery> {
        Arc::new(
            crate::agent_config_delivery::AgentConfigDelivery::new(
                ah_domain_types::agent_config_delivery::ProxyDeliverySpec {
                    session_id: "ses-mitm".to_string(),
                    ledger: None,
                    event_socket: None,
                    experiment_flag: Some(
                        ah_domain_types::agent_config_delivery::ExperimentFlagEdit {
                            values: vec!["agent-config.instructions.agents-md".to_string()],
                        },
                    ),
                    read_injection: None,
                },
                dir,
            )
            .expect("the stage"),
        )
    }

    /// What the agent got: the head's headers (lower-case names) and the body.
    struct AgentAnswer {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl AgentAnswer {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(header, _)| header == name)
                .map(|(_, value)| value.as_str())
        }
    }

    /// Send agy's `listExperiments` request with `body` through a MITM with
    /// `context`, over HTTP/1.1 or HTTP/2, and read the answer.
    async fn list_experiments_through(
        context: MitmProxyContext,
        http2: bool,
        body: &'static [u8],
    ) -> AgentAnswer {
        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server = tokio::spawn(async move {
            let mut server_io = server_io;
            if http2 {
                handle_h2_connection(&mut server_io, context).await
            } else {
                handle_http11_connection(&mut server_io, context).await
            }
        });
        let answer = if http2 {
            let (mut send_request, connection) =
                h2::client::handshake(client_io).await.expect("h2 client handshake");
            tokio::spawn(async move {
                let _ = connection.await;
            });
            let request = http::Request::builder()
                .method("POST")
                .uri(format!("https://{CLOUD_CODE_HOST}{LIST_EXPERIMENTS}"))
                .header("content-type", "application/json")
                .header("accept-encoding", "gzip")
                .body(())
                .expect("h2 request");
            let (response, mut send_stream) =
                send_request.send_request(request, false).expect("h2 request head");
            send_stream.send_data(Bytes::from_static(body), true).expect("h2 request body");
            let response = response.await.expect("h2 answer head");
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_string(),
                        value.to_str().unwrap_or("").to_string(),
                    )
                })
                .collect();
            let mut stream = response.into_body();
            let mut received = Vec::new();
            while let Some(chunk) = stream.data().await {
                received.extend_from_slice(&chunk.expect("h2 answer body"));
            }
            AgentAnswer {
                status,
                headers,
                body: received,
            }
        } else {
            let mut client_io = client_io;
            client_io
                .write_all(
                    format!(
                        "POST {LIST_EXPERIMENTS} HTTP/1.1\r\nhost: {CLOUD_CODE_HOST}\r\ncontent-type: application/json\r\naccept-encoding: gzip\r\ncontent-length: {}\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .expect("write request head");
            client_io.write_all(body).await.expect("write request body");
            let mut raw = Vec::new();
            client_io.read_to_end(&mut raw).await.expect("read answer");
            let end = find_header_end(&raw).expect("an answer head");
            let head = String::from_utf8_lossy(&raw[..end]).to_string();
            let mut lines = head.split("\r\n");
            let status = lines
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse().ok())
                .expect("a status");
            let headers: Vec<(String, String)> = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
                .collect();
            let rest = &raw[end + 4..];
            let body = if headers.iter().any(|(name, value)| {
                name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked")
            }) {
                dechunk(rest)
            } else {
                rest.to_vec()
            };
            AgentAnswer {
                status,
                headers,
                body,
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .expect("the MITM finished")
            .expect("the MITM task")
            .expect("the MITM exchange");
        answer
    }

    /// The body of a chunked HTTP/1.1 message.
    fn dechunk(mut raw: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        loop {
            let line_end = raw.windows(2).position(|w| w == b"\r\n").expect("a chunk size");
            let size = usize::from_str_radix(
                std::str::from_utf8(&raw[..line_end]).expect("a size").trim(),
                16,
            )
            .expect("a hex size");
            raw = &raw[line_end + 2..];
            if size == 0 {
                return body;
            }
            body.extend_from_slice(&raw[..size]);
            raw = &raw[size + 2..];
        }
    }

    const AGY_REQUEST: &[u8] = br#"{"project":"agent-harbor-test"}"#;

    /// SAC-AREQ8 and SAC-AREQ10 through the MITM, over HTTP/1.1 and HTTP/2:
    /// agy's `listExperiments` request reaches the backend byte for byte;
    /// the answer, coded (`deflate`, which the upstream client does not
    /// decode) with the flag off, reaches the agent decoded, edited, without
    /// content coding and with its new length; the ledger records it. With
    /// the flag already on the answer is relayed byte for byte, and without
    /// a stage (the negative control) the off answer reaches the agent as it
    /// came.
    #[tokio::test]
    async fn agy_list_experiments_answer_has_its_rule_flag_turned_on() {
        let mut log = TestLog::new("agy_list_experiments_answer_has_its_rule_flag_turned_on");
        let off = br#"{"experimentIds":[3],"flags":[{"name":"x","boolValue":true},{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
        let on = br#"{"experimentIds": [3], "flags": [{"name": "enable-customization-kind-rule", "boolValue": true}]}"#;
        let deflate = |bytes: &[u8]| {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(bytes).expect("deflate");
            encoder.finish().expect("deflate")
        };
        for http2 in [false, true] {
            // Edited.
            let dir = tempfile::tempdir().expect("tempdir");
            let stage = flag_stage(dir.path());
            let (backend, seen) = one_answer_backend(Some("deflate"), deflate(off)).await;
            let answer = list_experiments_through(
                cloud_code_context(&backend, Some(stage.clone())),
                http2,
                AGY_REQUEST,
            )
            .await;
            let (head, request_body) = seen.await.expect("backend");
            log.record(&format!("http2={http2} edited head"), &answer.headers);
            log.record("edited body", &String::from_utf8_lossy(&answer.body));
            assert!(
                head.starts_with(&format!("POST {LIST_EXPERIMENTS} ")),
                "{head}"
            );
            assert_eq!(request_body, AGY_REQUEST, "the request is never changed");
            assert_eq!(answer.status, 200);
            assert_eq!(
                answer.header("content-encoding"),
                None,
                "{:?}",
                answer.headers
            );
            assert_eq!(
                answer.header("content-length"),
                Some(answer.body.len().to_string().as_str()),
                "{:?}",
                answer.headers
            );
            let edited: serde_json::Value =
                serde_json::from_slice(&answer.body).expect("plain JSON");
            assert_eq!(edited["experimentIds"], serde_json::json!([3]));
            assert_eq!(
                edited["flags"],
                serde_json::json!([
                    {"name": "x", "boolValue": true},
                    {"name": "enable-customization-kind-rule", "boolValue": true},
                ])
            );
            let ledger = std::fs::read_to_string(stage.ledger_path()).expect("the ledger");
            log.record("ledger", &ledger);
            let record: serde_json::Value =
                serde_json::from_str(ledger.lines().next().expect("a record")).unwrap();
            assert_eq!(record["kind"], "experiment-flag");
            assert_eq!(record["provider_original"]["content_encoding"], "deflate");
            assert_eq!(
                record["provider_original"]["body"],
                serde_json::from_slice::<serde_json::Value>(off).unwrap()
            );

            // Already on: byte for byte.
            let (backend, seen) = one_answer_backend(None, on.to_vec()).await;
            let answer = list_experiments_through(
                cloud_code_context(&backend, Some(stage.clone())),
                http2,
                AGY_REQUEST,
            )
            .await;
            assert_eq!(seen.await.expect("backend").1, AGY_REQUEST);
            assert_eq!(answer.body, on.as_slice(), "already on: relayed as it came");
            assert_eq!(
                std::fs::read_to_string(stage.ledger_path()).unwrap().lines().count(),
                1,
                "nothing edited, nothing recorded"
            );

            // No stage: relayed as it came, coding and all.
            let coded = deflate(off);
            let (backend, seen) = one_answer_backend(Some("deflate"), coded.clone()).await;
            let answer =
                list_experiments_through(cloud_code_context(&backend, None), http2, AGY_REQUEST)
                    .await;
            assert_eq!(seen.await.expect("backend").1, AGY_REQUEST);
            assert_eq!(answer.header("content-encoding"), Some("deflate"));
            assert_eq!(answer.body, coded, "without the stage nothing is edited");
        }
    }

    /// An error answer to `listExperiments` is relayed as it came, status and
    /// body, over both protocols.
    #[tokio::test]
    async fn an_error_list_experiments_answer_is_relayed_unchanged() {
        let error = br#"{"error":{"code":503,"message":"backend unavailable"}}"#;
        for http2 in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
            let backend = format!("http://{}", listener.local_addr().expect("address"));
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut buffer = [0_u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let head = format!(
                    "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    error.len()
                );
                stream.write_all(head.as_bytes()).await.expect("head");
                stream.write_all(error).await.expect("body");
                stream.shutdown().await.ok();
            });
            let stage = flag_stage(dir.path());
            let answer = list_experiments_through(
                cloud_code_context(&backend, Some(stage.clone())),
                http2,
                AGY_REQUEST,
            )
            .await;
            task.await.expect("backend");
            assert_eq!(answer.status, 503);
            assert_eq!(answer.body, error.as_slice());
            assert!(
                !stage.ledger_path().exists()
                    || std::fs::read(stage.ledger_path()).unwrap().is_empty()
            );
        }
    }
    /// SAC-AREQ8: an answer the proxy could not read whole is never edited.
    /// The upstream announces a longer body than it sends and closes: the
    /// agent gets the bytes that came, unchanged and without the end of the
    /// body (HTTP/1.1: no last chunk; HTTP/2: no clean end of stream), and the
    /// ledger records nothing.
    #[tokio::test]
    async fn a_list_experiments_answer_cut_before_its_end_is_relayed_unedited() {
        let mut log = TestLog::new("a_list_experiments_answer_cut_before_its_end");
        let off = br#"{"experimentIds":[3],"flags":[{"name":"enable-customization-kind-rule","boolValue":false}]}"#;
        for http2 in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
            let backend = format!("http://{}", listener.local_addr().expect("address"));
            let upstream = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut buffer = [0_u8; 4096];
                let _ = stream.read(&mut buffer).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                    off.len() + 64
                );
                stream.write_all(head.as_bytes()).await.expect("head");
                stream.write_all(off).await.expect("body");
                stream.flush().await.expect("flush");
                // Cut: the announced length is never reached.
                stream.shutdown().await.ok();
            });
            let stage = flag_stage(dir.path());
            let context = cloud_code_context(&backend, Some(stage.clone()));
            let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
            let server = tokio::spawn(async move {
                let mut server_io = server_io;
                if http2 {
                    handle_h2_connection(&mut server_io, context).await
                } else {
                    handle_http11_connection(&mut server_io, context).await
                }
            });
            if http2 {
                let (mut send_request, connection) =
                    h2::client::handshake(client_io).await.expect("h2 client handshake");
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                let request = http::Request::builder()
                    .method("POST")
                    .uri(format!("https://{CLOUD_CODE_HOST}{LIST_EXPERIMENTS}"))
                    .header("content-type", "application/json")
                    .body(())
                    .expect("h2 request");
                let (response, mut send_stream) =
                    send_request.send_request(request, false).expect("h2 request head");
                send_stream.send_data(Bytes::from_static(AGY_REQUEST), true).expect("h2 body");
                let response = response.await.expect("h2 answer head");
                assert_eq!(response.status().as_u16(), 200);
                let mut stream = response.into_body();
                let mut received = Vec::new();
                let mut ended_cleanly = false;
                loop {
                    match tokio::time::timeout(std::time::Duration::from_secs(10), stream.data())
                        .await
                        .expect("the answer ends or fails")
                    {
                        Some(Ok(chunk)) => received.extend_from_slice(&chunk),
                        Some(Err(_)) => break,
                        None => {
                            ended_cleanly = true;
                            break;
                        }
                    }
                }
                log.record("http2 received", &String::from_utf8_lossy(&received));
                assert_eq!(received, off.as_slice(), "the bytes that came, unedited");
                assert!(
                    !ended_cleanly,
                    "a cut answer must not end as if it were whole"
                );
                // The HTTP/2 stream task logs the cut; the connection is fine.
                drop(send_request);
            } else {
                let mut client_io = client_io;
                client_io
                    .write_all(
                        format!(
                            "POST {LIST_EXPERIMENTS} HTTP/1.1\r\nhost: {CLOUD_CODE_HOST}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                            AGY_REQUEST.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .expect("write request head");
                client_io.write_all(AGY_REQUEST).await.expect("write request body");
                let mut raw = Vec::new();
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    client_io.read_to_end(&mut raw),
                )
                .await
                .expect("the MITM closes the connection")
                .expect("read answer");
                let end = find_header_end(&raw).expect("an answer head");
                let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
                log.record("http1.1 head", &head);
                assert!(head.contains("transfer-encoding: chunked"), "{head}");
                assert!(!head.contains("content-length"), "{head}");
                let mut expected = format!("{:x}\r\n", off.len()).into_bytes();
                expected.extend_from_slice(off);
                expected.extend_from_slice(b"\r\n");
                assert_eq!(
                    String::from_utf8_lossy(&raw[end + 4..]),
                    String::from_utf8_lossy(&expected),
                    "one chunk of the bytes that came, unedited, and no last chunk"
                );
            }
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), server)
                .await
                .expect("the MITM finished")
                .expect("the MITM task");
            log.record(
                &format!("http2={http2} MITM result"),
                &format!("{outcome:?}"),
            );
            if !http2 {
                assert!(outcome.is_err(), "the HTTP/1.1 exchange reports the cut");
            }
            upstream.await.expect("backend");
            assert!(
                !stage.ledger_path().exists()
                    || std::fs::read(stage.ledger_path()).unwrap().is_empty(),
                "nothing was edited, so nothing is recorded"
            );
        }
    }

    // -----------------------------------------------------------------------
    // SAC-M16 phase 2c: the read injection through the MITM
    // (`crate::read_injection`; Proxy-Delivery.md § "The read injection").
    // No mocks: a real TCP backend stands in for the provider and the agent
    // talks HTTP/1.1 or HTTP/2 to the real connection handlers; the ledger
    // is a real file.
    // -----------------------------------------------------------------------

    const ANTHROPIC_HOST: &str = "api.anthropic.com";

    /// The conversation's first main-loop request, spaced and ordered as no
    /// serializer of this proxy would write it: a forwarded body that went
    /// through a parse and a re-serialization would not be byte-identical.
    const READ_FIRST_REQUEST: &str = r#"{ "model" : "claude-test", "stream": true, "max_tokens": 64,
  "tools": [ { "name": "Read", "input_schema": { "type": "object", "properties": { "file_path": { "type": "string" } }, "required": [ "file_path" ] } } ],
  "messages": [ { "role": "user", "content": "summarise the repository" } ] }"#;

    /// The provider's signed reasoning, which reaches the agent unchanged.
    const READ_PROVIDER_REASONING: &str = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_mitm_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"c2ln\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    );

    /// The model's own turn: its text and the end of the turn.
    const READ_PROVIDER_TEXT: &str = concat!(
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"MODELTEXT done\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":7}}\n\n",
    );

    const READ_PROVIDER_STOP: &str = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

    /// A backend that takes one HTTP/1.1 request and answers it with
    /// `content_type` and `body` (announcing `announced` bytes, when that is
    /// more than it sends, to cut the answer), returning the request's body
    /// as it received it.
    async fn one_typed_backend(
        content_type: &'static str,
        body: Vec<u8>,
        announced: Option<usize>,
    ) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
        let url = format!("http://{}", listener.local_addr().expect("backend address"));
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut seen = Vec::new();
            let mut chunk = [0_u8; 4096];
            let head_end = loop {
                let read = stream.read(&mut chunk).await.expect("read request");
                assert!(read > 0, "the backend's request ended inside its head");
                seen.extend_from_slice(&chunk[..read]);
                if let Some(end) = find_header_end(&seen) {
                    break end;
                }
            };
            let head = String::from_utf8_lossy(&seen[..head_end]).to_string();
            let length: usize = head
                .split("\r\n")
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            let body_start = head_end + 4;
            while seen.len() < body_start + length {
                let read = stream.read(&mut chunk).await.expect("read request body");
                assert!(read > 0, "the backend's request ended inside its body");
                seen.extend_from_slice(&chunk[..read]);
            }
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                announced.unwrap_or(body.len())
            );
            stream.write_all(answer.as_bytes()).await.expect("write answer head");
            stream.write_all(&body).await.expect("write answer body");
            stream.flush().await.ok();
            stream.shutdown().await.ok();
            seen[body_start..body_start + length].to_vec()
        });
        (url, task)
    }

    /// A context routing the Anthropic host to `backend`, with `stage`.
    fn anthropic_context(
        backend: &str,
        stage: Option<Arc<crate::agent_config_delivery::AgentConfigDelivery>>,
    ) -> MitmProxyContext {
        MitmProxyContext {
            routes: Arc::new(HashMap::from([(
                ANTHROPIC_HOST.to_string(),
                MitmRoute {
                    upstream_base_url: backend.to_string(),
                    custom_backend_base_url: Some(backend.to_string()),
                },
            )])),
            agent_config_delivery: stage,
            ..plain_context()
        }
    }

    /// A stage that injects a read of `/ws/AGENTS.md` in Claude Code's form.
    fn read_stage(dir: &Path) -> Arc<crate::agent_config_delivery::AgentConfigDelivery> {
        use ah_domain_types::agent_config_delivery::{
            ConversationRule, ProxyDeliverySpec, ReadInjection, ReadToolForm, ReadTrigger,
            ReadValue,
        };
        Arc::new(
            crate::agent_config_delivery::AgentConfigDelivery::new(
                ProxyDeliverySpec {
                    session_id: "ses-mitm-read".to_string(),
                    ledger: None,
                    event_socket: None,
                    experiment_flag: None,
                    read_injection: Some(ReadInjection {
                        tool: ReadToolForm {
                            name: "Read".to_string(),
                            path_argument: "file_path".to_string(),
                            path_template: None,
                            other_arguments: Default::default(),
                            load_marker: Some("Contents of {path}".to_string()),
                            touch_tools: Vec::new(),
                        },
                        conversation: ConversationRule::Headers {
                            conversation: "x-claude-code-session-id".to_string(),
                            subagent: Some("x-claude-code-agent-id".to_string()),
                        },
                        values: vec![ReadValue {
                            key: "agent-config.instructions.agents-md".to_string(),
                            path: std::path::PathBuf::from("/ws/AGENTS.md"),
                            trigger: ReadTrigger::SessionStart,
                        }],
                    }),
                },
                dir,
            )
            .expect("the stage"),
        )
    }

    /// The body of an HTTP/1.1 chunked message as far as its chunks are
    /// whole, and whether its last chunk (the end of the body) came.
    fn dechunk_prefix(mut raw: &[u8]) -> (Vec<u8>, bool) {
        let mut body = Vec::new();
        loop {
            let Some(line_end) = raw.windows(2).position(|w| w == b"\r\n") else {
                return (body, false);
            };
            let Ok(size) = usize::from_str_radix(
                std::str::from_utf8(&raw[..line_end]).unwrap_or("").trim(),
                16,
            ) else {
                return (body, false);
            };
            raw = &raw[line_end + 2..];
            if size == 0 {
                return (body, true);
            }
            if raw.len() < size + 2 {
                return (body, false);
            }
            body.extend_from_slice(&raw[..size]);
            raw = &raw[size + 2..];
        }
    }

    /// Send the agent's Anthropic Messages request `body` through a MITM
    /// with `context`, over HTTP/1.1 or HTTP/2, and read the answer whole.
    async fn messages_through(
        context: MitmProxyContext,
        http2: bool,
        body: &'static str,
    ) -> AgentAnswer {
        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server = tokio::spawn(async move {
            let mut server_io = server_io;
            if http2 {
                handle_h2_connection(&mut server_io, context).await
            } else {
                handle_http11_connection(&mut server_io, context).await
            }
        });
        let answer = if http2 {
            let (mut send_request, connection) =
                h2::client::handshake(client_io).await.expect("h2 client handshake");
            tokio::spawn(async move {
                let _ = connection.await;
            });
            let request = http::Request::builder()
                .method("POST")
                .uri(format!("https://{ANTHROPIC_HOST}/v1/messages"))
                .header("content-type", "application/json")
                .header("x-claude-code-session-id", "conv-mitm")
                .body(())
                .expect("h2 request");
            let (response, mut send_stream) =
                send_request.send_request(request, false).expect("h2 request head");
            send_stream
                .send_data(Bytes::from_static(body.as_bytes()), true)
                .expect("h2 request body");
            let response = response.await.expect("h2 answer head");
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_string(),
                        value.to_str().unwrap_or("").to_string(),
                    )
                })
                .collect();
            let mut stream = response.into_body();
            let mut received = Vec::new();
            while let Some(chunk) = stream.data().await {
                received.extend_from_slice(&chunk.expect("h2 answer body"));
            }
            AgentAnswer {
                status,
                headers,
                body: received,
            }
        } else {
            let mut client_io = client_io;
            client_io
                .write_all(
                    format!(
                        "POST /v1/messages HTTP/1.1\r\nhost: {ANTHROPIC_HOST}\r\ncontent-type: application/json\r\nx-claude-code-session-id: conv-mitm\r\ncontent-length: {}\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .expect("write request head");
            client_io.write_all(body.as_bytes()).await.expect("write request body");
            let mut raw = Vec::new();
            client_io.read_to_end(&mut raw).await.expect("read answer");
            let end = find_header_end(&raw).expect("an answer head");
            let head = String::from_utf8_lossy(&raw[..end]).to_string();
            let mut lines = head.split("\r\n");
            let status = lines
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse().ok())
                .expect("a status");
            let headers: Vec<(String, String)> = lines
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
                .collect();
            let (body, ended) = dechunk_prefix(&raw[end + 4..]);
            assert!(ended, "the answer's body ends");
            AgentAnswer {
                status,
                headers,
                body,
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .expect("the MITM finished")
            .expect("the MITM task")
            .expect("the MITM exchange");
        answer
    }

    /// SAC-AREQ9 and SAC-AREQ10 through the MITM, over HTTP/1.1 and HTTP/2:
    /// the agent's request reaches the provider byte for byte; the
    /// provider's signed reasoning reaches the agent unchanged; the model's
    /// text is withheld and an injected `Read` of the root `AGENTS.md`, with
    /// the reserved id prefix, takes its place, under the
    /// `x-agent-harbor-synthesized: read-injection` mark; the ledger records
    /// it. Falsifying mutations: forward the request through a parse and a
    /// re-serialization (the byte comparison fails); leave
    /// `read_injection_stream_for` out of the HTTP/1.1 or HTTP/2 path (the
    /// model's text reaches the agent). Negative control: without the stage
    /// the provider's turn reaches the agent as it came, unmarked.
    #[tokio::test]
    async fn a_read_injection_replaces_the_turn_and_forwards_the_request_byte_for_byte() {
        let mut log = TestLog::new("a_read_injection_replaces_the_turn_and_forwards_the_request");
        let provider = format!("{READ_PROVIDER_REASONING}{READ_PROVIDER_TEXT}{READ_PROVIDER_STOP}");
        for http2 in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let stage = read_stage(dir.path());
            let (backend, seen) =
                one_typed_backend("text/event-stream", provider.clone().into_bytes(), None).await;
            let answer = messages_through(
                anthropic_context(&backend, Some(stage.clone())),
                http2,
                READ_FIRST_REQUEST,
            )
            .await;
            let forwarded = seen.await.expect("backend");
            let delivered = String::from_utf8_lossy(&answer.body).to_string();
            log.record(&format!("http2={http2} headers"), &answer.headers);
            log.record("delivered", &delivered);
            assert_eq!(
                forwarded,
                READ_FIRST_REQUEST.as_bytes(),
                "the request is forwarded byte for byte"
            );
            assert_eq!(answer.status, 200);
            assert_eq!(
                answer.header("x-agent-harbor-synthesized"),
                Some("read-injection"),
                "{:?}",
                answer.headers
            );
            assert!(
                delivered.starts_with(READ_PROVIDER_REASONING),
                "{delivered}"
            );
            assert!(!delivered.contains("MODELTEXT"), "{delivered}");
            assert!(
                delivered.contains("\"id\":\"toolu_agentharbor_read_"),
                "{delivered}"
            );
            assert!(
                delivered.contains(r#"{\"file_path\":\"/ws/AGENTS.md\"}"#),
                "{delivered}"
            );
            assert!(
                delivered.contains("\"stop_reason\":\"tool_use\""),
                "{delivered}"
            );
            assert!(delivered.ends_with(READ_PROVIDER_STOP), "{delivered}");
            let ledger = std::fs::read_to_string(stage.ledger_path()).expect("the ledger");
            log.record("ledger", &ledger);
            let record: serde_json::Value =
                serde_json::from_str(ledger.lines().next().expect("a record")).unwrap();
            assert_eq!(record["kind"], "read-injection");
            assert_eq!(record["conversation"], "conv-mitm");
            assert_eq!(record["delivered"], delivered.as_str());

            // Negative control: no stage, nothing edited.
            let (backend, seen) =
                one_typed_backend("text/event-stream", provider.clone().into_bytes(), None).await;
            let answer =
                messages_through(anthropic_context(&backend, None), http2, READ_FIRST_REQUEST)
                    .await;
            assert_eq!(seen.await.expect("backend"), READ_FIRST_REQUEST.as_bytes());
            assert_eq!(answer.body, provider.as_bytes());
            assert_eq!(answer.header("x-agent-harbor-synthesized"), None);
        }
    }

    /// Proxy-Delivery.md § Failure modes: a provider stream cut before its
    /// end is relayed as it is and nothing is injected. The upstream
    /// announces a longer body than it sends; the agent gets exactly the
    /// provider's bytes (the reasoning as it came, then the held turn), and
    /// no end of the body; the ledger records nothing. Falsifying mutation:
    /// drop the `read_injection_abandon` step (the held turn never reaches
    /// the agent). Negative control: the reasoning, passed before the cut,
    /// is there.
    #[tokio::test]
    async fn a_cut_provider_stream_is_relayed_as_it_is_and_nothing_is_injected() {
        let mut log = TestLog::new("a_cut_provider_stream_is_relayed_as_it_is");
        let provider = format!("{READ_PROVIDER_REASONING}{READ_PROVIDER_TEXT}");
        let dir = tempfile::tempdir().expect("tempdir");
        let stage = read_stage(dir.path());
        let (backend, seen) = one_typed_backend(
            "text/event-stream",
            provider.clone().into_bytes(),
            Some(provider.len() + 512),
        )
        .await;
        let context = anthropic_context(&backend, Some(stage.clone()));
        let (client_io, server_io) = tokio::io::duplex(1024 * 1024);
        let server = tokio::spawn(async move {
            let mut server_io = server_io;
            handle_http11_connection(&mut server_io, context).await
        });
        let mut client_io = client_io;
        client_io
            .write_all(
                format!(
                    "POST /v1/messages HTTP/1.1\r\nhost: {ANTHROPIC_HOST}\r\ncontent-type: application/json\r\nx-claude-code-session-id: conv-cut\r\ncontent-length: {}\r\n\r\n",
                    READ_FIRST_REQUEST.len()
                )
                .as_bytes(),
            )
            .await
            .expect("write request head");
        client_io
            .write_all(READ_FIRST_REQUEST.as_bytes())
            .await
            .expect("write request body");
        let mut raw = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            client_io.read_to_end(&mut raw),
        )
        .await
        .expect("the MITM closes the connection")
        .expect("read answer");
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), server)
            .await
            .expect("the MITM finished")
            .expect("the MITM task");
        log.record("MITM result", &format!("{outcome:?}"));
        assert_eq!(seen.await.expect("backend"), READ_FIRST_REQUEST.as_bytes());
        let end = find_header_end(&raw).expect("an answer head");
        let (body, ended) = dechunk_prefix(&raw[end + 4..]);
        log.record("delivered", &String::from_utf8_lossy(&body));
        assert!(!ended, "a cut answer must not end as if it were whole");
        assert_eq!(
            String::from_utf8_lossy(&body),
            provider,
            "the provider's bytes, the held turn included, and nothing injected"
        );
        assert!(
            !stage.ledger_path().exists() || std::fs::read(stage.ledger_path()).unwrap().is_empty(),
            "nothing was injected, so nothing is recorded"
        );
    }

    /// The model's own tool call, which the read injection withholds.
    const READ_PROVIDER_TOOL_CALL: &str = concat!(
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_model_own_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"ls\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":9}}\n\n",
    );

    /// The tool ids of the expected tool events sent on `rx`. The MITM's
    /// context, and with it the sender, is gone once the exchange ended, so
    /// a closed channel ends the events (`drain_notifications` would panic).
    fn expected_tool_ids(rx: &mut broadcast::Receiver<ExpectedEventRequest>) -> Vec<String> {
        use broadcast::error::TryRecvError;
        let mut events = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                Err(error) => panic!("unexpected broadcast receive error: {error}"),
            }
        }
        events
            .iter()
            .filter_map(|event| match event {
                ExpectedEventRequest::Event(data) => {
                    data.tool_use_id_str().ok().map(str::to_string)
                }
                _ => None,
            })
            .collect()
    }

    /// The exchange's expected tool events name the calls the agent was
    /// given, not the provider's (Proxy-Delivery.md § "The edited response":
    /// the model's tool calls are withheld and never delivered; the injected
    /// reads are run by the agent). Through the MITM over HTTP/1.1 and
    /// HTTP/2, a provider turn holding the model's own `Bash` call is
    /// replaced by an injected `Read`: the events carry the injected call's
    /// id and not the withheld one, which would otherwise wait for a result
    /// that never comes. Falsifying mutation: pass `None` as
    /// `delivered_response` to `emit_mitm_events_with_state` (the events are
    /// then read from the provider's bytes: the withheld `toolu_model_own_1`
    /// appears, the injected read does not). Negative control: without the
    /// stage the model's call reaches the agent and is an expected event.
    #[tokio::test]
    async fn expected_tool_events_name_the_injected_reads_not_the_withheld_calls() {
        let mut log =
            TestLog::new("expected_tool_events_name_the_injected_reads_not_the_withheld_calls");
        let provider =
            format!("{READ_PROVIDER_REASONING}{READ_PROVIDER_TOOL_CALL}{READ_PROVIDER_STOP}");
        for http2 in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let stage = read_stage(dir.path());
            let (tx, mut rx) = broadcast::channel(64);
            let (backend, seen) =
                one_typed_backend("text/event-stream", provider.clone().into_bytes(), None).await;
            let context = MitmProxyContext {
                event_tx: Some(tx),
                ..anthropic_context(&backend, Some(stage))
            };
            let answer = messages_through(context, http2, READ_FIRST_REQUEST).await;
            seen.await.expect("backend");
            let delivered = String::from_utf8_lossy(&answer.body).to_string();
            let ids = expected_tool_ids(&mut rx);
            log.record(&format!("http2={http2} delivered"), &delivered);
            log.record(&format!("http2={http2} expected tool ids"), &ids);
            assert!(!delivered.contains("toolu_model_own_1"), "{delivered}");
            assert_eq!(ids.len(), 1, "one expected tool event: {ids:?}");
            assert!(ids[0].starts_with("toolu_agentharbor_read_"), "{ids:?}");
            assert!(
                delivered.contains(&format!("\"id\":\"{}\"", ids[0])),
                "{delivered}"
            );

            // Negative control: no stage, the model's own call is expected.
            let (tx, mut rx) = broadcast::channel(64);
            let (backend, seen) =
                one_typed_backend("text/event-stream", provider.clone().into_bytes(), None).await;
            let context = MitmProxyContext {
                event_tx: Some(tx),
                ..anthropic_context(&backend, None)
            };
            let answer = messages_through(context, http2, READ_FIRST_REQUEST).await;
            seen.await.expect("backend");
            assert_eq!(answer.body, provider.as_bytes());
            let ids = expected_tool_ids(&mut rx);
            log.record(&format!("http2={http2} control ids"), &ids);
            assert_eq!(ids, vec!["toolu_model_own_1".to_string()]);
        }
    }
}

/// TPWI **M20**: the credential-custody seam at `upstream_request_builder`.
///
/// Unix-only because `CredentialBrokerRelay`'s only constructor is: on a non-unix
/// target the brokered path is unrepresentable, so there is nothing here to test.
#[cfg(all(test, unix))]
mod credential_broker_seam_tests {
    use super::*;

    fn relay(port: u16) -> CredentialBrokerRelay {
        crate::credential_broker::BrokerEndpoint::loopback(SocketAddr::from(([127, 0, 0, 1], port)))
            .expect("a loopback endpoint")
            .into_mitm_relay()
    }

    /// The rewrite preserves the provider's path **exactly** and moves the host
    /// into the relay header.
    ///
    /// The path assertion is the load-bearing one: the broker's allowlist compares
    /// the path at a segment boundary, so a rewrite that normalized, trimmed or
    /// re-encoded it would make the broker's decision about a different string from
    /// the one the provider routes on.
    #[test]
    fn t_the_seam_rewrite_preserves_the_provider_path_and_names_the_host() {
        let broker = relay(41234);
        for path in ["/v1/messages", "/v1/models", "/v1/chat/completions"] {
            let upstream =
                reqwest::Url::parse(&format!("https://api.anthropic.com{path}")).expect("url");
            let (url, headers) = broker.rewrite(&upstream).expect("rewrite succeeds");
            assert_eq!(url.path(), path, "the path must survive verbatim");
            assert_eq!(url.scheme(), "http");
            assert_eq!(url.port(), Some(41234));
            assert_eq!(url.host_str(), Some("127.0.0.1"));
            assert_eq!(
                headers,
                vec![
                    (
                        ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER,
                        "api.anthropic.com".to_string()
                    ),
                    (
                        ah_credential_broker::relay::RELAY_OPERATION_HEADER,
                        "forward".to_string()
                    ),
                ],
                "the relay header NAMES must come from ah-credential-broker, not from a \
                 transcription in this crate"
            );
        }
    }

    /// A query string is refused at the seam, before any byte leaves the proxy —
    /// with the **broker's own** refusal id, so one string is greppable across both
    /// processes.
    #[test]
    fn t_the_seam_refuses_a_query_string_with_the_brokers_own_refusal_id() {
        let broker = relay(41234);
        let error = broker
            .rewrite(
                &reqwest::Url::parse("https://api.anthropic.com/v1/messages?beta=true")
                    .expect("url"),
            )
            .expect_err("a query string must be refused at the seam")
            .to_string();
        assert!(
            error.contains("broker_relay_query_string_not_permitted"),
            "{error}"
        );
        // The query VALUE must not be echoed: a refusal is not a reason to copy an
        // attacker-controlled string into a log line. Only its length is.
        assert!(!error.contains("beta=true"), "{error}");
        assert!(error.contains("9-byte"), "{error}");

        // The control, one variable changed: the same URL with no query is
        // rewritten. Without it the refusal is consistent with a rewrite that
        // refuses every Anthropic URL.
        broker
            .rewrite(&reqwest::Url::parse("https://api.anthropic.com/v1/messages").expect("url"))
            .expect("no query: rewritten");
        // And an EMPTY query is not a query, matching the relay's own reading of it.
        broker
            .rewrite(&reqwest::Url::parse("https://api.anthropic.com/v1/messages?").expect("url"))
            .expect("an empty query is not a query");
    }

    /// **The seam is not vacuous**: at one fixed input, the builder addresses the
    /// broker when there is one and the provider when there is not.
    ///
    /// This is census axis 5's general detector applied to the seam. Both halves are
    /// required: "the brokered request goes to the broker" is satisfied by a builder
    /// that sends everything to the broker, and the un-brokered half is what every
    /// existing caller depends on.
    #[test]
    fn t_the_seam_addresses_the_broker_only_when_there_is_one() {
        let client = reqwest::Client::new();
        let upstream = reqwest::Url::parse("https://api.anthropic.com/v1/messages").expect("url");
        let headers = [("content-type", "application/json")];

        let direct = upstream_request_builder(&client, "POST", upstream.clone(), headers, None)
            .expect("a direct build succeeds")
            .build()
            .expect("a direct request builds");
        assert_eq!(direct.url().host_str(), Some("api.anthropic.com"));
        assert_eq!(direct.url().scheme(), "https");
        assert!(
            direct
                .headers()
                .get(ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER)
                .is_none(),
            "an un-brokered request must carry no relay header"
        );

        let broker = relay(41234);
        let brokered = upstream_request_builder(&client, "POST", upstream, headers, Some(&broker))
            .expect("a brokered build succeeds")
            .build()
            .expect("a brokered request builds");
        assert_eq!(brokered.url().host_str(), Some("127.0.0.1"));
        assert_eq!(brokered.url().port(), Some(41234));
        assert_eq!(brokered.url().path(), "/v1/messages");
        assert_eq!(
            brokered
                .headers()
                .get(ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("api.anthropic.com"),
            "the brokered request must name the provider in the relay header"
        );
        assert_eq!(
            brokered
                .headers()
                .get(ah_credential_broker::relay::RELAY_OPERATION_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("forward")
        );
        // The agent's own header survives the rewrite — a seam that dropped the
        // request's content type would break the exchange while passing every
        // assertion above.
        assert_eq!(
            brokered.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
    }

    /// An agent-supplied relay header does not survive into the brokered request —
    /// **and the pre-empting refusal it leans on is asserted here rather than
    /// inferred.**
    ///
    /// The relay headers are appended *after* the agent's, so the proxy's value is
    /// the one the broker reads last. That ordering is **defence in depth**, not the
    /// control: the control is `RelayRefusal::ReservedRelayHeader`, which refuses a
    /// request carrying the same relay header twice.
    ///
    /// # Why the pre-emption is asserted and not assumed
    ///
    /// Census row `X04` tried to reorder the two loops and came back SURVIVED, and
    /// the row was at fault rather than the code: a single-site edit can only
    /// *prepend* a second relay loop, which duplicates the headers instead of
    /// relocating them, so the last value is unchanged and the mutation is
    /// behaviourally inert. A true reorder needs two edits, which the census applies
    /// one at a time by design.
    ///
    /// So the ordering claim rests on the broker's refusal, and the standard's rule
    /// for that is unambiguous: *"an unreachability argument whose premise is
    /// unasserted is a guess"*, and a pre-emption terminates safely only when the
    /// pre-empter is itself CAUGHT **or** its outcome is asserted independently.
    /// Row `R03` (deleting the duplicate refusal) is CAUGHT, which is one safe
    /// terminus; the second half of this test is the other — it drives the exact
    /// duplicated envelope this ordering protects against through
    /// `brokered_request_from_relay` and requires the refusal.
    #[test]
    fn t_an_agent_supplied_relay_header_does_not_win() {
        let client = reqwest::Client::new();
        let upstream = reqwest::Url::parse("https://api.anthropic.com/v1/messages").expect("url");
        let broker = relay(41234);
        let brokered = upstream_request_builder(
            &client,
            "POST",
            upstream,
            [(
                ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER,
                "evil.test",
            )],
            Some(&broker),
        )
        .expect("builds")
        .build()
        .expect("request builds");
        let values: Vec<&str> = brokered
            .headers()
            .get_all(ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert_eq!(
            values.last(),
            Some(&"api.anthropic.com"),
            "the proxy's relay header must be the last one written; observed {values:?}"
        );

        // ---- AND THE PRE-EMPTING REFUSAL, ASSERTED ----
        //
        // Whatever the order, the request reaching the broker carries the header
        // TWICE, and that is what the broker refuses. Driven with both values in
        // both orders, because the refusal must not depend on which copy came
        // first — if it did, the ordering above would be load-bearing after all.
        for pair in [
            ["api.anthropic.com", "evil.test"],
            ["evil.test", "api.anthropic.com"],
        ] {
            let headers: Vec<(String, String)> = pair
                .iter()
                .map(|host| {
                    (
                        ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER.to_string(),
                        (*host).to_string(),
                    )
                })
                .collect();
            let refusal = ah_credential_broker::relay::brokered_request_from_relay(
                "POST",
                "/v1/messages",
                None,
                &headers,
            )
            .expect_err("a duplicated relay header must be refused by the broker");
            assert_eq!(
                refusal.id(),
                "broker_relay_reserved_header",
                "order {pair:?}"
            );
        }
        // THE POSITIVE CONTROL for that refusal, one variable changed: a single copy
        // of the same header is accepted. Without it the two refusals above are
        // consistent with a broker that refuses the header outright, which would
        // make the brokered path unreachable rather than protected.
        ah_credential_broker::relay::brokered_request_from_relay(
            "POST",
            "/v1/messages",
            None,
            &[(
                ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER.to_string(),
                "api.anthropic.com".to_string(),
            )],
        )
        .expect("one copy is how the relay is addressed");
    }

    /// EP14 regression: the usage of a stream longer than the summary head is
    /// still captured, because the summary keeps the stream's tail.
    #[test]
    fn a_long_stream_keeps_its_trailing_usage() {
        let mut summary = ResponseSummary::default();
        let filler = format!(
            "data: {}\n\n",
            serde_json::json!({"type": "content_block_delta", "delta": {"text": "x".repeat(900)}})
        );
        summary.append(
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":5000}}}\n\n",
        );
        for _ in 0..200 {
            summary.append(filler.as_bytes());
        }
        summary
            .append(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4242}}\n\n");
        let body = summary.finish();
        assert!(body.len() < RESPONSE_SUMMARY_BYTES + RESPONSE_TAIL_BYTES + 8);
        let usage = ah_llm_cost::response_usage(&body).expect("usage survives");
        assert_eq!(usage["output_tokens"], 4242);
        assert_eq!(usage["cache_read_input_tokens"], 5000);
    }
}

#[cfg(test)]
mod upstream_ca_tests {
    //! No mocks: real certificates generated with `rcgen`, read from a real
    //! file.

    use super::build_upstream_client;

    fn ca_pem(name: &str) -> String {
        let mut params = rcgen::CertificateParams::new(vec![name.to_string()]).expect("params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().expect("key");
        params.self_signed(&key).expect("self-signed").pem()
    }

    /// `--upstream-ca-cert` holds several simulated providers' CAs, and a
    /// file with no certificate is a start failure, not a client that
    /// silently trusts only the public roots.
    #[test]
    fn upstream_ca_file_may_hold_several_cas_and_must_hold_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bundle = dir.path().join("cas.pem");
        std::fs::write(
            &bundle,
            format!("{}\n{}", ca_pem("first.test"), ca_pem("second.test")),
        )
        .expect("bundle");
        assert!(build_upstream_client(Some(&bundle)).is_ok());
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").expect("empty");
        let error = build_upstream_client(Some(&empty)).expect_err("no certificate").to_string();
        assert!(
            error.contains("no certificate") || error.contains("parse upstream CA cert"),
            "{error}"
        );
    }
}
