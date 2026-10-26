// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP and gRPC broker: a reverse proxy that authenticates the session,
//! decides every request, injects the credential and meters the response.
//!
//! - **Who.** Every request carries `Authorization: AhSessionToken <token>`
//!   (for gRPC, the `authorization` metadata). The header is removed before
//!   the request goes upstream, with every other credential header the
//!   client sent (`proxy-authorization`, and the endpoint's `auth-header`),
//!   so the client cannot choose the credential and the token never leaves
//!   the host.
//! - **What.** An HTTP request's operation is `METHOD /path` (the query is
//!   not part of it); a gRPC call's is its method path
//!   (`/package.Service/Method`). A path the upstream might read differently
//!   from the broker (`.` or `..` segments, `//`, a backslash, or an encoded
//!   `.`, `/` or `\`) is refused, so a path cannot slip past the allowlist
//!   through normalization. A read-only HTTP endpoint admits only `GET`,
//!   `HEAD` and `OPTIONS`; a gRPC call does not say whether it writes, so on
//!   a gRPC endpoint only the allowlist (or a human) admits a call, read-only
//!   or not. Upgrades (WebSocket) and `CONNECT` are refused: an upgraded
//!   stream could not be inspected.
//! - **The credential.** It is injected into the endpoint's `auth-header`
//!   (`authorization: Bearer <secret>` by default), marked sensitive. The
//!   upstream response is scanned for the injected value and the bare secret,
//!   in headers, body and trailers, and every occurrence is replaced by `*`
//!   of the same length, so an upstream that echoes request headers (a debug
//!   endpoint) does not hand the agent the credential.
//! - **How much.** Response body bytes are charged to the session's ledger as
//!   they stream; a response that does not fit is cut off with a stream
//!   error at the limit.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Instant;

use ah_config_types::data_sources::{
    EndpointProtocol, EndpointSource, EndpointUpstream, UpstreamTlsMode,
};
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode, Uri};
use http_body::{Body, Frame};
use http_body_util::{BodyExt, Empty, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpStream;

use crate::budget::EndpointLedger;
use crate::gate::{AuditEvent, AuditKind, GateRefusal, SessionGate};
use crate::pg::upstream::UpstreamIo;
use crate::policy::{Classification, Operation, OperationPolicy, Verdict};
use crate::secret::Secret;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type ProxyBody = BoxBody<Bytes, BoxError>;

/// Headers that belong to one hop and are never forwarded
/// (<https://www.rfc-editor.org/rfc/rfc9110#section-7.6.1>).
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "transfer-encoding",
    "upgrade",
    "trailer",
];

/// Request headers that ask a server to treat a request as another method
/// (Google APIs, ASP.NET, Symfony and others honour one of them), so a `GET`
/// the read-only rule admits could be a `DELETE` upstream. They are never
/// forwarded.
const METHOD_OVERRIDES: &[&str] = &[
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
];

/// The shortest secret the response scan looks for; a shorter one would
/// match ordinary content.
const MIN_REDACTED_LEN: usize = 8;

/// One endpoint's HTTP or gRPC broker.
pub(crate) struct HttpBroker {
    endpoint: Arc<EndpointSource>,
    gate: Arc<dyn SessionGate>,
    policy: OperationPolicy,
    ledger: Arc<EndpointLedger>,
    joined: Arc<AtomicBool>,
    /// The header that carries the credential, and its value.
    auth_name: HeaderName,
    auth_value: HeaderValue,
    /// What the response scan replaces.
    redactions: Arc<Vec<Vec<u8>>>,
    tls: Option<Arc<rustls::ClientConfig>>,
    grpc: bool,
}

/// Per-connection state: the token this connection already presented, and
/// (gRPC) the upstream HTTP/2 connection its requests share.
#[derive(Default)]
struct ConnectionState {
    authenticated: std::sync::Mutex<Option<[u8; 32]>>,
    h2: tokio::sync::Mutex<Option<hyper::client::conn::http2::SendRequest<ProxyBody>>>,
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).into()
}

impl HttpBroker {
    pub(crate) fn new(
        endpoint: Arc<EndpointSource>,
        secret: Secret,
        gate: Arc<dyn SessionGate>,
        ledger: Arc<EndpointLedger>,
        joined: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let grpc = endpoint.protocol == EndpointProtocol::Grpc;
        let secret_text = secret
            .expose_str()
            .ok_or_else(|| "the credential is not text".to_string())?
            .trim()
            .to_string();
        let auth_name = HeaderName::from_bytes(endpoint.auth_header.as_bytes())
            .map_err(|_| "auth-header is not a header name".to_string())?;
        let raw_value = if auth_name == header::AUTHORIZATION {
            format!("Bearer {secret_text}")
        } else {
            secret_text.clone()
        };
        let mut auth_value = HeaderValue::from_str(&raw_value)
            .map_err(|_| "the credential cannot be sent in a header".to_string())?;
        auth_value.set_sensitive(true);
        let mut redactions = Vec::new();
        for pattern in [raw_value.into_bytes(), secret_text.into_bytes()] {
            if pattern.len() >= MIN_REDACTED_LEN && !redactions.contains(&pattern) {
                redactions.push(pattern);
            }
        }
        // Longest first, so the injected value is masked whole.
        redactions.sort_by_key(|pattern| std::cmp::Reverse(pattern.len()));
        let tls = match endpoint.upstream_tls {
            UpstreamTlsMode::Verify => {
                let alpn: &[&[u8]] = if grpc { &[b"h2"] } else { &[b"http/1.1"] };
                Some(
                    crate::tls_client::client_config(endpoint.upstream_ca.as_deref(), None, alpn)
                        .map_err(|e| e.to_string())?,
                )
            }
            UpstreamTlsMode::Disable => None,
        };
        Ok(Self {
            policy: OperationPolicy::new(&endpoint, false),
            endpoint,
            gate,
            ledger,
            joined,
            auth_name,
            auth_value,
            redactions: Arc::new(redactions),
            tls,
            grpc,
        })
    }

    fn source(&self) -> &str {
        &self.endpoint.source
    }

    fn protocol(&self) -> &'static str {
        if self.grpc { "grpc" } else { "http" }
    }

    fn event(&self, kind: AuditKind, admitted: bool, reason: &'static str) -> AuditEvent {
        AuditEvent::new(kind, self.source(), self.protocol(), admitted, reason)
    }

    /// Serve one client connection (HTTP/1.1, or HTTP/2 with prior
    /// knowledge, which gRPC clients use for `http://` URLs).
    pub(crate) async fn serve(self: Arc<Self>, stream: TcpStream) {
        let _ = stream.set_nodelay(true);
        let state = Arc::new(ConnectionState::default());
        let service = hyper::service::service_fn(move |request| {
            let broker = self.clone();
            let state = state.clone();
            async move { Ok::<_, Infallible>(broker.handle(request, &state).await) }
        });
        let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
        if let Err(error) = builder.serve_connection(TokioIo::new(stream), service).await {
            tracing::debug!(%error, "endpoint broker: an http connection ended");
        }
    }

    /// A refusal the client can read: JSON for HTTP, a trailers-only
    /// response with `grpc-status` for gRPC.
    fn refusal(
        &self,
        status: StatusCode,
        grpc_status: u32,
        code: &str,
        message: &str,
    ) -> Response<ProxyBody> {
        let message = format!("Agent Harbor endpoint broker: {message}");
        if self.grpc {
            let mut response = Response::new(empty());
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/grpc"),
            );
            response.headers_mut().insert("grpc-status", HeaderValue::from(grpc_status));
            if let Ok(value) = HeaderValue::from_str(&percent_encode_grpc_message(&message)) {
                response.headers_mut().insert("grpc-message", value);
            }
            return response;
        }
        let body = serde_json::json!({ "error": code, "message": message }).to_string();
        let mut response = Response::new(full(Bytes::from(body)));
        *response.status_mut() = status;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        response
    }

    async fn authenticate(
        &self,
        request: &Request<Incoming>,
        state: &ConnectionState,
    ) -> Result<(), GateRefusal> {
        let token = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix(crate::SESSION_TOKEN_SCHEME))
            .and_then(|rest| rest.strip_prefix(' '))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                GateRefusal::new(
                    "data-auth-required",
                    "present the session's capability token: Authorization: AhSessionToken \
                     $AH_SESSION_TOKEN",
                )
            })?;
        let presented = digest(token.as_bytes());
        if *state.authenticated.lock().unwrap_or_else(|e| e.into_inner()) == Some(presented) {
            return Ok(());
        }
        self.gate.authenticate(token).await?;
        *state.authenticated.lock().unwrap_or_else(|e| e.into_inner()) = Some(presented);
        Ok(())
    }

    /// The operation a request performs.
    fn operation(&self, request: &Request<Incoming>) -> Operation {
        let path = request.uri().path();
        let method = request.method();
        let canonical = if self.grpc {
            path.to_string()
        } else {
            format!("{method} {path}")
        };
        let refused = |reason: &'static str, detail: &str| Operation {
            canonical: canonical.clone(),
            shape: canonical.clone(),
            classification: Classification::Refused {
                reason,
                detail: detail.to_string(),
            },
        };
        if !path_is_unambiguous(path) {
            return refused(
                "ambiguous-path",
                "the request path has `.` or `..` segments, `//`, a backslash or an encoded `.`, \
                 `/` or `\\`, which the upstream might read differently",
            );
        }
        if method == Method::CONNECT || request.headers().contains_key(header::UPGRADE) {
            return refused(
                "upgrade",
                "upgrades and CONNECT cannot be inspected, so they are refused",
            );
        }
        let classification = if self.grpc {
            let is_grpc = request.method() == Method::POST
                && request
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("application/grpc"));
            if !is_grpc {
                return refused("not-grpc", "a gRPC endpoint accepts only gRPC calls");
            }
            Classification::Opaque
        } else if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            Classification::ReadOnly
        } else {
            Classification::MayWrite {
                reason: "method-may-write",
                detail: format!("{method} requests may write"),
            }
        };
        Operation {
            shape: canonical.clone(),
            canonical,
            classification,
        }
    }

    async fn handle(
        &self,
        request: Request<Incoming>,
        state: &ConnectionState,
    ) -> Response<ProxyBody> {
        if let Err(refusal) = self.authenticate(&request, state).await {
            let _ = self.gate.audit(&self.event(AuditKind::Connection, false, refusal.code)).await;
            return self.refusal(StatusCode::UNAUTHORIZED, 16, refusal.code, &refusal.message);
        }
        let operation = self.operation(&request);
        let mut verdict = self.policy.decide(&operation, self.gate.as_ref()).await;
        if verdict.is_admitted() {
            if let Err(exhausted) = self.ledger.has_room(Instant::now()) {
                verdict = Verdict::Refuse {
                    reason: "budget-exhausted",
                    message: exhausted.message(),
                    approval: verdict.approval(),
                };
            }
        }
        if verdict.is_admitted() && !self.joined.load(Ordering::Acquire) {
            match self.gate.first_use().await {
                Ok(()) => self.joined.store(true, Ordering::Release),
                Err(GateRefusal { code, message }) => {
                    verdict = Verdict::Refuse {
                        reason: code,
                        message,
                        approval: verdict.approval(),
                    };
                }
            }
        }
        let mut event = self
            .event(
                AuditKind::Operation,
                verdict.is_admitted(),
                verdict.reason(),
            )
            .with_operation(&operation.shape, &operation.canonical);
        event.approval = verdict.approval().map(|outcome| outcome.as_str());
        let audited = self.gate.audit(&event).await;
        match verdict {
            Verdict::Refuse {
                reason, message, ..
            } => {
                let (status, grpc) = match reason {
                    "budget-exhausted" => (StatusCode::TOO_MANY_REQUESTS, 8),
                    "ambiguous-path" | "not-grpc" => (StatusCode::BAD_REQUEST, 3),
                    _ => (StatusCode::FORBIDDEN, 7),
                };
                return self.refusal(status, grpc, reason, &message);
            }
            Verdict::Admit { .. } => {
                if let Err(error) = audited {
                    return self.refusal(
                        StatusCode::SERVICE_UNAVAILABLE,
                        14,
                        "audit-unavailable",
                        &format!("the request could not be audited, so it was not sent ({error})"),
                    );
                }
            }
        }
        match self.forward(request, state).await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(source = %self.source(), %error, "endpoint broker: the upstream request failed");
                self.refusal(StatusCode::BAD_GATEWAY, 14, "upstream-unavailable", &error)
            }
        }
    }

    async fn connect(&self) -> Result<Pin<Box<dyn UpstreamIo>>, String> {
        let EndpointUpstream::Http { host, port, .. } = &self.endpoint.upstream else {
            return Err("the endpoint is not an http endpoint".into());
        };
        let tcp = TcpStream::connect((host.as_str(), *port))
            .await
            .map_err(|error| format!("the upstream is unreachable: {}", error.kind()))?;
        let _ = tcp.set_nodelay(true);
        match &self.tls {
            Some(config) => {
                let name = crate::tls_client::server_name(host).map_err(|e| e.to_string())?;
                let stream = tokio_rustls::TlsConnector::from(config.clone())
                    .connect(name, tcp)
                    .await
                    .map_err(|error| format!("the upstream's TLS handshake failed: {error}"))?;
                Ok(Box::pin(stream))
            }
            None => Ok(Box::pin(tcp)),
        }
    }

    /// The upstream request: the client's, re-targeted, with the hop-by-hop
    /// and credential headers removed and the endpoint's credential added.
    fn upstream_request(&self, request: Request<Incoming>) -> Result<Request<ProxyBody>, String> {
        let EndpointUpstream::Http {
            scheme,
            host,
            port,
            base_path,
        } = &self.endpoint.upstream
        else {
            return Err("the endpoint is not an http endpoint".into());
        };
        let (mut parts, body) = request.into_parts();
        let path_and_query = parts.uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
        let default_port = if scheme == "https" { 443 } else { 80 };
        let authority = match (host.contains(':'), *port == default_port) {
            (true, true) => format!("[{host}]"),
            (true, false) => format!("[{host}]:{port}"),
            (false, true) => host.clone(),
            (false, false) => format!("{host}:{port}"),
        };
        let target = format!("{base_path}{path_and_query}");
        parts.uri = if self.grpc {
            Uri::builder()
                .scheme(scheme.as_str())
                .authority(authority.as_str())
                .path_and_query(target.as_str())
                .build()
        } else {
            Uri::builder().path_and_query(target.as_str()).build()
        }
        .map_err(|_| "the request cannot be re-targeted".to_string())?;
        strip_hop_by_hop(&mut parts.headers);
        parts.headers.remove(header::AUTHORIZATION);
        parts.headers.remove(&self.auth_name);
        parts.headers.remove(header::HOST);
        for name in METHOD_OVERRIDES {
            parts.headers.remove(*name);
        }
        // The response scan reads the body as the upstream sends it: a
        // compressed body would carry an echoed credential past it, and the
        // session chooses `accept-encoding`. Ask for an identity body.
        parts.headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        if !self.grpc {
            parts.headers.insert(
                header::HOST,
                HeaderValue::from_str(&authority)
                    .map_err(|_| "invalid upstream host".to_string())?,
            );
        }
        parts.headers.insert(self.auth_name.clone(), self.auth_value.clone());
        parts.version = if self.grpc {
            http::Version::HTTP_2
        } else {
            http::Version::HTTP_11
        };
        Ok(Request::from_parts(
            parts,
            body.map_err(|e| Box::new(e) as BoxError).boxed(),
        ))
    }

    async fn forward(
        &self,
        request: Request<Incoming>,
        state: &ConnectionState,
    ) -> Result<Response<ProxyBody>, String> {
        let upstream_request = self.upstream_request(request)?;
        let response = if self.grpc {
            let mut sender = {
                let mut shared = state.h2.lock().await;
                match shared.as_ref() {
                    Some(sender) if !sender.is_closed() => sender.clone(),
                    _ => {
                        let io = self.connect().await?;
                        let (sender, connection) = hyper::client::conn::http2::handshake(
                            TokioExecutor::new(),
                            TokioIo::new(io),
                        )
                        .await
                        .map_err(|error| {
                            format!("the upstream HTTP/2 handshake failed: {error}")
                        })?;
                        tokio::spawn(async move {
                            let _ = connection.await;
                        });
                        *shared = Some(sender.clone());
                        sender
                    }
                }
            };
            sender
                .send_request(upstream_request)
                .await
                .map_err(|error| format!("the upstream call failed: {error}"))?
        } else {
            let io = self.connect().await?;
            let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io))
                .await
                .map_err(|error| format!("the upstream handshake failed: {error}"))?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            sender
                .send_request(upstream_request)
                .await
                .map_err(|error| format!("the upstream request failed: {error}"))?
        };
        let (mut parts, body) = response.into_parts();
        strip_hop_by_hop(&mut parts.headers);
        redact_headers(&mut parts.headers, &self.redactions);
        let metered = MeteredBody {
            inner: body,
            ledger: self.ledger.clone(),
            redactor: Redactor::new(self.redactions.clone()),
            bytes: 0,
            trailers: None,
            finished: false,
            cut: None,
            on_end: Some(UsageRecorder {
                gate: self.gate.clone(),
                event: self.event(AuditKind::Usage, true, "returned"),
            }),
        };
        Ok(Response::from_parts(parts, metered.boxed()))
    }
}

fn empty() -> ProxyBody {
    Empty::<Bytes>::new().map_err(|never| match never {}).boxed()
}

fn full(bytes: Bytes) -> ProxyBody {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

fn strip_hop_by_hop(headers: &mut HeaderMap) {
    // Headers named by `Connection` are hop-by-hop too.
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(*name);
    }
    // `te` is hop-by-hop except `te: trailers`, which gRPC requires.
    let trailers_only = headers
        .get(header::TE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("trailers"));
    if !trailers_only {
        headers.remove(header::TE);
    }
}

fn redact_headers(headers: &mut HeaderMap, patterns: &[Vec<u8>]) {
    if patterns.is_empty() {
        return;
    }
    for value in headers.values_mut() {
        let bytes = value.as_bytes();
        if patterns.iter().any(|pattern| contains(bytes, pattern)) {
            *value = HeaderValue::from_static("[redacted by the Agent Harbor endpoint broker]");
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

/// Whether a request path means the same thing to every reader: it starts
/// with `/`, has no empty, `.` or `..` segment (except a trailing `/`), no
/// backslash, and no percent-encoded `.`, `/` or `\`. A segment's path
/// parameters (`;…`, RFC 3986 § 3.3) do not count: Java servlet containers
/// strip them before resolving dot segments, so `/v1/..;/admin` is
/// `/admin` there.
fn path_is_unambiguous(path: &str) -> bool {
    if !path.starts_with('/') || path.contains('\\') {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c", "%00"].iter().any(|encoded| lower.contains(encoded)) {
        return false;
    }
    let segments: Vec<&str> = path[1..].split('/').collect();
    let last = segments.len().saturating_sub(1);
    segments.iter().enumerate().all(|(index, segment)| {
        let empty_ok = index == last && !segment.contains(';');
        let name = segment.split(';').next().unwrap_or_default();
        !(matches!(name, "." | "..") || (name.is_empty() && !empty_ok))
    })
}

/// `grpc-message` is percent-encoded
/// (<https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md>).
fn percent_encode_grpc_message(message: &str) -> String {
    let mut out = String::new();
    for byte in message.bytes() {
        if (0x20..=0x7e).contains(&byte) && byte != b'%' {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Replaces every occurrence of the patterns in a byte stream with `*` of
/// the same length, holding back just enough bytes to catch an occurrence
/// split across chunks.
struct Redactor {
    patterns: Arc<Vec<Vec<u8>>>,
    held: Vec<u8>,
    hold: usize,
}

impl Redactor {
    fn new(patterns: Arc<Vec<Vec<u8>>>) -> Self {
        let hold = patterns.iter().map(Vec::len).max().unwrap_or(1).saturating_sub(1);
        Self {
            patterns,
            held: Vec::new(),
            hold,
        }
    }

    fn mask(&self, buffer: &mut [u8]) {
        for pattern in self.patterns.iter() {
            let len = pattern.len();
            let mut at = 0;
            while at + len <= buffer.len() {
                if &buffer[at..at + len] == pattern.as_slice() {
                    buffer[at..at + len].fill(b'*');
                    at += len;
                } else {
                    at += 1;
                }
            }
        }
    }

    /// Feed a chunk; what may be emitted now.
    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.patterns.is_empty() {
            return chunk.to_vec();
        }
        let mut buffer = std::mem::take(&mut self.held);
        buffer.extend_from_slice(chunk);
        self.mask(&mut buffer);
        let keep = self.hold.min(buffer.len());
        self.held = buffer.split_off(buffer.len() - keep);
        buffer
    }

    /// The end of the stream: what is still held.
    fn finish(&mut self) -> Vec<u8> {
        let mut rest = std::mem::take(&mut self.held);
        self.mask(&mut rest);
        rest
    }
}

/// Writes the usage record of one response when its body ends.
struct UsageRecorder {
    gate: Arc<dyn SessionGate>,
    event: AuditEvent,
}

impl UsageRecorder {
    fn record(self, bytes: u64, admitted: bool) {
        let UsageRecorder { gate, mut event } = self;
        event.bytes = Some(bytes);
        event.admitted = admitted;
        if !admitted {
            event.reason = "budget-exhausted";
        }
        // Dropped outside a runtime (at shutdown) there is nobody to write to.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = gate.audit(&event).await {
                tracing::error!(%error, "endpoint broker: a usage record could not be written");
            }
        });
    }
}

/// The upstream response body, charged to the ledger and scanned for the
/// credential as it streams.
struct MeteredBody {
    inner: Incoming,
    ledger: Arc<EndpointLedger>,
    redactor: Redactor,
    bytes: u64,
    trailers: Option<HeaderMap>,
    finished: bool,
    /// Set when the budget ran out mid-stream: the error the next poll
    /// returns, after what still fitted was relayed.
    cut: Option<String>,
    on_end: Option<UsageRecorder>,
}

impl MeteredBody {
    fn end(&mut self, admitted: bool) {
        if let Some(recorder) = self.on_end.take() {
            recorder.record(self.bytes, admitted);
        }
    }
}

impl Body for MeteredBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = &mut *self;
        loop {
            if let Some(message) = this.cut.take() {
                this.end(false);
                return Poll::Ready(Some(Err(message.into())));
            }
            if this.finished {
                if let Some(trailers) = this.trailers.take() {
                    return Poll::Ready(Some(Ok(Frame::trailers(trailers))));
                }
                this.end(true);
                return Poll::Ready(None);
            }
            match Pin::new(&mut this.inner).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Err(error))) => {
                    this.end(true);
                    return Poll::Ready(Some(Err(Box::new(error))));
                }
                Poll::Ready(Some(Ok(frame))) => {
                    let frame = match frame.into_data() {
                        Ok(data) => {
                            if let Err((fits, exhausted)) =
                                this.ledger.charge_bytes_up_to(data.len() as u64, Instant::now())
                            {
                                // Relay what still fits, then cut the stream.
                                this.cut = Some(exhausted.message());
                                this.bytes += fits;
                                let mut out = this.redactor.push(&data[..fits as usize]);
                                out.extend(this.redactor.finish());
                                if !out.is_empty() {
                                    return Poll::Ready(Some(Ok(Frame::data(Bytes::from(out)))));
                                }
                                continue;
                            }
                            this.bytes += data.len() as u64;
                            let out = this.redactor.push(&data);
                            if out.is_empty() {
                                continue;
                            }
                            return Poll::Ready(Some(Ok(Frame::data(Bytes::from(out)))));
                        }
                        Err(frame) => frame,
                    };
                    if let Ok(mut trailers) = frame.into_trailers() {
                        redact_headers(&mut trailers, &this.redactor.patterns);
                        this.trailers = Some(trailers);
                    }
                    // Trailers end the body: emit what is held first.
                    this.finished = true;
                    let rest = this.redactor.finish();
                    if !rest.is_empty() {
                        return Poll::Ready(Some(Ok(Frame::data(Bytes::from(rest)))));
                    }
                }
                Poll::Ready(None) => {
                    this.finished = true;
                    let rest = this.redactor.finish();
                    if !rest.is_empty() {
                        return Poll::Ready(Some(Ok(Frame::data(Bytes::from(rest)))));
                    }
                }
            }
        }
    }
}

impl Drop for MeteredBody {
    fn drop(&mut self) {
        // A client that hangs up mid-stream still leaves a usage record.
        self.end(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_paths_are_refused() {
        for ok in [
            "/",
            "/v1/items",
            "/v1/items/",
            "/v1/items%20x",
            "/pkg.Svc/Method",
            "/v1/items;v=2",
        ] {
            assert!(path_is_unambiguous(ok), "{ok}");
        }
        for bad in [
            "v1",
            "/v1/../admin",
            "/v1/./x",
            "//admin",
            "/v1//x",
            "/v1/%2e%2e/admin",
            "/v1%2Fadmin",
            "/v1\\admin",
            "/a/%5cb",
            // Path parameters a servlet container strips before it
            // resolves dot segments.
            "/v1/..;/admin",
            "/v1/..;x=1/admin",
            "/v1/.;/x",
            "/v1/;x/admin",
            "/v1/;",
        ] {
            assert!(!path_is_unambiguous(bad), "{bad}");
        }
    }

    #[test]
    fn the_redactor_masks_secrets_split_across_chunks() {
        let secret = b"fixture-token-0123456789".to_vec();
        let mut redactor = Redactor::new(Arc::new(vec![secret.clone()]));
        let mut out = redactor.push(b"{\"auth\":\"Bearer fixture-tok");
        out.extend(redactor.push(b"en-0123"));
        out.extend(redactor.push(b"456789\"}"));
        out.extend(redactor.finish());
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            format!("{{\"auth\":\"Bearer {}\"}}", "*".repeat(secret.len()))
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-echo",
            HeaderValue::from_static("Bearer fixture-token-0123456789"),
        );
        redact_headers(&mut headers, &[secret]);
        assert!(!headers["x-echo"].to_str().unwrap().contains("fixture-token"));
    }
}
