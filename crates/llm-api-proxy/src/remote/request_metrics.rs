// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request accounting of `serve-remote`'s listeners (OBS-AREQ19, milestone
//! OBS-M16; `specs/Remote-LLM-Proxy.md` § Metrics, "Request accounting").
//!
//! Every HTTP request the listener (and its `--admin-listen` socket) answers
//! is counted, timed and attributed, in the families the hub exports for its
//! own requests (`ah_hub_http_*`, `ah-hub-metrics`), under this crate's
//! prefix, with the same suffixes, label names, label values and buckets, so
//! one dashboard covers both services:
//!
//! - [`HTTP_REQUESTS_TOTAL`]`{method, route, status_class, credential_kind}`: a
//!   counter, counted when the request ENDS (a `CONNECT` tunnel or a
//!   credential-shim link when it closes);
//! - [`HTTP_REQUEST_DURATION_SECONDS`]`{method, route, credential_kind}`: a
//!   histogram of the time from the request's head to its response head (not
//!   to the end of a stream or a tunnel), in the hub's
//!   [`HTTP_DURATION_BOUNDS`];
//! - [`HTTP_REQUESTS_IN_FLIGHT`]`{route, credential_kind}`: the requests whose
//!   response has not finished, open tunnels and links included.
//!
//! # Bounded labels
//!
//! Every label value is one of a fixed set, so the number of series is
//! bounded whatever the traffic: `route` is a template ([`Route`] names
//! them; `/p/{host}/{path}`, never the provider host or the path), `method`
//! one of [`METHODS`] or `other`, `status_class` one of [`STATUS_CLASSES`],
//! and `credential_kind` one of [`CredentialKind`]. No label carries a device, a
//! token or its digest, a capture session, an account or a provider host;
//! those belong to the logs.
//!
//! # Cost
//!
//! Atomic counters and histograms on the request path only. The credential kind
//! is read from the form of the presented credential (its header and
//! scheme), which the listener already holds, never by verifying it again.
//! The status is read from the response's first bytes as they are written
//! ([`Answered`]), so no handler changes how it answers.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use ah_hub_metrics::hub::HTTP_DURATION_BOUNDS;
use ah_hub_metrics::registry::{Counter, Family, Gauge, Histogram};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The request counter (`ah_hub_http_requests_total`'s counterpart).
pub const HTTP_REQUESTS_TOTAL: &str = "ah_llm_proxy_http_requests_total";
/// The latency histogram (`ah_hub_http_request_duration_seconds`'s
/// counterpart).
pub const HTTP_REQUEST_DURATION_SECONDS: &str = "ah_llm_proxy_http_request_duration_seconds";
/// The in-flight gauge (`ah_hub_http_requests_in_flight`'s counterpart).
pub const HTTP_REQUESTS_IN_FLIGHT: &str = "ah_llm_proxy_http_requests_in_flight";

/// The route templates the listeners answer. A request whose target matches
/// none of them is [`Route::UNMATCHED`], as on the hub.
pub struct Route;

impl Route {
    /// Public liveness, either listener.
    pub const HEALTH: &'static str = "/.well-known/agent-harbor/health";
    /// The admin status document.
    pub const STATUS: &'static str = "/.well-known/agent-harbor/status";
    /// The admin Prometheus exposition.
    pub const METRICS: &'static str = "/.well-known/agent-harbor/metrics";
    /// The admin socket's short spellings of the three.
    pub const SHORT_HEALTH: &'static str = "/health";
    /// See [`Self::SHORT_HEALTH`].
    pub const SHORT_STATUS: &'static str = "/status";
    /// See [`Self::SHORT_HEALTH`].
    pub const SHORT_METRICS: &'static str = "/metrics";
    /// The proxy CA's certificate.
    pub const CA_PEM: &'static str = "/.well-known/agent-harbor/proxy-ca.pem";
    /// The proxy CA's metadata.
    pub const CA_JSON: &'static str = "/.well-known/agent-harbor/proxy-ca.json";
    /// Opening a capture session.
    pub const CAPTURE_SESSIONS: &'static str = "/.well-known/agent-harbor/capture-sessions";
    /// Reading a capture session's request records.
    pub const CAPTURE_REQUESTS: &'static str =
        "/.well-known/agent-harbor/capture-sessions/{id}/requests";
    /// The credential shim's link.
    pub const CREDENTIAL_SHIM: &'static str = "/.well-known/agent-harbor/credential-shim";
    /// A `CONNECT` tunnel, whatever host it names.
    pub const CONNECT: &'static str = "{authority}";
    /// A base-URL request, whatever provider host and path it names.
    pub const BASE_URL: &'static str = "/p/{host}/{path}";
    /// Anything else, including a request whose head could not be read.
    pub const UNMATCHED: &'static str = "unmatched";

    /// Every template, for the bounded-label checks.
    pub const ALL: [&'static str; 14] = [
        Self::HEALTH,
        Self::STATUS,
        Self::METRICS,
        Self::SHORT_HEALTH,
        Self::SHORT_STATUS,
        Self::SHORT_METRICS,
        Self::CA_PEM,
        Self::CA_JSON,
        Self::CAPTURE_SESSIONS,
        Self::CAPTURE_REQUESTS,
        Self::CREDENTIAL_SHIM,
        Self::CONNECT,
        Self::BASE_URL,
        Self::UNMATCHED,
    ];

    /// Whether `route` is one of the admin surface's routes, whose callers
    /// present an admin credential rather than a device's.
    fn is_admin(route: &str) -> bool {
        [
            Self::HEALTH,
            Self::STATUS,
            Self::METRICS,
            Self::SHORT_HEALTH,
            Self::SHORT_STATUS,
            Self::SHORT_METRICS,
        ]
        .contains(&route)
    }
}

/// The `method` label values besides `other`: the methods of RFC 9110 §9
/// (<https://www.rfc-editor.org/rfc/rfc9110#section-9>) and `PATCH`
/// (RFC 5789).
pub const METHODS: [&str; 9] = [
    "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "CONNECT", "TRACE",
];

/// The `method` label of a request method: its standard name, whatever its
/// case, or `other`, so a client cannot mint series with made-up methods.
pub fn method_label(method: &str) -> &'static str {
    METHODS
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(method))
        .unwrap_or("other")
}

/// The `status_class` label values, the hub's exactly. `404` and `409`
/// stand on their own because they mark wasted calls; `4xx` is every other
/// client error.
pub const STATUS_CLASSES: [&str; 7] = ["1xx", "2xx", "3xx", "404", "409", "4xx", "5xx"];

/// The `status_class` label of a response status.
pub fn status_class(status: u16) -> &'static str {
    match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        404 => "404",
        409 => "409",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

/// The kind of credential a request PRESENTS, in the hub's vocabulary
/// (`ah_hub_http_*`'s `credential_kind`): read from the header's form,
/// never verified, with no cryptography, so a refused credential keeps its
/// kind. Never a device, a token, a session or an account.
///
/// What reaches this listener:
///
/// - [`Self::Bearer`]: a device token, in `Bearer` form (the device side
///   opening a capture session and reading its records) or in `Basic` form
///   with a capture session (the device relay's tunnels, base-URL requests
///   and credential-shim link): the route tells those callers apart; or an
///   admin token on the admin surface (an operator, the scraper);
/// - [`Self::None`]: no credential;
/// - [`Self::Other`]: a credential of no known form, or more than one.
///
/// `Webui`, `Sdk`, `Recording`, `ApiKey`, `Service` and `Share` complete
/// the hub's set; no credential this listener accepts has those forms, so
/// they never appear here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// The web UI's session cookie.
    Webui,
    /// An SDK token.
    Sdk,
    /// A recording-upload token.
    Recording,
    /// An API key.
    ApiKey,
    /// The remote proxy's service token (`ahps_`), which the proxy presents
    /// to the hub.
    Service,
    /// A snapshot share token (`ahct_`).
    Share,
    /// A bearer token: here, a device token (either header form) or an
    /// admin token.
    Bearer,
    /// No credential.
    None,
    /// A credential of no known form.
    Other,
}

impl CredentialKind {
    /// Every kind, for the bounded-label checks.
    pub const ALL: [Self; 9] = [
        Self::Webui,
        Self::Sdk,
        Self::Recording,
        Self::ApiKey,
        Self::Service,
        Self::Share,
        Self::Bearer,
        Self::None,
        Self::Other,
    ];

    /// The `credential_kind` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webui => "webui",
            Self::Sdk => "sdk",
            Self::Recording => "recording",
            Self::ApiKey => "api_key",
            Self::Service => "service",
            Self::Share => "share",
            Self::Bearer => "bearer",
            Self::None => "none",
            Self::Other => "other",
        }
    }

    /// The kind of credential a request to `route` presents in `headers`.
    ///
    /// A device route reads `Proxy-Authorization` only (`Authorization` is
    /// the provider's header, forwarded); the admin surface reads either.
    /// Only header names and the scheme word are looked at: no decoding, no
    /// verification, no token comparison.
    pub fn of_request(route: &str, headers: &[(String, String)]) -> Self {
        let mut credentials = headers.iter().filter(|(name, _)| {
            name.eq_ignore_ascii_case("proxy-authorization")
                || (Route::is_admin(route) && name.eq_ignore_ascii_case("authorization"))
        });
        let Some((_, value)) = credentials.next() else {
            return Self::None;
        };
        if credentials.next().is_some() {
            return Self::Other;
        }
        let mut words = value.split_whitespace();
        let scheme = words.next().unwrap_or_default();
        let has_credentials = words.next().is_some();
        if has_credentials
            && (scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic"))
        {
            Self::Bearer
        } else {
            Self::Other
        }
    }
}

/// The three request families of one process.
pub struct RequestMetrics {
    total: Family<Counter>,
    duration: Family<Histogram>,
    in_flight: Family<Gauge>,
}

impl Default for RequestMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for RequestMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RequestMetrics")
    }
}

impl RequestMetrics {
    /// Empty families. A family is rendered from its first request.
    pub fn new() -> Self {
        Self {
            total: Family::new(
                HTTP_REQUESTS_TOTAL,
                "HTTP requests answered, by route template, method, status class and \
                 credential kind; a tunnel or a shim link counts when it ends.",
                &["method", "route", "status_class", "credential_kind"],
                Counter::default,
            ),
            duration: Family::new(
                HTTP_REQUEST_DURATION_SECONDS,
                "Time from a request's head to its response head, by route template, method and \
                 credential kind.",
                &["method", "route", "credential_kind"],
                || Histogram::new(HTTP_DURATION_BOUNDS),
            ),
            in_flight: Family::new(
                HTTP_REQUESTS_IN_FLIGHT,
                "Requests whose response has not finished, open tunnels and shim links included, \
                 by route template and credential kind.",
                &["route", "credential_kind"],
                Gauge::default,
            ),
        }
    }

    /// Start accounting for one request whose head was read (or could not
    /// be: [`Route::UNMATCHED`], method `other`). It is in flight until the
    /// returned record drops, which counts it. `method` is a raw method;
    /// `route` must be one of [`Route::ALL`].
    pub fn begin(
        self: &Arc<Self>,
        method: &str,
        route: &'static str,
        credential: CredentialKind,
    ) -> RequestRecord {
        debug_assert!(
            Route::ALL.contains(&route),
            "{route} is not a route template"
        );
        let pending = Pending {
            metrics: Arc::clone(self),
            method: method_label(method),
            route,
            credential: credential.as_str(),
            arrived: Instant::now(),
            status: AtomicU16::new(0),
        };
        self.in_flight.with(&[route, pending.credential]).inc();
        RequestRecord(Arc::new(pending))
    }

    /// Append the three families to a Prometheus text exposition (a family
    /// with no request yet is left out, as the hub's registry does).
    pub fn render(&self, out: &mut String) {
        self.total.render(out);
        self.duration.render(out);
        self.in_flight.render(out);
    }
}

/// One request being accounted for. Dropping it ends the request: it leaves
/// the in-flight gauge and is counted with the status its response wrote.
#[derive(Debug)]
pub struct RequestRecord(Arc<Pending>);

#[derive(Debug)]
struct Pending {
    metrics: Arc<RequestMetrics>,
    method: &'static str,
    route: &'static str,
    credential: &'static str,
    arrived: Instant,
    /// The response's status, `0` until its head is written; a request
    /// that ends at `0` was never answered and is not counted.
    status: AtomicU16,
}

impl Pending {
    /// The response head with `status` was written: time the request. Only
    /// the first head counts (a `CONNECT` tunnel's inner traffic never
    /// reaches here; see [`Answered`]).
    fn answered(&self, status: u16) {
        if self
            .status
            .compare_exchange(0, status, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.metrics
                .duration
                .with(&[self.method, self.route, self.credential])
                .observe_duration(self.arrived.elapsed());
        }
    }
}

impl RequestRecord {
    /// Record the response status directly, for a response written without
    /// an [`Answered`] stream (tests, and callers that know it).
    pub fn answered(&self, status: u16) {
        self.0.answered(status);
    }
}

impl Drop for RequestRecord {
    fn drop(&mut self) {
        let pending = &self.0;
        let metrics = &pending.metrics;
        metrics.in_flight.with(&[pending.route, pending.credential]).dec();
        // As on the hub, the counter counts answered requests: one that
        // ended with no response head (the client went away, a write failed)
        // left the in-flight gauge and is otherwise not counted.
        let status = pending.status.load(Ordering::Acquire);
        if status != 0 {
            metrics
                .total
                .with(&[
                    pending.method,
                    pending.route,
                    status_class(status),
                    pending.credential,
                ])
                .inc();
        }
    }
}

/// The length of the status line's prefix that carries the status:
/// `HTTP/1.1 200` (RFC 9112 §4, <https://www.rfc-editor.org/rfc/rfc9112#section-4>).
const STATUS_PREFIX_LEN: usize = 12;

/// A connection's stream that reads each response's status from the first
/// bytes written after [`Answered::watch`], and tells the request's record.
///
/// After that prefix nothing written is inspected, so a tunnel's or a
/// stream's body costs nothing. Reads pass through untouched.
#[derive(Debug)]
pub struct Answered<S> {
    inner: S,
    watching: Option<Arc<Pending>>,
    prefix: [u8; STATUS_PREFIX_LEN],
    seen: usize,
}

impl<S> Answered<S> {
    /// Wrap a connection's stream.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            watching: None,
            prefix: [0; STATUS_PREFIX_LEN],
            seen: 0,
        }
    }

    /// Read the next response's status for `record`.
    pub fn watch(&mut self, record: &RequestRecord) {
        self.watching = Some(Arc::clone(&record.0));
        self.seen = 0;
    }

    /// Feed bytes the inner stream accepted.
    fn wrote(&mut self, bytes: &[u8]) {
        if self.watching.is_none() {
            return;
        }
        let take = bytes.len().min(STATUS_PREFIX_LEN - self.seen);
        self.prefix[self.seen..self.seen + take].copy_from_slice(&bytes[..take]);
        self.seen += take;
        if self.seen == STATUS_PREFIX_LEN {
            if let (Some(pending), Some(status)) =
                (self.watching.take(), parse_status(&self.prefix))
            {
                pending.answered(status);
            }
        }
    }
}

/// The status of a `HTTP/1.x NNN` prefix, if it is one.
fn parse_status(prefix: &[u8; STATUS_PREFIX_LEN]) -> Option<u16> {
    if !prefix.starts_with(b"HTTP/1.") || prefix[8] != b' ' {
        return None;
    }
    let digits = &prefix[9..12];
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let status = digits.iter().fold(0u16, |status, digit| status * 10 + u16::from(digit - b'0'));
    (100..=999).contains(&status).then_some(status)
}

impl<S: AsyncRead + Unpin> AsyncRead for Answered<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Answered<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = &poll {
            let written = *written;
            self.wrote(&buf[..written]);
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests;
