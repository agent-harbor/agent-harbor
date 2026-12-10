// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Main REST API client implementation

use ah_rest_api_contract::*;
use reqwest::{
    Client as HttpClient, Method, RequestBuilder, Response, StatusCode,
    header::{
        ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG,
        HeaderMap, HeaderName, HeaderValue, IF_MATCH, RANGE,
    },
};
use serde::{Deserialize, de::DeserializeOwned};
use url::Url;

use crate::auth::{AuthConfig, AuthMethod, CredentialRenewal};
use crate::error::{RestClientError, RestClientResult};
use crate::event_stream::EventStream;
use crate::sse::SessionEventStream;
use crate::team::{
    AddTeamMemberRequest, ChangeTeamMemberRoleRequest, CreateTeamRequest, MoveWorkspaceRequest,
    RenameTeamRequest, Team, TeamInvitation, TeamInvitationRequest, TeamMember,
};
use std::sync::Arc;

mod telemetry_badge;
pub use telemetry_badge::{
    ORG_TELEMETRY_BADGE_SETTINGS_PATH, TELEMETRY_BADGE_CONFIG_PATH, TelemetryBadgeSvgQuery,
    telemetry_badge_svg_path,
};

const AHR_CONTENT_TYPE: &str = "application/vnd.ah.ahr";
const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const HEADER_LAST_EVENT_SEQ: &str = "X-AH-Last-Event-Seq";
const HEADER_FRAME_COUNT: &str = "X-AH-Frame-Count";
const HEADER_AH_SESSION_ID: &str = "X-Ah-Session-Id";
const HEADER_AH_EXPORT_FORMAT: &str = "X-Ah-Export-Format";

/// Raw conversation export document returned for non-JSON formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationExportDocument {
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
    pub content_disposition: Option<String>,
    pub filename: Option<String>,
    pub session_id: Option<String>,
    pub format: Option<String>,
}

/// Raw branch-head file bytes returned by `GET /api/v1/branches/{id}/files/{path}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHarborFsBranchFileDocument {
    pub bytes: Vec<u8>,
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub accept_ranges: Option<String>,
    pub branch_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub path: Option<String>,
}

/// Raw AgentHarborFS CAS blob returned by `GET /api/v1/agentharborfs/blobs/{algo}/{hash}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHarborFsBlobDocument {
    pub bytes: Vec<u8>,
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub algorithm: Option<String>,
    pub hash: Option<String>,
}

/// AgentHarborFS manifest plus response headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHarborFsManifestDocument {
    pub manifest: AgentHarborFsManifestResponse,
    pub etag: Option<String>,
}

/// Snapshot-carrying AgentHarborFS AHR bytes returned by export endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHarborFsAhrDocument {
    pub bytes: Vec<u8>,
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub etag: Option<String>,
    pub source_kind: Option<String>,
    pub source_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub manifest_hash: Option<String>,
    pub include_snapshot: Option<String>,
    pub carried_blobs: Option<usize>,
    pub carried_bytes: Option<u64>,
}

/// Raw session snapshot file bytes returned by `GET /api/v1/sessions/{id}/files/content/{path}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFileDocument {
    pub bytes: Vec<u8>,
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub accept_ranges: Option<String>,
    pub session_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub path: Option<String>,
}

/// Raw editor stash bytes returned by `GET /api/v1/sessions/{id}/stash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorStashDocument {
    pub bytes: Vec<u8>,
    pub status: StatusCode,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub accept_ranges: Option<String>,
    pub task_id: Option<String>,
    pub editor_pid: Option<String>,
    pub basename: Option<String>,
}

/// Which HTTP version a [`PersistentTransport`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpVersionPreference {
    /// Whatever the server negotiates: HTTP/2 over TLS when the server offers
    /// it through ALPN, HTTP/1.1 otherwise. A plaintext URL gets HTTP/1.1.
    Negotiate,
    /// HTTP/2 without negotiation ("prior knowledge", RFC 9113 §3.3), the only
    /// way to multiplex over a plaintext `http://` URL. A server that speaks
    /// only HTTP/1.1 fails the connection, so a caller keeps a fallback.
    Http2PriorKnowledge,
    /// HTTP/1.1 only.
    Http1Only,
}

/// HTTP transport settings for a client that holds one long-lived connection
/// to its server and reuses it for every request and stream
/// ([`RestClient::with_persistent_transport`]).
///
/// - HTTP/2 ([`HttpVersionPreference`]) multiplexes concurrent requests and
///   the event stream onto one TCP/TLS connection; HTTP/2 PING keep-alives
///   detect a dead peer even while the connection is idle
///   (<https://docs.rs/reqwest/0.12/reqwest/struct.ClientBuilder.html#method.http2_keep_alive_interval>).
/// - Over HTTP/1.1 idle keep-alive connections are kept (one per host) instead
///   of being closed after the default 90-second idle timeout.
/// - Redirects are never followed: the credential belongs to the configured
///   URL, and a redirect must not carry it, or the client's identity, to
///   another endpoint.
#[derive(Debug, Clone)]
pub struct PersistentTransport {
    pub version: HttpVersionPreference,
    /// Bound on establishing a connection.
    pub connect_timeout: std::time::Duration,
    /// TCP keep-alive probe interval (`SO_KEEPALIVE`).
    pub tcp_keepalive: std::time::Duration,
    /// HTTP/2 PING interval; a PING unanswered within
    /// [`Self::http2_keep_alive_timeout`] closes the connection.
    pub http2_keep_alive_interval: std::time::Duration,
    pub http2_keep_alive_timeout: std::time::Duration,
}

impl Default for PersistentTransport {
    fn default() -> Self {
        Self {
            version: HttpVersionPreference::Negotiate,
            connect_timeout: std::time::Duration::from_secs(10),
            tcp_keepalive: std::time::Duration::from_secs(30),
            http2_keep_alive_interval: std::time::Duration::from_secs(20),
            http2_keep_alive_timeout: std::time::Duration::from_secs(10),
        }
    }
}

impl PersistentTransport {
    fn apply(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        let builder = builder
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(self.connect_timeout)
            .tcp_keepalive(self.tcp_keepalive)
            .pool_idle_timeout(None)
            .pool_max_idle_per_host(1)
            .http2_keep_alive_interval(self.http2_keep_alive_interval)
            .http2_keep_alive_timeout(self.http2_keep_alive_timeout)
            .http2_keep_alive_while_idle(true);
        match self.version {
            HttpVersionPreference::Negotiate => builder,
            HttpVersionPreference::Http2PriorKnowledge => builder.http2_prior_knowledge(),
            HttpVersionPreference::Http1Only => builder.http1_only(),
        }
    }
}

/// REST API client for agent-harbor service
#[derive(Debug, Clone)]
pub struct RestClient {
    http_client: HttpClient,
    base_url: Url,
    /// Further base URLs of the same server (a `[servers.<name>]` entry's
    /// `fallback_urls`, Self-Hosted-Fleet.md §3.10): the other origins
    /// [`Self::get_response_via`] and [`Self::request_json_with_headers_via`]
    /// may address. Each shares the base URL's scheme, port and path
    /// ([`Self::with_alternate_bases`]).
    alternate_bases: Arc<Vec<Url>>,
    auth: AuthConfig,
    /// Renews the credential after a `401` ([`Self::with_credential_renewal`]).
    renewal: Option<RenewalHook>,
    /// CA certificates trusted for this server besides the system roots
    /// ([`crate::trust`]), kept so every rebuild of the HTTP transport
    /// ([`Self::with_connect_timeout`], [`Self::with_persistent_transport`])
    /// trusts them too.
    server_anchors: Vec<reqwest::Certificate>,
}

/// A [`CredentialRenewal`] plus the credential it last produced.
///
/// The renewed credential is shared by every clone of the client, so one
/// renewal serves every later request instead of each one first presenting the
/// refused credential again.
#[derive(Clone)]
struct RenewalHook {
    renewal: Arc<dyn CredentialRenewal>,
    renewed: Arc<std::sync::RwLock<Option<AuthMethod>>>,
    /// The configured credential is already known to be expired: renew it
    /// before the first request instead of presenting it once to be refused.
    due: Arc<std::sync::atomic::AtomicBool>,
}

// Manual `Debug`: the renewed credential is a secret, and the renewal object is
// opaque. Only whether a renewal is configured (and has produced a credential)
// is rendered.
impl std::fmt::Debug for RenewalHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let renewed = self.renewed.read().map(|guard| guard.is_some()).unwrap_or(false);
        f.debug_struct("RenewalHook").field("renewed", &renewed).finish_non_exhaustive()
    }
}

impl RestClient {
    /// Create a new REST client
    pub fn new(base_url: Url, auth: AuthConfig) -> Self {
        let anchors = crate::trust::anchors_for(&base_url);
        let http_client = Self::http_client_builder(&anchors)
            .build()
            .expect("Failed to create HTTP client");

        Self {
            http_client,
            base_url,
            alternate_bases: Arc::new(Vec::new()),
            auth,
            renewal: None,
            server_anchors: anchors,
        }
    }

    /// Name further addresses of the same server, tried by a caller that
    /// walks them in order (Self-Hosted-Fleet.md §3.10, "Server address
    /// resolution and fallback"): `alternates` are a catalog entry's
    /// `fallback_urls`. Each must share the base URL's scheme, port and path,
    /// so the client's credential is never presented over another scheme or
    /// to another route; one that does not is refused, and the error names no
    /// address (it may reach a log). The client's identity becomes the set of
    /// origins: [`Self::get_response_via`] addresses any of them and nothing
    /// else.
    pub fn with_alternate_bases(mut self, alternates: &[String]) -> RestClientResult<Self> {
        let shape = |url: &Url| {
            (
                url.scheme().to_string(),
                url.port_or_known_default(),
                url.path().trim_end_matches('/').to_string(),
            )
        };
        let primary = shape(&self.base_url);
        let mut parsed = Vec::with_capacity(alternates.len());
        for alternate in alternates {
            let mut url = Url::parse(alternate.trim()).map_err(|_| {
                RestClientError::UnexpectedResponse(
                    "a fallback address of the server is not a URL".to_string(),
                )
            })?;
            if url.host_str().is_none_or(str::is_empty) || shape(&url) != primary {
                return Err(RestClientError::UnexpectedResponse(
                    "a fallback address of the server does not share the scheme, port and path of its url"
                        .to_string(),
                ));
            }
            // The same path as the base URL's, trailing `/` included, so a
            // relative request path resolves to the same route at every
            // address.
            url.set_path(self.base_url.path());
            url.set_query(None);
            url.set_fragment(None);
            parsed.push(url);
        }
        self.alternate_bases = Arc::new(parsed);
        Ok(self)
    }

    /// Every address of this server, the base URL first, then the
    /// alternates in order ([`Self::with_alternate_bases`]). The strings are
    /// the ones [`Self::get_response_via`] accepts.
    pub fn addresses(&self) -> Vec<String> {
        std::iter::once(&self.base_url)
            .chain(self.alternate_bases.iter())
            .map(|url| url.as_str().to_string())
            .collect()
    }

    /// The base URL `address` names, when it is one of this client's
    /// addresses ([`Self::addresses`]); every other address is refused, so a
    /// request can go only to one of the server's validated origins.
    fn base_for(&self, address: &str) -> RestClientResult<&Url> {
        let wanted = Url::parse(address).map_err(|_| {
            RestClientError::UnexpectedResponse(
                "the address is not one of this server's".to_string(),
            )
        })?;
        std::iter::once(&self.base_url)
            .chain(self.alternate_bases.iter())
            .find(|base| base.origin() == wanted.origin() && base.path() == wanted.path())
            .ok_or_else(|| {
                RestClientError::UnexpectedResponse(
                    "the address is not one of this server's".to_string(),
                )
            })
    }

    /// Renew the credential through `renewal` when the server answers `401`,
    /// and retry that request once with the renewed credential, which every
    /// later request of this client (and its clones) then presents.
    ///
    /// Covers every request this client sends: the typed JSON calls, the raw
    /// file, blob, download, export and sharing helpers and the binary
    /// recording append (all through one send path), and the session event
    /// stream ([`Self::stream_session_events`]), whose `401` renews and
    /// reconnects. A refused renewal surfaces as
    /// [`RestClientError::Auth`] carrying the renewal's own message.
    #[must_use]
    pub fn with_credential_renewal(self, renewal: Arc<dyn CredentialRenewal>) -> Self {
        self.with_credential_renewal_due(renewal, false)
    }

    /// [`Self::with_credential_renewal`], and when `due` (the configured
    /// credential is known to be expired, e.g. a stored session past its
    /// expiry) renew before the first request rather than presenting it once
    /// to be refused ([`Self::ensure_fresh_credential`]).
    #[must_use]
    pub fn with_credential_renewal_due(
        mut self,
        renewal: Arc<dyn CredentialRenewal>,
        due: bool,
    ) -> Self {
        self.renewal = Some(RenewalHook {
            renewal,
            renewed: Arc::new(std::sync::RwLock::new(None)),
            due: Arc::new(std::sync::atomic::AtomicBool::new(due)),
        });
        self
    }

    /// Renew the credential now when it is known to be expired
    /// ([`Self::with_credential_renewal_due`]); a no-op otherwise. The shared
    /// JSON request path calls this itself; callers that build their own
    /// requests on [`Self::effective_auth`] call it first.
    pub async fn ensure_fresh_credential(&self) -> RestClientResult<()> {
        let due = self
            .renewal
            .as_ref()
            .is_some_and(|hook| hook.due.swap(false, std::sync::atomic::Ordering::SeqCst));
        // A bearer JWT says when it expires: one that has, or will within
        // [`JWT_EXPIRY_MARGIN`], is renewed before it is presented, not after
        // the server refuses it. A daemon's reply on the hub's daemon channel
        // was refused for a token that expired while the request was served
        // (high-mem, 2026-12-08), and a streamed reply cannot be sent again.
        let expiring = self.renewal.is_some()
            && bearer_jwt_expires_within(&self.effective_auth().method, JWT_EXPIRY_MARGIN);
        if due || expiring {
            self.renew_after_unauthorized().await?;
        }
        Ok(())
    }

    /// The credential requests currently present: the renewed one when a
    /// renewal has produced it, the configured one otherwise.
    pub fn effective_auth(&self) -> AuthConfig {
        let renewed = self
            .renewal
            .as_ref()
            .and_then(|hook| hook.renewed.read().ok().and_then(|guard| guard.clone()));
        match renewed {
            Some(method) => AuthConfig {
                method,
                ..self.auth.clone()
            },
            None => self.auth.clone(),
        }
    }

    /// Ask the configured [`CredentialRenewal`] for a fresh credential after
    /// the server refused the current one. Returns `Ok(false)` when this
    /// client has no renewal configured, so the caller keeps the refusal.
    ///
    /// Exposed so callers that build their own requests on this client's
    /// credential (raw JSON helpers, a WebSocket upgrade) renew through the
    /// same hook as the typed calls.
    pub async fn renew_after_unauthorized(&self) -> RestClientResult<bool> {
        self.renew_after_rejecting(&self.effective_auth().method).await
    }

    /// [`Self::renew_after_unauthorized`] for a request that presented
    /// `rejected`. Passing the credential the refused request actually carried
    /// (not the client's current one) lets a renewal shared by concurrent
    /// requests see that another request already replaced it, instead of
    /// spending the refresh token a second time.
    pub async fn renew_after_rejecting(&self, rejected: &AuthMethod) -> RestClientResult<bool> {
        let Some(hook) = self.renewal.as_ref() else {
            return Ok(false);
        };
        let renewed = hook.renewal.renew(rejected).await.map_err(RestClientError::Auth)?;
        if let Ok(mut guard) = hook.renewed.write() {
            *guard = Some(renewed);
        }
        Ok(true)
    }

    /// Send `request` with this client's credential, renewing it through the
    /// configured [`CredentialRenewal`] (Self-Hosted-Fleet.md §3.5).
    ///
    /// The one request path every authenticated call takes: the typed JSON
    /// calls, the binary recording append, and the raw file, blob, download,
    /// export and sharing helpers. (The session event stream connects through
    /// eventsource and renews the same way in [`SessionEventStream`].)
    ///
    /// `request` carries everything but the credential. A credential known to
    /// be expired is renewed before it is presented; a `401` renews once,
    /// naming the credential this request actually presented, and the request
    /// is sent again with the renewed one. A second `401` is the server's
    /// answer and is returned as such, as is a `401` when no renewal is
    /// configured. A request whose body cannot be replayed (a stream) is sent
    /// once; every caller in this crate sends a buffered body.
    async fn send_authenticated(&self, request: RequestBuilder) -> RestClientResult<Response> {
        self.ensure_fresh_credential().await?;
        // Taken before the first attempt consumes the builder. `None` also
        // when building the request already failed; the first attempt then
        // reports that error.
        let retry = request.try_clone();
        let (response, presented) = self.send_with_current_credential(request).await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let Some(retry) = retry else {
            return Ok(response);
        };
        if !self.renew_after_rejecting(&presented).await? {
            return Ok(response);
        }
        Ok(self.send_with_current_credential(retry).await?.0)
    }

    /// Send `request` once with [`Self::effective_auth`], returning the
    /// response and the credential it presented. The credential is read once,
    /// so the one reported is exactly the one sent even when a concurrent
    /// request renews it meanwhile.
    async fn send_with_current_credential(
        &self,
        request: RequestBuilder,
    ) -> RestClientResult<(Response, AuthMethod)> {
        let auth = self.effective_auth();
        let headers = auth.headers().map_err(|e| RestClientError::Auth(e.to_string()))?;
        let (http_client, request) = request.headers(headers).build_split();
        let request = request?;
        // Every request this client sends passes here, so a test run cannot
        // reach (or present a credential to) a server off this host, whatever
        // its configuration resolved (Self-Hosted-Fleet.md §"Under a test run").
        if let Some(refusal) = crate::test_isolation::off_host_refusal(request.url().as_str()) {
            return Err(RestClientError::RefusedUnderTest(refusal));
        }
        let response = http_client.execute(request).await?;
        Ok((response, auth.method))
    }

    /// The HTTP client settings every [`RestClient`] shares.
    fn http_client_builder(anchors: &[reqwest::Certificate]) -> reqwest::ClientBuilder {
        crate::trust::with_anchors(
            HttpClient::builder().user_agent("ah-tui/1.0"),
            anchors.iter().cloned(),
        )
    }

    /// Bound how long establishing a connection to the server may take
    /// ([`reqwest::ClientBuilder::connect_timeout`]). Without it, connecting to
    /// an address that silently drops packets waits for the operating system's
    /// TCP connect timeout, which is minutes. A caller on a latency-sensitive
    /// path sets it. The bound covers connecting only: a server that accepted
    /// the connection but never answers is bounded by the caller's own request
    /// timeout.
    pub fn with_connect_timeout(mut self, timeout: std::time::Duration) -> RestClientResult<Self> {
        self.http_client = Self::http_client_builder(&self.server_anchors)
            .connect_timeout(timeout)
            .build()?;
        Ok(self)
    }

    /// Rebuild this client's HTTP transport for one long-lived, multiplexed
    /// connection to its server ([`PersistentTransport`],
    /// Federated-Remote-Daemon M1). Every clone made *afterwards* shares that
    /// transport's connection pool; clones made before keep the old one.
    pub fn with_persistent_transport(
        mut self,
        transport: &PersistentTransport,
    ) -> RestClientResult<Self> {
        self.http_client =
            transport.apply(Self::http_client_builder(&self.server_anchors)).build()?;
        Ok(self)
    }

    /// GET `path` with this client's credential and deserialize the JSON
    /// answer. The generic counterpart of [`Self::post_json`], for callers that
    /// carry their own contract types (a health probe, a federated query).
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> RestClientResult<T> {
        self.get(path).await
    }

    /// Open a Server-Sent Events stream at `path` on this client's own
    /// connection pool, authenticated (and renewed after a `401`) like every
    /// other request ([`crate::event_stream`]).
    ///
    /// Fails with the server's error when it does not answer `2xx`. The
    /// request carries no timeout of its own: the stream lives until the
    /// server ends it, the transport fails, or the caller drops it, so a
    /// caller that needs liveness bounds the time between items itself.
    ///
    /// `path` (an absolute `/api/v1/...` path, with a query such as
    /// `?after=` when resuming) is confined to the base URL exactly as
    /// [`Self::get_response`] confines its path: a path naming another
    /// server, holding a dot segment or leaving the base path is refused
    /// before anything is sent, so a path spliced from a caller's session id
    /// cannot move this client's credential onto another route (issue
    /// 2026-11-01, a routed session read amplifies into credentialed upstream
    /// requests, § 3).
    pub async fn open_event_stream(&self, path: &str) -> RestClientResult<EventStream> {
        let url = confined_url_on(&self.base_url, path)?;
        let request =
            self.http_client.get(url).header(reqwest::header::ACCEPT, "text/event-stream");
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(EventStream::from_response(response))
    }

    /// GET `path` with this client's credential (renewed after a `401`, like
    /// every other request) and return the response **whatever its status**,
    /// with its body unread, for a caller that maps the status itself and
    /// bounds or streams the body (the account limits hub-view reader,
    /// milestone AL40). `accept` is the `Accept` header.
    ///
    /// `path` is resolved against the base URL and must stay on its origin
    /// and under its path: an absolute or scheme-relative URL naming another
    /// server, and a path that holds a dot segment or leaves the base path,
    /// are refused before anything is sent, so a path built from request
    /// input can never send this client's credential elsewhere, nor to
    /// another route of the same server.
    pub async fn get_response(&self, path: &str, accept: &str) -> RestClientResult<Response> {
        let url = confined_url_on(&self.base_url, path)?;
        let request = self.http_client.get(url).header(reqwest::header::ACCEPT, accept);
        self.send_authenticated(request).await
    }

    /// [`Self::get_response`] at `address`, one of this client's addresses
    /// ([`Self::addresses`], Self-Hosted-Fleet.md §3.10), with the same
    /// credential (and the same renewal). An address outside the set is
    /// refused, and `path` is confined to `address`'s origin and path exactly
    /// as [`Self::get_response`] confines it to the base URL's, before
    /// anything is sent.
    pub async fn get_response_via(
        &self,
        address: &str,
        path: &str,
        accept: &str,
    ) -> RestClientResult<Response> {
        let url = confined_url_on(self.base_for(address)?, path)?;
        let request = self.http_client.get(url).header(reqwest::header::ACCEPT, accept);
        self.send_authenticated(request).await
    }

    /// Send an authenticated request (a JSON `body` for `POST`/`PUT`, `None`
    /// for `GET`) carrying `headers` besides the credential to `address`, one
    /// of this client's addresses (Self-Hosted-Fleet.md §3.10), and return
    /// the response **whatever its status**, its body unread, once its
    /// headers arrived: a caller that walks the addresses classifies the
    /// status itself (a `421` moves on) and decodes the answer with
    /// [`Self::json_from_response`]. An address outside the set is refused,
    /// and `path` (absolute, `/api/v1/...`, or relative) must stay on
    /// `address`'s origin: an absolute URL naming another server is refused
    /// before anything is sent. The credential is renewed as for every other
    /// call.
    pub async fn send_with_headers_via<B>(
        &self,
        address: &str,
        method: Method,
        path: &str,
        headers: reqwest::header::HeaderMap,
        body: Option<&B>,
    ) -> RestClientResult<Response>
    where
        B: serde::Serialize,
    {
        let base = self.base_for(address)?;
        let url = base.join(path)?;
        if url.origin() != base.origin() {
            return Err(RestClientError::UnexpectedResponse(
                "the request path names another server".to_string(),
            ));
        }
        let mut request = self.http_client.request(method, url).headers(headers);
        if let Some(body) = body {
            request = request.json(body);
        }
        self.send_authenticated(request).await
    }

    /// The JSON answer of `response`, or the server's error for a status
    /// other than `2xx`, as every typed call of this client reads it.
    pub async fn json_from_response<T: DeserializeOwned>(
        &self,
        response: Response,
    ) -> RestClientResult<T> {
        self.handle_response(response).await
    }

    #[cfg(test)]
    fn confined_url(&self, path: &str) -> RestClientResult<Url> {
        confined_url_on(&self.base_url, path)
    }

    /// Create a client from a base URL string
    pub fn from_url(base_url: &str, auth: AuthConfig) -> RestClientResult<Self> {
        let base_url = Url::parse(base_url)?;
        Ok(Self::new(base_url, auth))
    }

    /// This client aimed at `base_url`, another address of the same server
    /// (Self-Hosted-Fleet.md §3.10). The credential, its renewal hook and the
    /// HTTP settings carry over, so one renewal serves every address. The
    /// caller is responsible for `base_url` naming the same server.
    pub fn with_base_url(&self, base_url: &str) -> RestClientResult<Self> {
        Ok(Self {
            base_url: Url::parse(base_url)?,
            ..self.clone()
        })
    }

    /// Get the base URL
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Get the authentication config
    pub fn auth(&self) -> &AuthConfig {
        &self.auth
    }

    /// Select the active team this client scopes subsequent requests to
    /// (Org-Team OT4). This updates the `X-AH-Team` header emitted on every
    /// request (`AuthConfig::team_id`); `None` returns to the org-level view.
    /// The server re-verifies the selected team against live membership, so an
    /// invalid/stale value is fail-closed to org-level, never trusted raw.
    pub fn set_active_team(&mut self, team: Option<String>) {
        self.auth.team_id = team;
    }

    /// Configure the cooperative OSS user-attribution id (Remote-Mode M2). This
    /// updates the `X-User-Id` header emitted on every outbound request
    /// (`AuthConfig::user_id`); `None` clears it. On an OSS single-user server
    /// this attributes created tasks and feedback responses to the named user;
    /// other deployment modes ignore it (it is a cooperative hint, not a
    /// credential). See `specs/Remote-Mode.md` §3.1.
    pub fn set_user_id(&mut self, user_id: Option<String>) {
        self.auth.user_id = user_id;
    }

    /// POST an authenticated JSON body to a REST endpoint and deserialize
    /// the JSON response.
    ///
    /// This intentionally stays generic so higher-level crates can use their
    /// own contract types without adding those dependencies to `ah-rest-client`.
    pub async fn post_json<T, B>(&self, path: &str, body: &B) -> RestClientResult<T>
    where
        T: DeserializeOwned,
        B: serde::Serialize,
    {
        self.post(path, body).await
    }

    /// Send an authenticated JSON request (`body` for `POST`/`PUT`, `None`
    /// for `GET`) carrying `headers` besides the credential, and deserialize
    /// the JSON response. For a caller whose route needs a non-credential
    /// header of its own, such as a device's `X-AH-Device-Id` with its
    /// account limits batch (milestone AL16). The credential is renewed as
    /// for every other call.
    pub async fn request_json_with_headers<T, B>(
        &self,
        method: Method,
        path: &str,
        headers: reqwest::header::HeaderMap,
        body: Option<&B>,
    ) -> RestClientResult<T>
    where
        T: DeserializeOwned,
        B: serde::Serialize,
    {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            self.base_url.join(path)?.to_string()
        };
        let mut request = self.http_client.request(method, &url).headers(headers);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = self.send_authenticated(request).await?;
        self.handle_response(response).await
    }

    /// Create a task/session
    pub async fn create_task(
        &self,
        request: &CreateTaskRequest,
    ) -> RestClientResult<CreateTaskResponse> {
        self.post("/api/v1/tasks", request).await
    }

    /// Get a specific task by ID
    pub async fn get_task(&self, task_id: &str) -> RestClientResult<LongHorizonTaskResponse> {
        let url = format!("/api/v1/tasks/{}", task_id);
        self.get(&url).await
    }

    /// Read a scope's enabled Extra defaults (EX17): the enabled set AT the scope
    /// (each entry carrying its `extensions.<name>.options.<key>` overrides + the
    /// EX16 disabled state) plus the computed effective UNION across scopes.
    /// Backs `GET /api/v1/extensions/defaults`.
    pub async fn get_extra_defaults(
        &self,
        scope: ExtensionOptionsScope,
        workspace_id: Option<&str>,
        repo_id: Option<i64>,
    ) -> RestClientResult<ExtensionDefaultsResponse> {
        let mut url = self.base_url.join("/api/v1/extensions/defaults")?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("scope", scope.as_str());
            if let Some(id) = workspace_id {
                qp.append_pair("workspaceId", id);
            }
            if let Some(id) = repo_id {
                qp.append_pair("repoId", &id.to_string());
            }
        }
        self.get(url.as_ref()).await
    }

    /// Edit a scope's enabled Extra defaults (EX17): add/remove Extras (removals
    /// win) with optional per-scope option overrides, writing the `extras` config
    /// fragment and returning the updated view. Backs `PUT /api/v1/extensions/defaults`.
    pub async fn set_extra_defaults(
        &self,
        request: &SetExtensionDefaultsRequest,
    ) -> RestClientResult<ExtensionDefaultsResponse> {
        self.put("/api/v1/extensions/defaults", request).await
    }

    /// Get the deprecated task-level workspace diff.
    pub async fn get_task_diff(&self, task_id: &str) -> RestClientResult<TaskDiffResponse> {
        let url = format!("/api/v1/tasks/{}/diff", task_id);
        self.get(&url).await
    }

    /// List sessions belonging to a task.
    pub async fn get_task_sessions(&self, task_id: &str) -> RestClientResult<TaskSessionsResponse> {
        let url = format!("/api/v1/tasks/{}/sessions", task_id);
        self.get(&url).await
    }

    /// Get parsed milestone progress for a task.
    pub async fn get_task_milestones(
        &self,
        task_id: &str,
    ) -> RestClientResult<MilestoneProgressResponse> {
        let url = format!("/api/v1/tasks/{}/milestones", task_id);
        self.get(&url).await
    }

    /// Pause all actionable sessions belonging to a task.
    pub async fn pause_task(
        &self,
        task_id: &str,
        request: &PauseTaskRequest,
    ) -> RestClientResult<TaskControlResponse> {
        let url = format!("/api/v1/tasks/{}/pause", task_id);
        self.post(&url, request).await
    }

    /// Resume all actionable sessions belonging to a task.
    pub async fn resume_task(
        &self,
        task_id: &str,
        request: &ResumeTaskRequest,
    ) -> RestClientResult<TaskControlResponse> {
        let url = format!("/api/v1/tasks/{}/resume", task_id);
        self.post(&url, request).await
    }

    /// Gracefully stop all actionable sessions belonging to a task.
    pub async fn stop_task(&self, task_id: &str) -> RestClientResult<TaskControlResponse> {
        let url = format!("/api/v1/tasks/{}/stop", task_id);
        self.post(&url, &()).await
    }

    /// Force-cancel all actionable sessions belonging to a task.
    pub async fn cancel_task(&self, task_id: &str) -> RestClientResult<TaskControlResponse> {
        let url = format!("/api/v1/tasks/{}", task_id);
        self.delete(&url).await
    }

    /// List task-management AgentHarborFS snapshots.
    pub async fn list_snapshots(
        &self,
        query: Option<&ListSnapshotsQuery>,
    ) -> RestClientResult<ListSnapshotsResponse> {
        let mut url = self.base_url.join("/api/v1/snapshots")?;

        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }

        self.get(url.as_ref()).await
    }

    /// Create a task-management AgentHarborFS snapshot.
    pub async fn create_snapshot(
        &self,
        request: &CreateSnapshotRequest,
    ) -> RestClientResult<SnapshotMetadata> {
        self.post("/api/v1/snapshots", request).await
    }

    /// Fetch task-management AgentHarborFS snapshot metadata by local or content ID.
    pub async fn get_snapshot(&self, id: &str) -> RestClientResult<SnapshotMetadata> {
        let url = format!("/api/v1/snapshots/{}", id);
        self.get(&url).await
    }

    /// Delete a task-management AgentHarborFS snapshot by local or content ID.
    pub async fn delete_snapshot(&self, id: &str) -> RestClientResult<DeleteSnapshotResponse> {
        let url = format!("/api/v1/snapshots/{}", id);
        self.delete(&url).await
    }

    /// Diff a snapshot against another snapshot. The `against` snapshot is the `from` side.
    pub async fn diff_snapshots(
        &self,
        id: &str,
        against: &str,
    ) -> RestClientResult<SnapshotDiffResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/snapshots/{}/diff", id))?;
        url.query_pairs_mut().append_pair("against", against);
        self.get(url.as_ref()).await
    }

    /// List task-management AgentHarborFS branches.
    pub async fn list_agentharborfs_branches(
        &self,
        query: Option<&ListAgentHarborFsBranchesQuery>,
    ) -> RestClientResult<ListAgentHarborFsBranchesResponse> {
        let mut url = self.base_url.join("/api/v1/branches")?;

        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }

        self.get(url.as_ref()).await
    }

    /// Create a task-management AgentHarborFS branch from a snapshot.
    pub async fn create_agentharborfs_branch(
        &self,
        request: &CreateAgentHarborFsBranchRequest,
    ) -> RestClientResult<AgentHarborFsBranchInfo> {
        self.create_agentharborfs_branch_on(request, None).await
    }

    /// Create a task-management AgentHarborFS branch, optionally naming the
    /// executor it is for (agentic-UX M9's `ah branch create --executor`).
    ///
    /// The target rides the query string rather than the body; see
    /// [`ah_rest_api_contract::CreateAgentHarborFsBranchTarget`] for why.
    pub async fn create_agentharborfs_branch_on(
        &self,
        request: &CreateAgentHarborFsBranchRequest,
        executor_id: Option<&str>,
    ) -> RestClientResult<AgentHarborFsBranchInfo> {
        match executor_id {
            Some(executor_id) => {
                let mut path = url::Url::parse("http://localhost/api/v1/branches")
                    .expect("static path parses");
                path.query_pairs_mut().append_pair("executorId", executor_id);
                let path = format!("{}?{}", path.path(), path.query().unwrap_or_default());
                self.post(&path, request).await
            }
            None => self.post("/api/v1/branches", request).await,
        }
    }

    /// Fetch task-management AgentHarborFS branch metadata.
    pub async fn get_agentharborfs_branch(
        &self,
        id: &str,
    ) -> RestClientResult<AgentHarborFsBranchInfo> {
        let url = format!("/api/v1/branches/{}", id);
        self.get(&url).await
    }

    /// Delete task-management AgentHarborFS branch metadata.
    pub async fn delete_agentharborfs_branch(
        &self,
        id: &str,
    ) -> RestClientResult<DeleteAgentHarborFsBranchResponse> {
        let url = format!("/api/v1/branches/{}", id);
        self.delete(&url).await
    }

    /// Diff a task-management AgentHarborFS branch from its base snapshot to its head snapshot.
    pub async fn diff_agentharborfs_branch(
        &self,
        id: &str,
    ) -> RestClientResult<AgentHarborFsBranchDiffResponse> {
        let url = format!("/api/v1/branches/{}/diff", id);
        self.get(&url).await
    }

    /// Read a CAS blob by BLAKE3 hash.
    pub async fn read_agentharborfs_blob(
        &self,
        algorithm: &str,
        hash: &str,
    ) -> RestClientResult<AgentHarborFsBlobDocument> {
        let url = self
            .base_url
            .join(&format!(
                "/api/v1/agentharborfs/blobs/{}/{}",
                algorithm, hash
            ))?
            .to_string();
        let request = self.http_client.get(&url);

        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(response_to_client_error(response).await);
        }

        let headers = response.headers().clone();
        let bytes = response.bytes().await?.to_vec();
        Ok(AgentHarborFsBlobDocument {
            bytes,
            status,
            content_type: header_to_string(&headers, CONTENT_TYPE.as_str()),
            content_length: header_to_string(&headers, CONTENT_LENGTH.as_str())
                .and_then(|value| value.parse().ok()),
            algorithm: header_to_string(&headers, "X-AH-AgentHarborFS-Algorithm"),
            hash: header_to_string(&headers, "X-AH-AgentHarborFS-Hash"),
        })
    }

    /// Fetch a branch-head AgentHarborFS manifest.
    pub async fn get_agentharborfs_branch_manifest(
        &self,
        id: &str,
        query: Option<&AgentHarborFsManifestQuery>,
    ) -> RestClientResult<AgentHarborFsManifestDocument> {
        let url = self.agentharborfs_manifest_url(
            &format!("/api/v1/agentharborfs/branches/{id}/manifest"),
            query,
        )?;
        self.get_agentharborfs_manifest(url.as_ref()).await
    }

    /// Fetch a snapshot AgentHarborFS manifest.
    pub async fn get_agentharborfs_snapshot_manifest(
        &self,
        id: &str,
        query: Option<&AgentHarborFsManifestQuery>,
    ) -> RestClientResult<AgentHarborFsManifestDocument> {
        let url = self.agentharborfs_manifest_url(
            &format!("/api/v1/agentharborfs/snapshots/{id}/manifest"),
            query,
        )?;
        self.get_agentharborfs_manifest(url.as_ref()).await
    }

    /// Download a branch-head snapshot-carrying AHR from the daemon.
    pub async fn download_agentharborfs_branch_ahr(
        &self,
        id: &str,
        query: Option<&AgentHarborFsAhrExportQuery>,
    ) -> RestClientResult<AgentHarborFsAhrDocument> {
        let url =
            self.agentharborfs_ahr_url(&format!("/api/v1/agentharborfs/branches/{id}/ahr"), query)?;
        self.get_agentharborfs_ahr(url.as_ref()).await
    }

    /// Download a snapshot-carrying AHR from the daemon.
    pub async fn download_agentharborfs_snapshot_ahr(
        &self,
        id: &str,
        query: Option<&AgentHarborFsAhrExportQuery>,
    ) -> RestClientResult<AgentHarborFsAhrDocument> {
        let url = self
            .agentharborfs_ahr_url(&format!("/api/v1/agentharborfs/snapshots/{id}/ahr"), query)?;
        self.get_agentharborfs_ahr(url.as_ref()).await
    }

    /// Fetch local materialization/fetch status for a branch.
    pub async fn get_agentharborfs_branch_status(
        &self,
        id: &str,
    ) -> RestClientResult<AgentHarborFsBranchStatusResponse> {
        let url = format!("/api/v1/agentharborfs/branches/{}/status", id);
        self.get(&url).await
    }

    /// Import a remote AgentHarborFS branch URL into a local filesystem mount.
    pub async fn create_agentharborfs_import(
        &self,
        request: &CreateAgentHarborFsImportRequest,
    ) -> RestClientResult<CreateAgentHarborFsImportResponse> {
        self.post("/api/v1/agentharborfs/imports", request).await
    }

    /// Import an AHR file carrying an AgentHarborFS snapshot payload.
    pub async fn create_agentharborfs_ahr_import(
        &self,
        bytes: Vec<u8>,
    ) -> RestClientResult<CreateAgentHarborFsImportResponse> {
        let url = self.base_url.join("/api/v1/agentharborfs/imports/ahr")?;
        let request = self
            .http_client
            .post(url)
            .header(CONTENT_TYPE, "application/vnd.ah.ahr")
            .body(bytes);
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(response.json::<CreateAgentHarborFsImportResponse>().await?)
    }

    /// Delete a local AgentHarborFS import.
    pub async fn delete_agentharborfs_import(
        &self,
        import_id: &str,
    ) -> RestClientResult<DeleteAgentHarborFsImportResponse> {
        let url = format!("/api/v1/agentharborfs/imports/{}", import_id);
        self.delete(&url).await
    }

    /// Prefetch imported branch blobs.
    pub async fn prefetch_agentharborfs_branch(
        &self,
        branch_id: &str,
        request: &AgentHarborFsPrefetchRequest,
    ) -> RestClientResult<AgentHarborFsPrefetchResponse> {
        let url = format!("/api/v1/agentharborfs/branches/{}/prefetch", branch_id);
        self.post(&url, request).await
    }

    /// Issue a short-lived AgentHarborFS share capability token.
    pub async fn create_agentharborfs_share(
        &self,
        request: &CreateAgentHarborFsShareRequest,
    ) -> RestClientResult<CreateAgentHarborFsShareResponse> {
        self.post("/api/v1/agentharborfs/share", request).await
    }

    /// Revoke an AgentHarborFS share capability token by revocation ID.
    pub async fn delete_agentharborfs_share(
        &self,
        token_id: &str,
    ) -> RestClientResult<DeleteAgentHarborFsShareResponse> {
        let url = format!("/api/v1/agentharborfs/share/{}", token_id);
        self.delete(&url).await
    }

    /// Mint (or reuse) a session-scoped capability grant behind a stable
    /// permalink (`POST /api/v1/sessions/{id}/shares`, Session-Sharing **M6**).
    /// The response carries the resolved permalink minted against the server's
    /// configured `service-base-url` / `sharing.share-base-url` origin (M5).
    pub async fn create_session_share(
        &self,
        session_id: &str,
        request: &ah_rest_api_contract::sharing::MintShareRequest,
    ) -> RestClientResult<ah_rest_api_contract::sharing::MintShareResponse> {
        let url = format!("/api/v1/sessions/{}/shares", session_id);
        self.post(&url, request).await
    }

    /// List the active share grants for a session
    /// (`GET /api/v1/sessions/{id}/shares`, Session-Sharing **M6**).
    pub async fn list_session_shares(
        &self,
        session_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::sharing::ShareListResponse> {
        let url = format!("/api/v1/sessions/{}/shares", session_id);
        self.get(&url).await
    }

    /// Revoke a session share grant by id
    /// (`DELETE /api/v1/sessions/{id}/shares/{grant_id}`, Session-Sharing **M6**).
    /// Revoking sets `revoked_at`, invalidating the grant's token without
    /// touching the session or any other grant.
    pub async fn revoke_session_share(
        &self,
        session_id: &str,
        grant_id: &str,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/sessions/{}/shares/{}", session_id, grant_id);
        self.delete(&url).await
    }

    // ── `ah session join` — shared-session joiner (Session-Sharing M6/M8/M9) ──
    //
    // Identity policy: `resolve_shared` / `stream_shared_events` are the **view**
    // path — the `st` capability token is the sole authorization. `join_shared` /
    // `drive_shared` / `submit_suggestion` attach the caller's bearer plus an
    // `x-ah-user-id` **attribution** header (see [`GranteeIdentity`]); they carry
    // NO authority header. Authority is the server's to decide from the
    // authenticated principal + org context — and, for the single-user OSS
    // default, the solo default authorizes drive out of the box.

    /// Resolve a shared permalink into its scoped [`SharedViewDescriptor`]
    /// (`GET /api/v1/shared/{id}?st={token}[&mode=...]`). The `st` token is the
    /// authorization; no identity headers are sent. A non-2xx response (revoked /
    /// expired / session-mismatch / insufficient-mode token) surfaces as
    /// [`RestClientError::ServerError`] carrying the server's rejection reason.
    pub async fn resolve_shared(
        &self,
        session_id: &str,
        token: &str,
        requested_mode: Option<ah_rest_api_contract::sharing::ShareMode>,
    ) -> RestClientResult<ah_rest_api_contract::sharing::SharedViewDescriptor> {
        self.resolve_shared_as(session_id, token, requested_mode, None).await
    }

    /// Resolve a shared permalink into its scoped [`SharedViewDescriptor`],
    /// sending the caller's bearer + the `x-ah-user-id` attribution header. The
    /// resolved `descriptor.mode` reflects the server-derived effective capability
    /// (from the authenticated principal + org context; locally, the solo default
    /// authorizes drive/suggest). No authority header is sent — the identity is
    /// attribution only. `identity: None` is the plain view resolve (the `st`
    /// token is the sole authorization — see [`Self::resolve_shared`]).
    pub async fn resolve_shared_as(
        &self,
        session_id: &str,
        token: &str,
        requested_mode: Option<ah_rest_api_contract::sharing::ShareMode>,
        identity: Option<&ah_rest_api_contract::sharing::GranteeIdentity>,
    ) -> RestClientResult<ah_rest_api_contract::sharing::SharedViewDescriptor> {
        let mut url = self.base_url.join(&format!("/api/v1/shared/{}", session_id))?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("st", token);
            if let Some(mode) = requested_mode {
                qp.append_pair("mode", mode.as_str());
            }
        }
        let mut request = self.http_client.get(url);
        if let Some(identity) = identity {
            request = Self::attributed(request, identity)?;
        }
        let response = self.send_authenticated(request).await?;
        self.handle_response(response).await
    }

    /// Stream a shared session's events over the stable permalink SSE route
    /// (`GET /s/{id}?st={token}[&after=N]`). The `st` token is the authorization;
    /// no identity headers are sent. Replays history from `after` then tails.
    pub async fn stream_shared_events(
        &self,
        session_id: &str,
        token: &str,
        after: Option<usize>,
    ) -> RestClientResult<SessionEventStream> {
        SessionEventStream::connect_permalink(&self.base_url, session_id, token, after).await
    }

    /// Join a **drive** share as an attributed co-driver
    /// (`POST /api/v1/shared/{id}/join?st={token}`). Sends the grantee identity
    /// headers; adds the grantee to the roster and returns the join outcome.
    pub async fn join_shared(
        &self,
        session_id: &str,
        token: &str,
        identity: &ah_rest_api_contract::sharing::GranteeIdentity,
    ) -> RestClientResult<ah_rest_api_contract::sharing::DriveJoinResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/shared/{}/join", session_id))?;
        url.query_pairs_mut().append_pair("st", token);
        let response = self
            .send_authenticated(Self::attributed(self.http_client.post(url), identity)?)
            .await?;
        self.handle_response(response).await
    }

    /// Steer the agent as a co-driver over a **drive** share
    /// (`POST /api/v1/shared/{id}/drive?st={token}`, body `{message, displayName?}`).
    /// Sends the grantee identity headers.
    pub async fn drive_shared(
        &self,
        session_id: &str,
        token: &str,
        message: &str,
        display_name: Option<&str>,
        identity: &ah_rest_api_contract::sharing::GranteeIdentity,
    ) -> RestClientResult<ah_rest_api_contract::sharing::DriveMessageResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/shared/{}/drive", session_id))?;
        url.query_pairs_mut().append_pair("st", token);
        let mut body = serde_json::json!({ "message": message });
        if let Some(display_name) = display_name {
            body["displayName"] = serde_json::Value::String(display_name.to_string());
        }
        let response = self
            .send_authenticated(Self::attributed(self.http_client.post(url), identity)?.json(&body))
            .await?;
        self.handle_response(response).await
    }

    /// Submit a moderated-driving proposal as the tenant caller
    /// (`POST /api/v1/sessions/{id}/suggestions`). Sends the grantee identity
    /// headers so the proposal is attributed and (policy permitting) auto-approved.
    pub async fn submit_suggestion(
        &self,
        session_id: &str,
        message: &str,
        identity: &ah_rest_api_contract::sharing::GranteeIdentity,
    ) -> RestClientResult<ah_rest_api_contract::suggestions::SubmitSuggestionResponse> {
        let url = self.base_url.join(&format!("/api/v1/sessions/{}/suggestions", session_id))?;
        let body = ah_rest_api_contract::suggestions::SubmitSuggestionRequest {
            input: message.to_string(),
            display_name: None,
            category: None,
        };
        let response = self
            .send_authenticated(Self::attributed(self.http_client.post(url), identity)?.json(&body))
            .await?;
        self.handle_response(response).await
    }

    /// Submit a moderated-driving proposal as a **share-token grantee**
    /// (`POST /api/v1/sessions/{id}/suggestions?st={token}`). Unlike
    /// [`Self::submit_suggestion`] (the tenant-caller path), this carries the
    /// grantee's `st` capability token so the server resolves the suggester
    /// against the share grant — a suggest grantee, or a drive grantee capped at
    /// suggest because their org role lacks `task.steer`. The grant's approval
    /// policy plus the suggester's server-resolved org-context authority then
    /// decide whether the proposal auto-approves or is held for a human. Sends
    /// the grantee identity + display-name so the proposal is attributed.
    pub async fn submit_suggestion_via_share(
        &self,
        session_id: &str,
        token: &str,
        message: &str,
        display_name: Option<&str>,
        identity: &ah_rest_api_contract::sharing::GranteeIdentity,
    ) -> RestClientResult<ah_rest_api_contract::suggestions::SubmitSuggestionResponse> {
        let mut url =
            self.base_url.join(&format!("/api/v1/sessions/{}/suggestions", session_id))?;
        url.query_pairs_mut().append_pair("st", token);
        let body = ah_rest_api_contract::suggestions::SubmitSuggestionRequest {
            input: message.to_string(),
            display_name: display_name.map(|s| s.to_string()),
            category: None,
        };
        let response = self
            .send_authenticated(Self::attributed(self.http_client.post(url), identity)?.json(&body))
            .await?;
        self.handle_response(response).await
    }

    /// List a session's moderated-driving proposals
    /// (`GET /api/v1/sessions/{id}/suggestions[?status=...]`).
    pub async fn list_suggestions(
        &self,
        session_id: &str,
        status: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::suggestions::ListSuggestionsResponse> {
        let mut url =
            self.base_url.join(&format!("/api/v1/sessions/{}/suggestions", session_id))?;
        if let Some(status) = status {
            url.query_pairs_mut().append_pair("status", status);
        }
        self.get(url.as_ref()).await
    }

    /// Approve (or **edit-and-approve**) a held moderated-driving proposal
    /// (`POST /api/v1/sessions/{id}/suggestions/{sid}/approve`, Session-Sharing
    /// **M9**). The approver's authority + attribution name are derived
    /// server-side from the caller's authenticated principal (the client's own
    /// bearer); passing `edited_body` turns the approve into edit-and-approve and
    /// delivers the edited text instead of the original proposal. On success the
    /// proposal is delivered to the agent with the nested attribution
    /// `[from: X (suggested), approved by Y]`.
    pub async fn approve_suggestion(
        &self,
        session_id: &str,
        suggestion_id: &str,
        edited_body: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::suggestions::ResolveSuggestionResponse> {
        let url = format!(
            "/api/v1/sessions/{}/suggestions/{}/approve",
            session_id, suggestion_id
        );
        let body = ah_rest_api_contract::suggestions::ApproveSuggestionRequest {
            edited_body: edited_body.map(|s| s.to_string()),
        };
        self.post(&url, &body).await
    }

    /// Dismiss a held moderated-driving proposal without delivering it
    /// (`POST /api/v1/sessions/{id}/suggestions/{sid}/dismiss`, Session-Sharing
    /// **M9**). A dismissed proposal never enters the agent's context; the
    /// optional `reason` is returned to the suggester.
    pub async fn dismiss_suggestion(
        &self,
        session_id: &str,
        suggestion_id: &str,
        reason: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::suggestions::ResolveSuggestionResponse> {
        let url = format!(
            "/api/v1/sessions/{}/suggestions/{}/dismiss",
            session_id, suggestion_id
        );
        let body = ah_rest_api_contract::suggestions::DismissSuggestionRequest {
            reason: reason.map(|s| s.to_string()),
        };
        self.post(&url, &body).await
    }

    /// Add the `x-ah-user-id` **attribution** header of a grantee action to
    /// `request`; [`Self::send_authenticated`] adds the client's own credential
    /// (the real bearer — the sole authority credential a hosted grantee
    /// presents). No authority
    /// headers are sent: the server derives the grantee's capability from the
    /// authenticated principal + org context (locally, the solo default), never
    /// from a client-supplied header.
    fn attributed(
        request: RequestBuilder,
        identity: &ah_rest_api_contract::sharing::GranteeIdentity,
    ) -> RestClientResult<RequestBuilder> {
        let user_id = HeaderValue::from_str(&identity.user_id)
            .map_err(|e| RestClientError::Auth(e.to_string()))?;
        Ok(request.header(HeaderName::from_static("x-ah-user-id"), user_id))
    }

    /// Diff a session through its AgentHarborFS snapshot anchors.
    pub async fn diff_session(&self, session_id: &str) -> RestClientResult<SessionDiffResponse> {
        let url = format!("/api/v1/sessions/{}/diff", session_id);
        self.get(&url).await
    }

    /// Compute a branch change manifest for editor refresh without retargeting.
    pub async fn sandbox_diff(
        &self,
        id: &str,
        from: &str,
        to: &str,
    ) -> RestClientResult<SandboxRetargetResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/sessions/{}/sandbox-diff", id))?;
        url.query_pairs_mut().append_pair("from", from).append_pair("to", to);
        self.post(url.as_ref(), &()).await
    }

    /// Call the retired OS-level editor retarget endpoint.
    ///
    /// Current servers return `410 Gone`. Editor integrations should use
    /// `sandbox_diff` plus BranchFS provider operations.
    pub async fn sandbox_retarget(
        &self,
        id: &str,
        request: &SandboxRetargetRequest,
    ) -> RestClientResult<SandboxRetargetResponse> {
        let url = format!("/api/v1/sessions/{}/sandbox-retarget", id);
        self.post(&url, request).await
    }

    /// Store raw dirty-buffer bytes in the editor stash for one OS editor PID.
    pub async fn stash_session_buffer(
        &self,
        id: &str,
        editor_pid: u32,
        path: &str,
        bytes: Vec<u8>,
    ) -> RestClientResult<EditorStashResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/sessions/{}/stash", id))?;
        url.query_pairs_mut()
            .append_pair("editor_pid", &editor_pid.to_string())
            .append_pair("path", path);
        let request = self
            .http_client
            .post(url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(bytes);

        let response = self.send_authenticated(request).await?;
        self.handle_response(response).await
    }

    /// Read raw dirty-buffer bytes from the editor stash for one OS editor PID.
    pub async fn read_stashed_session_buffer(
        &self,
        id: &str,
        editor_pid: u32,
        path: &str,
    ) -> RestClientResult<EditorStashDocument> {
        self.read_stashed_session_buffer_with_range(id, editor_pid, path, None).await
    }

    /// Read raw editor-stash bytes with an optional Range header.
    pub async fn read_stashed_session_buffer_with_range(
        &self,
        id: &str,
        editor_pid: u32,
        path: &str,
        range: Option<&str>,
    ) -> RestClientResult<EditorStashDocument> {
        let mut url = self.base_url.join(&format!("/api/v1/sessions/{}/stash", id))?;
        url.query_pairs_mut()
            .append_pair("editor_pid", &editor_pid.to_string())
            .append_pair("path", path);
        let mut request = self.http_client.get(url);
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }

        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if !(status.is_success() || status == StatusCode::RANGE_NOT_SATISFIABLE) {
            let text = response.text().await?;
            return Err(error_for_status(status, text));
        }

        let headers = response.headers().clone();
        let bytes = response.bytes().await?.to_vec();
        Ok(EditorStashDocument {
            bytes,
            status,
            content_type: header_to_string(&headers, CONTENT_TYPE.as_str()),
            content_length: header_to_string(&headers, CONTENT_LENGTH.as_str())
                .and_then(|value| value.parse().ok()),
            content_range: header_to_string(&headers, CONTENT_RANGE.as_str()),
            accept_ranges: header_to_string(&headers, ACCEPT_RANGES.as_str()),
            task_id: header_to_string(&headers, "X-AH-Task-Id"),
            editor_pid: header_to_string(&headers, "X-AH-Editor-Pid"),
            basename: header_to_string(&headers, "X-AH-Stash-Basename"),
        })
    }

    /// List files modified between a session's base and selected/head snapshot.
    pub async fn list_session_files(
        &self,
        session_id: &str,
        query: Option<&ListSessionFilesQuery>,
    ) -> RestClientResult<ListSessionFilesResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/sessions/{}/files", session_id))?;

        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }

        self.get(url.as_ref()).await
    }

    /// Fetch metadata for one file modified in a session diff.
    pub async fn get_session_file_metadata(
        &self,
        session_id: &str,
        path: &str,
        query: Option<&SessionFileQuery>,
    ) -> RestClientResult<SessionFileMetadata> {
        let encoded_path = encode_file_path(path)?;
        let mut url = self.base_url.join(&format!(
            "/api/v1/sessions/{}/files/{}",
            session_id, encoded_path
        ))?;
        append_session_file_query(&mut url, query);
        self.get(url.as_ref()).await
    }

    /// Diff one file through a session's AgentHarborFS snapshot anchors.
    pub async fn diff_session_file(
        &self,
        session_id: &str,
        path: &str,
        query: Option<&SessionFileDiffQuery>,
    ) -> RestClientResult<SessionFileDiffResponse> {
        let encoded_path = encode_file_path(path)?;
        let mut url = self.base_url.join(&format!(
            "/api/v1/sessions/{}/diff/{}",
            session_id, encoded_path
        ))?;
        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }
        self.get(url.as_ref()).await
    }

    /// Branch a session from a persisted AgentHarborFS snapshot or minimal moment ID.
    pub async fn branch_session(
        &self,
        session_id: &str,
        request: &SessionBranchRequest,
    ) -> RestClientResult<SessionBranchResponse> {
        let url = format!("/api/v1/sessions/{}/branch", session_id);
        self.post(&url, request).await
    }

    /// Return the durable session timeline for time-travel UI surfaces.
    pub async fn get_session_timeline(
        &self,
        session_id: &str,
    ) -> RestClientResult<SessionTimelineResponse> {
        let url = format!("/api/v1/sessions/{}/timeline", session_id);
        self.get(&url).await
    }

    /// List branchable filesystem snapshots associated with a session timeline.
    pub async fn list_session_fs_snapshots(
        &self,
        session_id: &str,
        query: Option<&ListSessionFsSnapshotsQuery>,
    ) -> RestClientResult<ListSessionFsSnapshotsResponse> {
        let mut url =
            self.base_url.join(&format!("/api/v1/sessions/{}/fs-snapshots", session_id))?;
        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }
        self.get(url.as_ref()).await
    }

    /// Create a named filesystem snapshot for a session timeline.
    pub async fn create_session_fs_snapshot(
        &self,
        session_id: &str,
        request: &CreateSessionFsSnapshotRequest,
    ) -> RestClientResult<SessionFsSnapshot> {
        let url = format!("/api/v1/sessions/{}/fs-snapshots", session_id);
        self.post(&url, request).await
    }

    /// Reclaim (delete) a selection of session timeline snapshots and
    /// receive the recomputed disk footprint. Pinned snapshots (active or
    /// live branch points) are reported as rejected rather than deleted.
    pub async fn reclaim_session_fs_snapshots(
        &self,
        session_id: &str,
        request: &ReclaimSessionFsSnapshotsRequest,
    ) -> RestClientResult<ReclaimSessionFsSnapshotsResponse> {
        let url = format!("/api/v1/sessions/{}/fs-snapshots/reclaim", session_id);
        self.post(&url, request).await
    }

    /// Create a user moment and its associated branchable filesystem snapshot.
    pub async fn create_session_moment(
        &self,
        session_id: &str,
        request: &CreateSessionMomentRequest,
    ) -> RestClientResult<SessionMoment> {
        let url = format!("/api/v1/sessions/{}/moments", session_id);
        self.post(&url, request).await
    }

    /// Resolve a read-only seek view for a session timeline reference.
    pub async fn seek_session(
        &self,
        session_id: &str,
        request: &SessionSeekRequest,
    ) -> RestClientResult<SessionSeekResponse> {
        let url = format!("/api/v1/sessions/{}/seek", session_id);
        self.post(&url, request).await
    }

    /// Branch a session from a timeline moment, timestamp, or snapshot.
    pub async fn branch_session_from_moment(
        &self,
        session_id: &str,
        request: &SessionBranchFromMomentRequest,
    ) -> RestClientResult<SessionBranchFromMomentResponse> {
        let url = format!("/api/v1/sessions/{}/session-branch", session_id);
        self.post(&url, request).await
    }

    /// List child branches in the session DAG.
    pub async fn list_session_branches(
        &self,
        session_id: &str,
    ) -> RestClientResult<SessionBranchesResponse> {
        let url = format!("/api/v1/sessions/{}/branches", session_id);
        self.get(&url).await
    }

    /// Produce a deterministic lightweight summary for a session.
    pub async fn summarize_session(
        &self,
        session_id: &str,
        request: &SessionSummarizeRequest,
    ) -> RestClientResult<SessionSummarizeResponse> {
        let url = format!("/api/v1/sessions/{}/summarize", session_id);
        self.post(&url, request).await
    }

    /// Download durable session recording data reconstructed from AHR events.
    pub async fn download_session_recording(
        &self,
        session_id: &str,
        query: Option<&SessionRecordingQuery>,
    ) -> RestClientResult<SessionRecordingResponse> {
        let mut url = self.base_url.join(&format!("/api/v1/sessions/{}/recording", session_id))?;
        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }
        self.get(url.as_ref()).await
    }

    /// Session-Sharing M13 follower RPC: list the session's terminal
    /// snapshot-moments (id/label/anchor/scrollback line) read from the
    /// server's locally-held `recording.ahr`.
    pub async fn get_recording_moments(
        &self,
        session_id: &str,
    ) -> RestClientResult<RecordingMomentIndexResponse> {
        let url = format!("/api/v1/sessions/{}/recording/moments", session_id);
        self.get(&url).await
    }

    /// Session-Sharing M13 follower RPC: seek to a recorded moment and receive
    /// the rendered terminal grid and/or the minimal AHR event range needed to
    /// render it locally.
    pub async fn seek_recording(
        &self,
        session_id: &str,
        request: &RecordingSeekRequest,
    ) -> RestClientResult<RecordingSeekResponse> {
        let url = format!("/api/v1/sessions/{}/recording/seek", session_id);
        self.post(&url, request).await
    }

    /// Session-Sharing M13 follower RPC: fetch a bounded range of AHR
    /// `Data`/`Resize` events (by byte offset or timestamp) to extend
    /// scrollback on demand.
    pub async fn get_recording_history(
        &self,
        session_id: &str,
        query: Option<&RecordingHistoryQuery>,
    ) -> RestClientResult<RecordingHistoryResponse> {
        let mut url = self.base_url.join(&format!(
            "/api/v1/sessions/{}/recording/history",
            session_id
        ))?;
        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }
        self.get(url.as_ref()).await
    }

    /// Read bytes from the selected AgentHarborFS branch head snapshot.
    pub async fn read_agentharborfs_branch_file(
        &self,
        id: &str,
        path: &str,
    ) -> RestClientResult<AgentHarborFsBranchFileDocument> {
        self.read_agentharborfs_branch_file_with_range(id, path, None).await
    }

    /// Read bytes from the selected AgentHarborFS branch head snapshot with an optional Range header.
    pub async fn read_agentharborfs_branch_file_with_range(
        &self,
        id: &str,
        path: &str,
        range: Option<&str>,
    ) -> RestClientResult<AgentHarborFsBranchFileDocument> {
        let encoded_path = encode_file_path(path)?;
        let url = self
            .base_url
            .join(&format!("/api/v1/branches/{}/files/{}", id, encoded_path))?
            .to_string();
        let mut request = self.http_client.get(&url);
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }

        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if !(status.is_success() || status == StatusCode::RANGE_NOT_SATISFIABLE) {
            let text = response.text().await?;
            return Err(error_for_status(status, text));
        }

        let headers = response.headers().clone();
        let bytes = response.bytes().await?.to_vec();
        Ok(AgentHarborFsBranchFileDocument {
            bytes,
            status,
            content_type: header_to_string(&headers, CONTENT_TYPE.as_str()),
            content_length: header_to_string(&headers, CONTENT_LENGTH.as_str())
                .and_then(|value| value.parse().ok()),
            content_range: header_to_string(&headers, CONTENT_RANGE.as_str()),
            accept_ranges: header_to_string(&headers, ACCEPT_RANGES.as_str()),
            branch_id: header_to_string(&headers, "X-AH-Branch-Id"),
            snapshot_id: header_to_string(&headers, "X-AH-Snapshot-Id"),
            path: header_to_string(&headers, "X-AH-File-Path"),
        })
    }

    /// Create or replace bytes in a task-management AgentHarborFS branch head.
    pub async fn write_agentharborfs_branch_file(
        &self,
        id: &str,
        path: &str,
        bytes: Vec<u8>,
        expected_head: Option<&str>,
    ) -> RestClientResult<BranchFsMutationResponse> {
        let encoded_path = encode_file_path(path)?;
        let url = self.base_url.join(&format!("/api/v1/branches/{}/files/{}", id, encoded_path))?;
        let mut request = self
            .http_client
            .request(Method::PUT, url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(bytes);
        if let Some(expected_head) = expected_head {
            request = request.header(IF_MATCH, format!("\"{expected_head}\""));
        }
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(response.json::<BranchFsMutationResponse>().await?)
    }

    /// Create a directory in a task-management AgentHarborFS branch head.
    pub async fn create_agentharborfs_branch_directory(
        &self,
        id: &str,
        path: &str,
        expected_head: Option<&str>,
    ) -> RestClientResult<BranchFsMutationResponse> {
        let encoded_path = encode_file_path(path)?;
        let url = self.base_url.join(&format!(
            "/api/v1/branches/{}/directories/{}",
            id, encoded_path
        ))?;
        let mut request = self.http_client.request(Method::POST, url);
        if let Some(expected_head) = expected_head {
            request = request.header(IF_MATCH, format!("\"{expected_head}\""));
        }
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(response.json::<BranchFsMutationResponse>().await?)
    }

    /// Delete a file or empty directory from a task-management AgentHarborFS branch head.
    pub async fn delete_agentharborfs_branch_path(
        &self,
        id: &str,
        path: &str,
        expected_head: Option<&str>,
    ) -> RestClientResult<BranchFsMutationResponse> {
        let encoded_path = encode_file_path(path)?;
        let url = self.base_url.join(&format!("/api/v1/branches/{}/files/{}", id, encoded_path))?;
        let mut request = self.http_client.request(Method::DELETE, url);
        if let Some(expected_head) = expected_head {
            request = request.header(IF_MATCH, format!("\"{expected_head}\""));
        }
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(response.json::<BranchFsMutationResponse>().await?)
    }

    /// Move or rename a file or directory in a task-management AgentHarborFS branch head.
    pub async fn move_agentharborfs_branch_path(
        &self,
        id: &str,
        request_body: &BranchFsMoveRequest,
        expected_head: Option<&str>,
    ) -> RestClientResult<BranchFsMutationResponse> {
        let url = self.base_url.join(&format!("/api/v1/branches/{}/moves", id))?;
        let mut request = self
            .http_client
            .request(Method::POST, url)
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(request_body)?);
        if let Some(expected_head) = expected_head {
            request = request.header(IF_MATCH, format!("\"{expected_head}\""));
        }
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(response.json::<BranchFsMutationResponse>().await?)
    }

    /// Read raw bytes from a session's selected/head snapshot.
    pub async fn read_session_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> RestClientResult<SessionFileDocument> {
        self.read_session_file_with_range(session_id, path, None, None).await
    }

    /// Read raw bytes from a session snapshot with optional Range and snapshot query.
    pub async fn read_session_file_with_range(
        &self,
        session_id: &str,
        path: &str,
        range: Option<&str>,
        query: Option<&SessionFileQuery>,
    ) -> RestClientResult<SessionFileDocument> {
        let encoded_path = encode_file_path(path)?;
        let mut url = self.base_url.join(&format!(
            "/api/v1/sessions/{}/files/content/{}",
            session_id, encoded_path
        ))?;
        append_session_file_query(&mut url, query);
        let mut request = self.http_client.get(url);
        if let Some(range) = range {
            request = request.header(RANGE, range);
        }

        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if !(status.is_success() || status == StatusCode::RANGE_NOT_SATISFIABLE) {
            let text = response.text().await?;
            return Err(error_for_status(status, text));
        }

        let headers = response.headers().clone();
        let bytes = response.bytes().await?.to_vec();
        Ok(SessionFileDocument {
            bytes,
            status,
            content_type: header_to_string(&headers, CONTENT_TYPE.as_str()),
            content_length: header_to_string(&headers, CONTENT_LENGTH.as_str())
                .and_then(|value| value.parse().ok()),
            content_range: header_to_string(&headers, CONTENT_RANGE.as_str()),
            accept_ranges: header_to_string(&headers, ACCEPT_RANGES.as_str()),
            session_id: header_to_string(&headers, "X-AH-Session-Id"),
            snapshot_id: header_to_string(&headers, "X-AH-Snapshot-Id"),
            path: header_to_string(&headers, "X-AH-File-Path"),
        })
    }

    /// List sessions with optional filtering
    pub async fn list_sessions(
        &self,
        filters: Option<&FilterQuery>,
    ) -> RestClientResult<SessionListResponse> {
        let mut url = self.base_url.join("/api/v1/sessions")?;

        if let Some(filters) = filters {
            let query_params = self.build_query_params(filters);
            url.set_query(Some(&query_params));
        }

        self.get(url.as_ref()).await
    }

    /// Search the sessions of the caller's tenant
    /// (`GET /api/v1/search/sessions`, `specs/Federated-Session-Search.md`
    /// §3.3): `limit` hits at most, of `agent` only when given.
    pub async fn search_sessions(
        &self,
        query: &str,
        limit: Option<usize>,
        agent: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::SessionSearchResponse> {
        let mut url = self.base_url.join("/api/v1/search/sessions")?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", query);
            if let Some(limit) = limit {
                pairs.append_pair("limit", &limit.to_string());
            }
            if let Some(agent) = agent {
                pairs.append_pair("agent", agent);
            }
        }
        self.get(url.as_ref()).await
    }

    /// The turns of a session around the turns that match `around`
    /// (`GET /api/v1/sessions/{id}/excerpt`), with `context` turns on each
    /// side, for at most `max` matches.
    pub async fn session_excerpt(
        &self,
        session_id: &str,
        around: &str,
        context: Option<usize>,
        max: Option<usize>,
    ) -> RestClientResult<ah_rest_api_contract::SessionExcerptResponse> {
        let mut url = self.base_url.join(&format!(
            "/api/v1/sessions/{}/excerpt",
            encode_path_segment(session_id)
        ))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("around", around);
            if let Some(context) = context {
                pairs.append_pair("context", &context.to_string());
            }
            if let Some(max) = max {
                pairs.append_pair("max", &max.to_string());
            }
        }
        self.get(url.as_ref()).await
    }

    /// List a task's feedback requests (`GET /api/v1/tasks/{id}/feedback`).
    pub async fn list_task_feedback(
        &self,
        task_id: &str,
    ) -> RestClientResult<FeedbackListResponse> {
        let url = format!("/api/v1/tasks/{}/feedback", encode_path_segment(task_id));
        self.get(&url).await
    }

    /// Answer a feedback request
    /// (`POST /api/v1/tasks/{id}/feedback/{fid}/respond`).
    pub async fn respond_to_feedback(
        &self,
        task_id: &str,
        feedback_id: &str,
        request: &RespondToFeedbackRequest,
    ) -> RestClientResult<RespondToFeedbackResponse> {
        let url = format!(
            "/api/v1/tasks/{}/feedback/{}/respond",
            encode_path_segment(task_id),
            encode_path_segment(feedback_id)
        );
        self.post(&url, request).await
    }

    /// Read one content file of a feedback request
    /// (`GET /api/v1/tasks/{id}/feedback/{fid}/content/{path}`).
    ///
    /// Returns `Ok(None)` when the server reports the file absent (`404`), so a
    /// caller can tell "no such file" from a transport or server failure.
    pub async fn read_feedback_content(
        &self,
        task_id: &str,
        feedback_id: &str,
        path: &str,
    ) -> RestClientResult<Option<Vec<u8>>> {
        let url = self
            .base_url
            .join(&format!(
                "/api/v1/tasks/{}/feedback/{}/content/{}",
                encode_path_segment(task_id),
                encode_path_segment(feedback_id),
                encode_file_path(path)?
            ))?
            .to_string();
        let response = self.send_authenticated(self.http_client.get(&url)).await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let text = response.text().await?;
            return Err(error_for_status(status, text));
        }
        Ok(Some(response.bytes().await?.to_vec()))
    }

    /// Get a specific session
    pub async fn get_session(&self, session_id: &str) -> RestClientResult<Session> {
        let url = format!("/api/v1/sessions/{}", session_id);
        self.get(&url).await
    }

    /// The session a reference names (`GET /api/v1/sessions/resolve`,
    /// `specs/Session-Handles.md` SH-AREQ7): an exact id, a full or short
    /// handle, or an id prefix, read by the server.
    ///
    /// A `404` is [`SessionResolution::NotFound`] and a `409` with the
    /// ambiguity body is [`SessionResolution::Ambiguous`]; every other
    /// failure is an error.
    pub async fn resolve_session_reference(
        &self,
        reference: &str,
    ) -> RestClientResult<SessionResolution> {
        let mut url = self.base_url.join("/api/v1/sessions/resolve")?;
        url.query_pairs_mut().append_pair("ref", reference);
        let response = self.send_authenticated(self.http_client.get(url.as_str())).await?;
        let status = response.status();
        let text = response.text().await?;
        // SH-AREQ9: a `responsibility:<label>` that names no one session
        // (`404`, `409`, `410` or `422`) is answered with its reason, which
        // a caller shows rather than its own not-found.
        if !status.is_success() {
            if let Some(refusal) = ah_rest_api_contract::ResponsibilityRefusal::from_body(&text)
                .filter(|refusal| {
                    ah_rest_api_contract::ResponsibilityRefusal::status_for_code(&refusal.code)
                        == Some(status.as_u16())
                })
            {
                return Ok(SessionResolution::ResponsibilityRefused(Box::new(refusal)));
            }
        }
        if status == StatusCode::NOT_FOUND {
            return Ok(SessionResolution::NotFound);
        }
        if status == StatusCode::CONFLICT {
            // The ambiguity body is not a problem document, so it is read
            // here whole rather than through the error path, which keeps
            // only a bounded excerpt of a body it cannot parse.
            if let Ok(ambiguous) =
                serde_json::from_str::<ah_rest_api_contract::AmbiguousSessionReference>(&text)
            {
                return Ok(SessionResolution::Ambiguous(ambiguous.candidates));
            }
        }
        if !status.is_success() {
            return Err(error_for_status(status, text));
        }
        let resolved: ah_rest_api_contract::ResolvedSession =
            serde_json::from_str(&text).map_err(|error| {
                RestClientError::UnexpectedResponse(format!(
                    "the session resolver answered a body that is not a session: {error}"
                ))
            })?;
        Ok(SessionResolution::Found(Box::new(resolved)))
    }

    /// Every responsibility binding and who holds its handle
    /// (`GET /api/v1/responsibilities`, `specs/Session-Handles.md` SH-AREQ10).
    pub async fn list_responsibilities(
        &self,
    ) -> RestClientResult<ah_rest_api_contract::ResponsibilityBindingList> {
        self.get("/api/v1/responsibilities").await
    }

    /// Bind `label` to the full handle `handle`
    /// (`PUT /api/v1/responsibilities/{label}`, SH-AREQ9).
    pub async fn bind_responsibility(
        &self,
        label: &str,
        handle: &str,
    ) -> RestClientResult<ah_rest_api_contract::ResponsibilityBindingView> {
        let path = format!(
            "/api/v1/responsibilities/{}",
            url::form_urlencoded::byte_serialize(label.as_bytes()).collect::<String>()
        );
        let body = ah_rest_api_contract::BindResponsibilityRequest {
            handle: handle.to_string(),
        };
        self.put(&path, &body).await
    }

    /// Remove the binding of `label`
    /// (`DELETE /api/v1/responsibilities/{label}`, SH-AREQ9).
    pub async fn unbind_responsibility(&self, label: &str) -> RestClientResult<()> {
        let path = format!(
            "/api/v1/responsibilities/{}",
            url::form_urlencoded::byte_serialize(label.as_bytes()).collect::<String>()
        );
        self.delete(&path).await
    }

    /// One notification of the inbox with its deliveries
    /// (`GET /api/v1/notifications/{id}`, `specs/Notification-Routing.md`).
    /// Reads only. Returned as JSON: the notification types belong to the
    /// routing crate, which this client does not depend on.
    pub async fn get_notification(&self, id: &str) -> RestClientResult<serde_json::Value> {
        let path = format!(
            "/api/v1/notifications/{}",
            url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>()
        );
        self.get(&path).await
    }

    /// The notification `id` and the earlier, still open notifications of
    /// its correlation, oldest first
    /// (`GET /api/v1/notifications/{id}/correlated`). Reads only.
    pub async fn get_correlated_notifications(
        &self,
        id: &str,
    ) -> RestClientResult<Vec<serde_json::Value>> {
        let path = format!(
            "/api/v1/notifications/{}/correlated",
            url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>()
        );
        self.get(&path).await
    }

    /// Acknowledge a notification
    /// (`POST /api/v1/notifications/{id}/acknowledge`).
    pub async fn acknowledge_notification(&self, id: &str) -> RestClientResult<()> {
        let path = format!(
            "/api/v1/notifications/{}/acknowledge",
            url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>()
        );
        let _: serde_json::Value = self.post(&path, &serde_json::json!({})).await?;
        Ok(())
    }

    /// Get a specific session together with its lifecycle liveness state.
    pub async fn get_session_view(&self, session_id: &str) -> RestClientResult<SessionView> {
        let url = format!("/api/v1/sessions/{}", session_id);
        self.get(&url).await
    }

    /// The items waiting for the operator, in the server's next-item
    /// selector order (`GET /api/v1/inbox`).
    pub async fn get_inbox(&self) -> RestClientResult<ah_rest_api_contract::InboxResponse> {
        self.get("/api/v1/inbox").await
    }

    /// The Department SaaS Connector catalog
    /// (`GET /api/v1/extensions?category=saas-connector`): every installed and
    /// built-in `saas-connector` Extension with its connector policy summary.
    pub async fn list_saas_connectors(
        &self,
    ) -> RestClientResult<ah_rest_api_contract::ConnectorCatalogResponse> {
        self.get("/api/v1/extensions?category=saas-connector").await
    }

    /// The Department Preset catalog
    /// (`GET /api/v1/extensions?category=department-preset`): every installed
    /// and built-in `department-preset` Extension with its `depends_on`.
    pub async fn list_department_presets(
        &self,
    ) -> RestClientResult<ah_rest_api_contract::ConnectorCatalogResponse> {
        self.get("/api/v1/extensions?category=department-preset").await
    }

    /// The state of each credential an Extension declares in the server's
    /// device vault (`GET /api/v1/extensions/{name}/credential-status`):
    /// sealed, missing, ambiguous or unknown, with the OAuth expiry and the
    /// intersected egress hosts. Never carries a secret or token.
    pub async fn extension_credential_status(
        &self,
        name: &str,
    ) -> RestClientResult<ah_rest_api_contract::ExtensionCredentialStatusResponse> {
        self.get(&format!(
            "/api/v1/extensions/{}/credential-status",
            encode_path_segment(name)
        ))
        .await
    }

    /// Hold a write-gated connector tool call as an approval proposal
    /// (`POST /api/v1/proposals`): the Connector Tool Gateway's entry point.
    pub async fn create_proposal(
        &self,
        request: &ah_rest_api_contract::CreateProposalRequest,
    ) -> RestClientResult<ah_rest_api_contract::CreateProposalResponse> {
        self.post("/api/v1/proposals", request).await
    }

    /// A session's effective capability policy
    /// (`GET /api/v1/sessions/{id}/capability-policy`,
    /// `specs/Interactive-Login-Requests.md` APR-AREQ11): per step capability,
    /// and per capability and tier of the session's connector tools, the effect
    /// in the `session` context, where it came from and the policy revision.
    /// Readable by the session's own agent credential and by a person; the
    /// Connector Tool Gateway keeps its copy from it.
    pub async fn session_capability_policy(
        &self,
        session_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::SessionEffectivePolicy> {
        self.get(&format!(
            "/api/v1/sessions/{}/capability-policy",
            path_component(session_id)
        ))
        .await
    }

    /// List write-gated tool proposals (`GET /api/v1/proposals`), optionally
    /// of one department and/or one status (`pending`, `approved`, `rejected`).
    pub async fn list_proposals(
        &self,
        department: Option<&str>,
        status: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::ProposalListResponse> {
        let mut query: Vec<String> = Vec::new();
        if let Some(department) = department {
            query.push(format!("department={}", path_component(department)));
        }
        if let Some(status) = status {
            query.push(format!("status={}", path_component(status)));
        }
        let path = if query.is_empty() {
            "/api/v1/proposals".to_string()
        } else {
            format!("/api/v1/proposals?{}", query.join("&"))
        };
        self.get(&path).await
    }

    /// One proposal (`GET /api/v1/proposals/{id}`).
    pub async fn get_proposal(
        &self,
        proposal_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::Proposal> {
        self.get(&format!(
            "/api/v1/proposals/{}",
            path_component(proposal_id)
        ))
        .await
    }

    /// Approve a proposal and execute its held call
    /// (`POST /api/v1/proposals/{id}/approve`). `approver_token` is the local
    /// approver credential an unauthenticated owner presents
    /// (`X-AH-Proposal-Approver`); a signed-in caller passes `None`.
    pub async fn approve_proposal(
        &self,
        proposal_id: &str,
        note: Option<&str>,
        approver_token: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::Proposal> {
        self.decide_proposal(proposal_id, "approve", note, approver_token).await
    }

    /// Reject a proposal (`POST /api/v1/proposals/{id}/reject`); see
    /// [`Self::approve_proposal`] for `approver_token`.
    pub async fn reject_proposal(
        &self,
        proposal_id: &str,
        note: Option<&str>,
        approver_token: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::Proposal> {
        self.decide_proposal(proposal_id, "reject", note, approver_token).await
    }

    async fn decide_proposal(
        &self,
        proposal_id: &str,
        verb: &str,
        note: Option<&str>,
        approver_token: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::Proposal> {
        let body = ah_rest_api_contract::DecideProposalRequest {
            note: note.map(str::to_string),
        };
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(token) = approver_token {
            let mut value = reqwest::header::HeaderValue::from_str(token).map_err(|_| {
                RestClientError::Auth("the approver credential is not a header value".to_string())
            })?;
            value.set_sensitive(true);
            headers.insert("x-ah-proposal-approver", value);
        }
        self.request_json_with_headers(
            Method::POST,
            &format!("/api/v1/proposals/{}/{verb}", path_component(proposal_id)),
            headers,
            Some(&body),
        )
        .await
    }

    /// Raise the tripped spend ceiling a session is paused on and resume it
    /// (`POST /api/v1/sessions/{id}/approve-budget`,
    /// `specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit Trail").
    /// `approver_token` is the local approver credential an unauthenticated
    /// local owner presents (`X-AH-Proposal-Approver`); a signed-in caller
    /// passes `None`. A refusal is a [`RestClientError::ServerError`] whose
    /// detail starts with the refusal's code (`spend_envelope_exceeded: …`).
    pub async fn approve_session_budget(
        &self,
        session_id: &str,
        request: &ah_rest_api_contract::ApproveBudgetRequest,
        approver_token: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::ApproveBudgetResponse> {
        self.approve_budget(
            &format!(
                "/api/v1/sessions/{}/approve-budget",
                path_component(session_id)
            ),
            request,
            approver_token,
        )
        .await
    }

    /// [`Self::approve_session_budget`] for the ceiling a task's paused
    /// sessions stand on (`POST /api/v1/tasks/{taskId}/approve-budget`).
    pub async fn approve_task_budget(
        &self,
        task_id: &str,
        request: &ah_rest_api_contract::ApproveBudgetRequest,
        approver_token: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::ApproveBudgetResponse> {
        self.approve_budget(
            &format!("/api/v1/tasks/{}/approve-budget", path_component(task_id)),
            request,
            approver_token,
        )
        .await
    }

    /// Approve a top-up of one window of a workspace's tripped spend circuit
    /// breaker (`POST /api/v1/workspaces/{id}/breaker/approve`;
    /// `specs/Spend-Circuit-Breakers.md` § "Workspace-Template Circuit
    /// Breaker", item 11). The approver credential and the refusal's body are
    /// handled as for [`Self::approve_session_budget`].
    pub async fn approve_workspace_breaker(
        &self,
        workspace_id: &str,
        request: &ah_rest_api_contract::ApproveWorkspaceBreakerRequest,
        approver_token: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::ApproveWorkspaceBreakerResponse> {
        self.approve_budget(
            &format!(
                "/api/v1/workspaces/{}/breaker/approve",
                path_component(workspace_id)
            ),
            request,
            approver_token,
        )
        .await
    }

    async fn approve_budget<Req, Resp>(
        &self,
        path: &str,
        request: &Req,
        approver_token: Option<&str>,
    ) -> RestClientResult<Resp>
    where
        Req: serde::Serialize,
        Resp: serde::de::DeserializeOwned,
    {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(token) = approver_token {
            let mut value = reqwest::header::HeaderValue::from_str(token).map_err(|_| {
                RestClientError::Auth("the approver credential is not a header value".to_string())
            })?;
            value.set_sensitive(true);
            headers.insert("x-ah-proposal-approver", value);
        }
        match self.request_json_with_headers(Method::POST, path, headers, Some(request)).await {
            Err(RestClientError::ServerError { status, details }) => {
                // The refusal's own body (`SpendApprovalErrorBody`) is not a
                // problem document: keep its code and the next approver in
                // the detail a caller reads.
                let body = serde_json::from_str::<ah_rest_api_contract::SpendApprovalErrorBody>(
                    &details.detail,
                );
                let details = match body {
                    Ok(body) => {
                        let mut detail = format!("{}: {}", body.error, body.detail);
                        if let Some(next) = &body.next_approver {
                            detail.push_str(&format!(" (ask {}", next.role));
                            if !next.people.is_empty() {
                                detail.push_str(&format!(": {}", next.people.join(", ")));
                            }
                            detail.push(')');
                        }
                        Box::new(ProblemDetails {
                            problem_type: format!("about:{}", body.error),
                            title: body.error,
                            status: Some(status.as_u16()),
                            detail,
                            errors: Default::default(),
                        })
                    }
                    Err(_) => details,
                };
                Err(RestClientError::ServerError { status, details })
            }
            other => other,
        }
    }

    /// What the account picker lists for `agent`
    /// (`GET /api/v1/account-picker?agent=…[&sessionId=…][&repo=…]`,
    /// `specs/REST-Service/API.md` § "Account Picker Items"). `session_id` is
    /// the session being switched, `repo` the repository of a launch with no
    /// session yet; the query is built with escaping, so a repository URL
    /// travels intact.
    pub async fn get_account_picker(
        &self,
        agent: &str,
        session_id: Option<&str>,
        repo: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::AccountPickerItems> {
        let mut path =
            url::Url::parse("http://localhost/api/v1/account-picker").expect("static path parses");
        {
            let mut pairs = path.query_pairs_mut();
            pairs.append_pair("agent", agent);
            if let Some(session_id) = session_id {
                pairs.append_pair("sessionId", session_id);
            }
            if let Some(repo) = repo {
                pairs.append_pair("repo", repo);
            }
        }
        let path = format!("{}?{}", path.path(), path.query().unwrap_or_default());
        self.get(&path).await
    }

    /// `POST /api/v1/sessions/{id}/account-switch`
    /// (`specs/REST-Service/API.md` § "Switch Session Account"): move the
    /// session's next request to `request.target_account`, or to the account
    /// the strategy `request.strategy` chooses. The answer names the account
    /// the session was on and the one it is on now.
    ///
    /// A refusal is an [`AccountSwitchClientError`]: the status, the `409`
    /// reason (`pinned`, `no_alternate`, `target_not_permitted`) and the body's
    /// `error` code (`unknown_strategy`, `holder_unreachable`, ...), which the
    /// generic [`RestClientError`] would leave inside a problem document the
    /// refusal bodies are not.
    pub async fn post_account_switch(
        &self,
        session_id: &str,
        request: &ah_rest_api_contract::AccountSwitchRequest,
    ) -> Result<ah_rest_api_contract::AccountSwitchResponse, AccountSwitchClientError> {
        let url = self
            .base_url
            .join(&format!("/api/v1/sessions/{session_id}/account-switch"))
            .map_err(|error| AccountSwitchClientError::transport(error.to_string()))?;
        let response = self
            .send_authenticated(self.http_client.post(url).json(request))
            .await
            .map_err(|error| AccountSwitchClientError::transport(error.to_string()))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| AccountSwitchClientError::transport(error.to_string()))?;
        if status.is_success() {
            return serde_json::from_str(&text).map_err(|error| {
                AccountSwitchClientError::transport(format!("the answer is malformed: {error}"))
            });
        }
        let body: Option<serde_json::Value> = serde_json::from_str(&text).ok();
        Err(AccountSwitchClientError {
            status: Some(status.as_u16()),
            reason: body
                .as_ref()
                .and_then(|body| body.get("reason"))
                .and_then(|reason| serde_json::from_value(reason.clone()).ok()),
            code: body
                .as_ref()
                .and_then(|body| body.get("error"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            transport: None,
        })
    }

    /// The account limits the server serves (`GET /api/v1/account-limits`,
    /// `specs/Account-Limits-Dashboard.md`): every account with its windows
    /// and, on a hub, the fleet-wide `runway` of each (AL-AREQ13). The session
    /// viewer's runway segment and account popup render what it serves.
    pub async fn get_account_limits(
        &self,
    ) -> RestClientResult<ah_rest_api_contract::AccountLimitsList> {
        self.get_account_limits_with_retry_after()
            .await
            .map_err(|failure| failure.error)
    }

    /// [`Self::get_account_limits`], keeping the hub's `Retry-After` of a
    /// refusal, which a periodic poll honours ([`crate::herd::PollPacer`]).
    pub async fn get_account_limits_with_retry_after(
        &self,
    ) -> Result<ah_rest_api_contract::AccountLimitsList, crate::herd::HubError> {
        let unhinted = |error: RestClientError| crate::herd::HubError {
            error,
            retry_after: None,
        };
        let url = self
            .base_url
            .join("/api/v1/account-limits")
            .map_err(|error| unhinted(error.into()))?;
        let response =
            self.send_authenticated(self.http_client.get(url)).await.map_err(unhinted)?;
        let retry_after = if response.status().is_success() {
            None
        } else {
            crate::herd::retry_after_header(response.headers())
        };
        self.handle_response(response)
            .await
            .map_err(|error| crate::herd::HubError { error, retry_after })
    }

    /// The plan-worth listing (`GET /api/v1/account-limits/plan-worth`,
    /// `specs/Account-Limits-Dashboard.md` AL-AREQ12): each priced plan
    /// series of the server's accounts with its estimate of `K`. The session
    /// viewer prices a subscription request's real cost with it
    /// (`specs/Credentials-Management.md` § Plan cost).
    pub async fn get_plan_worth(&self) -> RestClientResult<ah_rest_api_contract::PlanWorthList> {
        self.get("/api/v1/account-limits/plan-worth").await
    }

    /// Change a session's priority (`PATCH /api/v1/sessions/{id}`).
    ///
    /// The server records a `priority_changed` timeline event when the level
    /// actually changes. Returns the session as the server now has it.
    pub async fn update_session_priority(
        &self,
        session_id: &str,
        priority: ah_domain_types::SessionPriority,
    ) -> RestClientResult<SessionView> {
        let url = format!("/api/v1/sessions/{}", session_id);
        let request = UpdateSessionRequest {
            priority: Some(priority),
            ..UpdateSessionRequest::default()
        };
        self.patch(&url, &request).await
    }

    /// Rename a live session (`PATCH /api/v1/sessions/{id}` with `name`,
    /// `specs/Session-Handles.md` SH-AREQ8). The server refuses a name that
    /// breaks SH-AREQ2's grammar (`400`) or that a live session of the same
    /// scope holds (`409`, naming it). Returns the session as the server now
    /// has it, its handle history included.
    pub async fn rename_session(
        &self,
        session_id: &str,
        name: &str,
    ) -> RestClientResult<SessionView> {
        let url = format!("/api/v1/sessions/{}", session_id);
        let request = UpdateSessionRequest {
            name: Some(name.to_string()),
            ..UpdateSessionRequest::default()
        };
        self.patch(&url, &request).await
    }

    /// Tell the server the operator is looking at the session now
    /// (`PUT /api/v1/sessions/{id}/viewing`, no body, `204`): the Manager's
    /// evaluation scheduler holds the session's waiting item until 60 s after
    /// the last one. See `ah_cli::viewing_heartbeat` for the cadence.
    pub async fn put_session_viewing(&self, session_id: &str) -> RestClientResult<()> {
        let url = format!("/api/v1/sessions/{}/viewing", session_id);
        self.request(Method::PUT, &url, None::<&()>).await
    }

    /// Report this client's attention (UI-Broker § Client Attention Reports).
    pub async fn put_client_attention(
        &self,
        client_id: &str,
        report: &ah_rest_api_contract::client_attention::ClientAttentionReport,
    ) -> RestClientResult<ah_rest_api_contract::client_attention::ClientAttentionLease> {
        let url = format!("/api/v1/ui/clients/{client_id}");
        self.request(Method::PUT, &url, Some(report)).await
    }

    /// Withdraw this client's attention report.
    pub async fn delete_client_attention(&self, client_id: &str) -> RestClientResult<()> {
        let url = format!("/api/v1/ui/clients/{client_id}");
        self.request(Method::DELETE, &url, None::<&()>).await
    }

    /// Stop a session
    pub async fn stop_session(
        &self,
        session_id: &str,
        reason: Option<&str>,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/sessions/{}/stop", session_id);
        let body = reason.map(|r| SessionControlRequest {
            reason: Some(r.to_string()),
        });
        self.post(&url, &body).await
    }

    /// Cancel a session (force terminate) and delete it.
    pub async fn cancel_session(&self, session_id: &str) -> RestClientResult<()> {
        self.cancel_session_with_reason(session_id, None).await
    }

    /// Cancel and delete a session, saying why: the reason travels as the
    /// `DELETE`'s `{ "reason": "..." }` body, and for a sub-session it is
    /// delivered to the agent that launched it
    /// (`specs/Session-Activity-States.md` § "Abandoning a session is
    /// deleting it"). `None` sends no body.
    pub async fn cancel_session_with_reason(
        &self,
        session_id: &str,
        reason: Option<&str>,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/sessions/{}", session_id);
        match reason {
            Some(reason) => {
                let body = DeleteSessionRequest {
                    reason: Some(reason.to_string()),
                };
                self.request(Method::DELETE, &url, Some(&body)).await
            }
            None => self.delete(&url).await,
        }
    }

    /// Pause a session
    pub async fn pause_session(&self, session_id: &str) -> RestClientResult<()> {
        let url = format!("/api/v1/sessions/{}/pause", session_id);
        self.post_empty(&url).await
    }

    /// Resume a session
    pub async fn resume_session(&self, session_id: &str) -> RestClientResult<()> {
        let url = format!("/api/v1/sessions/{}/resume", session_id);
        self.post_empty(&url).await
    }

    /// Inject a prompt into an existing session
    pub async fn prompt_session(
        &self,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> RestClientResult<SessionPromptResponse> {
        let url = format!("/api/v1/sessions/{}/prompt", session_id);
        self.post(&url, request).await
    }

    /// List the live participant roster for a session
    /// (`GET /api/v1/sessions/{id}/participants`, Multi-Participant-Sessions M0).
    pub async fn session_participants(
        &self,
        session_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::SessionParticipantsResponse> {
        let url = format!("/api/v1/sessions/{}/participants", session_id);
        self.get(&url).await
    }

    /// Remove a participant from the live roster
    /// (`DELETE /api/v1/sessions/{id}/participants/{participant_id}`,
    /// Session-Sharing **M7** — the Manage panel's per-participant Remove). The
    /// server appends a `Left` roster transition; a `204 No Content` on success.
    pub async fn remove_session_participant(
        &self,
        session_id: &str,
        participant_id: &str,
    ) -> RestClientResult<()> {
        let url = format!(
            "/api/v1/sessions/{}/participants/{}",
            session_id, participant_id
        );
        self.delete(&url).await
    }

    /// Downgrade a participant's authority to view/suggest
    /// (`PATCH /api/v1/sessions/{id}/participants/{participant_id}`,
    /// Session-Sharing **M7** — the Manage panel's per-participant Downgrade).
    /// The server re-emits the participant with `Untrusted` trust (their text
    /// becomes data-only) while keeping them on the roster, and returns the
    /// updated roster entry. `to_mode` is the requested downgrade target
    /// (`"view"` | `"suggest"`).
    pub async fn downgrade_session_participant(
        &self,
        session_id: &str,
        participant_id: &str,
        to_mode: Option<&str>,
    ) -> RestClientResult<ah_rest_api_contract::RosterEntry> {
        let url = format!(
            "/api/v1/sessions/{}/participants/{}",
            session_id, participant_id
        );
        let body = ah_rest_api_contract::DowngradeParticipantRequest {
            to_mode: to_mode.map(|s| s.to_string()),
        };
        self.patch(&url, &body).await
    }

    // ----------------------------------------------------------------
    // Commercial-platform TEAM management (Org-Team OT7)
    //
    // Thin typed wrappers over the platform team-management endpoints
    // (`platform/crates/ah-platform-api/src/team_management_handlers.rs`),
    // served under `/api/v1/orgs/:org_id/teams…`. Every endpoint is
    // org-admin-gated server-side and authenticates the client's bearer/API-key
    // (the same auth this client already applies). The `org` argument is the
    // path `org_id`; team/user/workspace/executor ids are path segments.
    // ----------------------------------------------------------------

    /// `GET /api/v1/orgs/:org/teams` — list the org's active teams (+ member counts).
    pub async fn list_teams(&self, org: &str) -> RestClientResult<Vec<Team>> {
        let url = format!("/api/v1/orgs/{}/teams", org);
        self.get(&url).await
    }

    /// `POST /api/v1/orgs/:org/teams` — create a team in the org.
    pub async fn create_team(
        &self,
        org: &str,
        request: &CreateTeamRequest,
    ) -> RestClientResult<Team> {
        let url = format!("/api/v1/orgs/{}/teams", org);
        self.post(&url, request).await
    }

    /// `PATCH /api/v1/orgs/:org/teams/:team` — rename a team.
    pub async fn rename_team(
        &self,
        org: &str,
        team: &str,
        request: &RenameTeamRequest,
    ) -> RestClientResult<Team> {
        let url = format!("/api/v1/orgs/{}/teams/{}", org, team);
        self.patch(&url, request).await
    }

    /// `DELETE /api/v1/orgs/:org/teams/:team` — soft-delete a team.
    pub async fn delete_team(&self, org: &str, team: &str) -> RestClientResult<()> {
        let url = format!("/api/v1/orgs/{}/teams/{}", org, team);
        self.delete(&url).await
    }

    /// `GET /api/v1/orgs/:org/teams/:team/members` — list a team's members.
    pub async fn list_team_members(
        &self,
        org: &str,
        team: &str,
    ) -> RestClientResult<Vec<TeamMember>> {
        let url = format!("/api/v1/orgs/{}/teams/{}/members", org, team);
        self.get(&url).await
    }

    /// `POST /api/v1/orgs/:org/teams/:team/members` — add (or reactivate) an
    /// existing org member to the team.
    pub async fn add_team_member(
        &self,
        org: &str,
        team: &str,
        request: &AddTeamMemberRequest,
    ) -> RestClientResult<TeamMember> {
        let url = format!("/api/v1/orgs/{}/teams/{}/members", org, team);
        self.post(&url, request).await
    }

    /// `PATCH /api/v1/orgs/:org/teams/:team/members/:user` — change a member's role.
    pub async fn change_team_member_role(
        &self,
        org: &str,
        team: &str,
        user: &str,
        request: &ChangeTeamMemberRoleRequest,
    ) -> RestClientResult<TeamMember> {
        let url = format!("/api/v1/orgs/{}/teams/{}/members/{}", org, team, user);
        self.patch(&url, request).await
    }

    /// `DELETE /api/v1/orgs/:org/teams/:team/members/:user` — remove a member.
    pub async fn remove_team_member(
        &self,
        org: &str,
        team: &str,
        user: &str,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/orgs/{}/teams/{}/members/{}", org, team, user);
        self.delete(&url).await
    }

    /// `PATCH /api/v1/orgs/:org/workspaces/:workspace/team` — move a workspace
    /// between teams (an absent/`None` `team_id` moves it back to org level).
    pub async fn move_workspace_team(
        &self,
        org: &str,
        workspace: &str,
        request: &MoveWorkspaceRequest,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/orgs/{}/workspaces/{}/team", org, workspace);
        self.patch(&url, request).await
    }

    /// `POST /api/v1/orgs/:org/teams/:team/executors/:executor` — enroll
    /// (authorize) an org executor to serve the team (OT5). Idempotent.
    pub async fn enroll_team_executor(
        &self,
        org: &str,
        team: &str,
        executor: &str,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/orgs/{}/teams/{}/executors/{}", org, team, executor);
        self.post_empty(&url).await
    }

    /// `DELETE /api/v1/orgs/:org/teams/:team/executors/:executor` — revoke a
    /// team executor enrollment.
    pub async fn revoke_team_executor(
        &self,
        org: &str,
        team: &str,
        executor: &str,
    ) -> RestClientResult<()> {
        let url = format!("/api/v1/orgs/{}/teams/{}/executors/{}", org, team, executor);
        self.delete(&url).await
    }

    /// `POST /api/v1/orgs/:org/team/invitations` — invite a NEW person by email
    /// directly onto a first-class team. Mirrors the TS client's `inviteToTeam`:
    /// it posts the shared org-invitation endpoint with `teamId`/`teamRole`
    /// filled so the invitee becomes BOTH an org member AND a team member on
    /// accept.
    pub async fn invite_to_team(
        &self,
        org: &str,
        request: &TeamInvitationRequest,
    ) -> RestClientResult<TeamInvitation> {
        let url = format!("/api/v1/orgs/{}/team/invitations", org);
        self.post(&url, request).await
    }

    // ----------------------------------------------------------------
    // SC32 RunningAgent endpoints
    //
    // We accept the input body as `serde_json::Value` so this crate does
    // not need to depend on `ah-running-agent` (which would form a cycle
    // through `ah-core`'s dependency on `ah-rest-client`). Callers
    // construct the body via `serde_json::to_value(&AgentInput::...)`.
    // ----------------------------------------------------------------

    /// `POST /api/v1/sessions/{id}/input` — deliver a typed
    /// `AgentInput` (Prompt / Keystrokes / AcpRequest). The body must
    /// serialize to the externally-tagged shape used by `AgentInput`.
    pub async fn running_agent_input(
        &self,
        session_id: &str,
        input_body: &serde_json::Value,
    ) -> RestClientResult<serde_json::Value> {
        let url = format!("/api/v1/sessions/{}/input", session_id);
        self.post(&url, input_body).await
    }

    /// `POST /api/v1/sessions/{id}/model` — switch active model.
    pub async fn running_agent_set_model(
        &self,
        session_id: &str,
        model_id: &str,
    ) -> RestClientResult<serde_json::Value> {
        let url = format!("/api/v1/sessions/{}/model", session_id);
        let body = serde_json::json!({ "modelId": model_id });
        self.post(&url, &body).await
    }

    /// `POST /api/v1/sessions/{id}/permissions/{req_id}` — respond to
    /// an outstanding permission request.
    pub async fn running_agent_respond_permission(
        &self,
        session_id: &str,
        req_id: &str,
        allow: bool,
    ) -> RestClientResult<serde_json::Value> {
        let url = format!("/api/v1/sessions/{}/permissions/{}", session_id, req_id);
        let body = serde_json::json!({ "allow": allow });
        self.post(&url, &body).await
    }

    /// Get session logs
    pub async fn get_session_logs(
        &self,
        session_id: &str,
        query: Option<&LogQuery>,
    ) -> RestClientResult<SessionLogsResponse> {
        let mut url = format!("/api/v1/sessions/{}/logs", session_id);

        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            url.push('?');
            url.push_str(&query_params);
        }

        self.get(&url).await
    }

    /// Get paginated session event history.
    pub async fn get_session_events_history(
        &self,
        session_id: &str,
        limit: Option<usize>,
    ) -> RestClientResult<serde_json::Value> {
        let limit = limit.unwrap_or(50);
        let url = format!(
            "/api/v1/sessions/{}/events/history?limit={}",
            session_id, limit
        );
        self.get(&url).await
    }

    /// A session's latest events (`GET /api/v1/sessions/{id}/events/history`,
    /// `limit` of them, 200 at most and 50 by default), oldest first, as
    /// [`SessionEvent`]s. An event this build cannot read (a kind it does
    /// not know) is skipped rather than failing the read: a Manager's
    /// scheduler reads another server's history of a session with it
    /// (`specs/Manager-Agent.md` § The evaluation scheduler, "Sessions on
    /// other servers"), and that server may be newer.
    pub async fn get_session_history_events(
        &self,
        session_id: &str,
        limit: Option<usize>,
    ) -> RestClientResult<Vec<ah_rest_api_contract::SessionEvent>> {
        let page = self.get_session_events_history(session_id, limit.or(Some(200))).await?;
        let events = page.get("events").and_then(serde_json::Value::as_array).ok_or_else(|| {
            RestClientError::UnexpectedResponse(
                "the session history holds no `events` list".to_string(),
            )
        })?;
        // Served newest first.
        let mut events: Vec<ah_rest_api_contract::SessionEvent> = events
            .iter()
            .filter_map(|event| serde_json::from_value(event.clone()).ok())
            .collect();
        events.reverse();
        Ok(events)
    }

    /// `POST /api/v1/inbox/items/{itemId}/claim` for `claimant`: the claim
    /// taken or renewed (`200`), or the claim another Manager holds (`409`,
    /// which is an answer, not an error). Any other refusal is an error.
    pub async fn claim_inbox_item(
        &self,
        item_id: &str,
        claimant: &str,
    ) -> RestClientResult<ah_rest_api_contract::InboxClaimOutcome> {
        let url = self.inbox_item_claim_url(item_id)?;
        let request = self.http_client.post(url).json(&ah_rest_api_contract::InboxClaimRequest {
            claimant: Some(claimant.to_string()),
        });
        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if status == StatusCode::CONFLICT {
            let text = response.text().await?;
            return match serde_json::from_str::<ah_rest_api_contract::InboxClaim>(&text) {
                Ok(held) => Ok(ah_rest_api_contract::InboxClaimOutcome::Held(held)),
                Err(_) => Err(error_for_status(status, text)),
            };
        }
        let claim: ah_rest_api_contract::InboxClaim = self.handle_response(response).await?;
        Ok(ah_rest_api_contract::InboxClaimOutcome::Claimed(claim))
    }

    /// `DELETE /api/v1/inbox/items/{itemId}/claim` for `claimant`: the
    /// caller holds no claim on the item afterwards.
    pub async fn release_inbox_item_claim(
        &self,
        item_id: &str,
        claimant: &str,
    ) -> RestClientResult<()> {
        let mut url = self.inbox_item_claim_url(item_id)?;
        url.query_pairs_mut().append_pair("claimant", claimant);
        let response = self.send_authenticated(self.http_client.delete(url)).await?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let text = response.text().await?;
        Err(error_for_status(status, text))
    }

    /// `POST /api/v1/inbox/items/{itemId}/stop-manager`: stop the Manager's
    /// activity on the item for the user (`specs/REST-Service/API.md` § Stop
    /// the Manager's activity on an item). Any refusal is an error.
    pub async fn stop_inbox_item_manager(
        &self,
        item_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::InboxManagerStopped> {
        let url = self.inbox_item_url(item_id, "stop-manager")?;
        let response = self.send_authenticated(self.http_client.post(url)).await?;
        self.handle_response(response).await
    }

    /// `POST /api/v1/sessions/{id}/manager-decision`: send a Manager's
    /// decision about one of the server's sessions to that server, the
    /// session's owner (`specs/REST-Service/API.md` § Deliver a Manager
    /// decision). The owner's verdict (`200`, delivered or deferred) and its
    /// refusal (`409`, `claim_not_held` or `no_longer_waiting`) are answers;
    /// any other status, a relaying hub's `503 origin_unreachable` or
    /// `origin_no_answer` included, is an error.
    pub async fn deliver_manager_decision(
        &self,
        session_id: &str,
        delivery: &ah_rest_api_contract::ManagerDecisionDelivery,
    ) -> RestClientResult<ah_rest_api_contract::ManagerDecisionAnswer> {
        let mut url = self.base_url.join("/api/v1/sessions/")?;
        url.path_segments_mut()
            .map_err(|()| {
                RestClientError::UnexpectedResponse("the server URL cannot hold a path".to_string())
            })?
            .pop_if_empty()
            .push(session_id)
            .push("manager-decision");
        let request = self.http_client.post(url).json(delivery);
        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if status == StatusCode::CONFLICT {
            let text = response.text().await?;
            return match serde_json::from_str::<ah_rest_api_contract::ManagerDecisionRefusal>(&text)
            {
                Ok(refusal) => Ok(ah_rest_api_contract::ManagerDecisionAnswer::Refused(
                    refusal,
                )),
                Err(_) => Err(error_for_status(status, text)),
            };
        }
        let answered: ah_rest_api_contract::ManagerDecisionDeliveryResponse =
            self.handle_response(response).await?;
        Ok(ah_rest_api_contract::ManagerDecisionAnswer::Answered(
            answered,
        ))
    }

    /// The claim route of inbox item `item_id`, the id one path segment.
    fn inbox_item_claim_url(&self, item_id: &str) -> RestClientResult<Url> {
        self.inbox_item_url(item_id, "claim")
    }

    /// `/api/v1/inbox/items/{itemId}/{action}`, the item id escaped.
    fn inbox_item_url(&self, item_id: &str, action: &str) -> RestClientResult<Url> {
        let mut url = self.base_url.join("/api/v1/inbox/items/")?;
        url.path_segments_mut()
            .map_err(|()| {
                RestClientError::UnexpectedResponse("the server URL cannot hold a path".to_string())
            })?
            .pop_if_empty()
            .push(item_id)
            .push(action);
        Ok(url)
    }

    /// Stream session events via SSE
    pub async fn stream_session_events(
        &self,
        session_id: &str,
    ) -> RestClientResult<SessionEventStream> {
        SessionEventStream::connect(self, session_id).await
    }

    /// A session-event stream that resumes after the server ends it
    /// ([`SessionEventStream::follow`]), from `after` when given: the CLI's
    /// live views, which must not lose the session's events when the hub ends
    /// a stream (a `lagged` frame, a clean end).
    pub async fn follow_session_events(
        &self,
        session_id: &str,
        after: Option<usize>,
    ) -> RestClientResult<SessionEventStream> {
        SessionEventStream::follow(self, session_id, after).await
    }

    /// `GET /api/v1/sessions/{id}/context-breakdown` (LRC-AREQ4): the context
    /// breakdown of the session's last `main` request, computed on demand
    /// where its plaintext is (the answer may take seconds). `request_id` is
    /// the request the caller's figure describes (without it the holder
    /// answers for the last one); `refresh` recomputes instead of answering
    /// from the holder's cache.
    ///
    /// A refusal is a [`ContextBreakdownClientError`]: the status, the body's
    /// `code` (and the code's own fields) and `Retry-After`, which the
    /// generic [`RestClientError`] would drop.
    pub async fn get_context_breakdown(
        &self,
        session_id: &str,
        request_id: Option<&str>,
        refresh: bool,
    ) -> Result<ah_rest_api_contract::ContextBreakdown, ContextBreakdownClientError> {
        let mut url = self
            .base_url
            .join(&format!("/api/v1/sessions/{session_id}/context-breakdown"))
            .map_err(|error| ContextBreakdownClientError::transport(error.to_string()))?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(request_id) = request_id {
                query.append_pair("requestId", request_id);
            }
            if refresh {
                query.append_pair("refresh", "true");
            }
        }
        let response = self
            .send_authenticated(self.http_client.get(url))
            .await
            .map_err(|error| ContextBreakdownClientError::transport(error.to_string()))?;
        let status = response.status();
        let retry_after_secs = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok());
        let text = response
            .text()
            .await
            .map_err(|error| ContextBreakdownClientError::transport(error.to_string()))?;
        if status.is_success() {
            return serde_json::from_str(&text).map_err(|error| {
                ContextBreakdownClientError::transport(format!("the answer is malformed: {error}"))
            });
        }
        Err(ContextBreakdownClientError {
            status: Some(status.as_u16()),
            problem: serde_json::from_str(&text).ok(),
            retry_after_secs,
            transport: None,
        })
    }

    /// Stream session events via SSE after a durable event cursor.
    pub async fn stream_session_events_after(
        &self,
        session_id: &str,
        after: Option<usize>,
    ) -> RestClientResult<SessionEventStream> {
        SessionEventStream::connect_after(self, session_id, after).await
    }

    /// `GET /api/v1/sessions/{id}/events?from=<id>&kinds=<kinds>`: the
    /// session's events after the one with SSE id `from`, only the `kinds`
    /// named, each with its id ([`SessionEventStream::connect_resuming`]; a
    /// hub that predates the cursor or the filter ignores them).
    pub async fn stream_session_events_resuming(
        &self,
        session_id: &str,
        from: Option<&str>,
        kinds: &[&str],
    ) -> RestClientResult<crate::sse::IdentifiedSessionEventStream> {
        Ok(
            SessionEventStream::connect_resuming(self, session_id, from, kinds)
                .await?
                .identified(),
        )
    }

    /// Append a batch of length-prefixed AHR record frames to the
    /// upstream session recording (M10).
    pub async fn recording_append(
        &self,
        session_id: &str,
        body: &RecordingAppendRequest,
    ) -> RestClientResult<RecordingAppendResponse> {
        let url = format!("/api/v1/sessions/{}/recording/append", session_id);
        match self.recording_append_binary(&url, body, None).await {
            Err(RestClientError::ServerError { status, .. })
                if status == StatusCode::UNSUPPORTED_MEDIA_TYPE =>
            {
                self.post(&url, body).await
            }
            result => result,
        }
    }

    /// [`Self::recording_append`] carrying `headers` besides the credential:
    /// a local daemon names its device id (`X-AH-Device-Id`), the origin of
    /// the direct session it uploads (Self-Hosted-Fleet M20). Binary upload
    /// only.
    pub async fn recording_append_with_headers(
        &self,
        session_id: &str,
        body: &RecordingAppendRequest,
        headers: reqwest::header::HeaderMap,
    ) -> RestClientResult<RecordingAppendResponse> {
        let url = self.base_url.join(&format!("/api/v1/sessions/{session_id}/recording/append"))?;
        let mut request = self
            .http_client
            .post(url)
            .headers(headers)
            .header(CONTENT_TYPE, AHR_FRAMES_CONTENT_TYPE)
            .header(HEADER_LAST_EVENT_SEQ, body.last_event_seq.to_string())
            .body(body.frames.clone());
        if let Some(frame_count) = count_length_prefixed_frames(&body.frames) {
            request = request.header(HEADER_FRAME_COUNT, frame_count.to_string());
        }
        let response = self.send_authenticated(request).await?;
        self.handle_response(response).await
    }

    /// [`Self::recording_finalize`] carrying `headers` besides the credential.
    pub async fn recording_finalize_with_headers(
        &self,
        session_id: &str,
        body: &RecordingFinalizeRequest,
        headers: reqwest::header::HeaderMap,
    ) -> RestClientResult<RecordingFinalizeResponse> {
        self.request_json_with_headers(
            Method::POST,
            &format!("/api/v1/sessions/{session_id}/recording/finalize"),
            headers,
            Some(body),
        )
        .await
    }

    /// [`Self::open_event_stream`] carrying `headers` besides the credential,
    /// with `path` confined to the base URL in the same way.
    pub async fn open_event_stream_with_headers(
        &self,
        path: &str,
        headers: reqwest::header::HeaderMap,
    ) -> RestClientResult<EventStream> {
        let url = confined_url_on(&self.base_url, path)?;
        let request = self
            .http_client
            .get(url)
            .headers(headers)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        let response = self.send_authenticated(request).await?;
        if !response.status().is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(EventStream::from_response(response))
    }

    /// POST a streamed body of `content_type` to `path`, carrying `headers`
    /// besides the credential, and wait for the answer, which the server sends
    /// once the stream ends (or it stops reading it). The body cannot be
    /// replayed, so a refused credential is renewed before the request rather
    /// than after it. A non-`2xx` answer is the server's error.
    pub async fn post_byte_stream<S>(
        &self,
        path: &str,
        headers: reqwest::header::HeaderMap,
        content_type: &str,
        body: S,
    ) -> RestClientResult<StatusCode>
    where
        S: futures::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static,
    {
        self.ensure_fresh_credential().await?;
        let url = self.base_url.join(path)?;
        let request = self
            .http_client
            .post(url)
            .headers(headers)
            .header(CONTENT_TYPE, content_type)
            .body(reqwest::Body::wrap_stream(body));
        let (response, _) = self.send_with_current_credential(request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(response_to_client_error(response).await);
        }
        Ok(status)
    }

    /// Finalize the upstream session recording (M10).
    pub async fn recording_finalize(
        &self,
        session_id: &str,
        body: &RecordingFinalizeRequest,
    ) -> RestClientResult<RecordingFinalizeResponse> {
        let url = format!("/api/v1/sessions/{}/recording/finalize", session_id);
        self.post(&url, body).await
    }

    /// Register an agent-native session converted on this host as an
    /// imported session (`POST /api/v1/sessions/import`,
    /// Fleet-Session-Archive.md §3 "Registration").
    pub async fn import_session(
        &self,
        body: &SessionImportRequest,
    ) -> RestClientResult<SessionImportResponse> {
        self.post("/api/v1/sessions/import", body).await
    }

    /// Which of this host's own import keys the server holds, with its
    /// native-file values and upload state (`POST
    /// /api/v1/sessions/import/held`, Fleet-Session-Archive.md §3 "Which of
    /// a host's sessions the server holds"). Read-only; at most
    /// `SESSION_IMPORT_HELD_MAX_KEYS` keys per call.
    pub async fn session_import_held(
        &self,
        body: &ah_rest_api_contract::SessionImportHeldRequest,
    ) -> RestClientResult<ah_rest_api_contract::SessionImportHeldResponse> {
        self.post("/api/v1/sessions/import/held", body).await
    }

    /// [`Self::import_session`], keeping the hub's `Retry-After` of a
    /// refusal: the server limits registrations per host and answers
    /// `429` with it (Fleet-Session-Archive.md §3, "Request limits of the
    /// import routes").
    ///
    /// The body's `device_id` is also sent in the
    /// `SESSION_IMPORT_DEVICE_ID_HEADER` (`X-AH-Device-Id`), by which the
    /// server counts the owner credential's requests per device before it
    /// reads the body.
    pub async fn import_session_with_retry_after(
        &self,
        body: &SessionImportRequest,
    ) -> Result<SessionImportResponse, crate::herd::HubError> {
        self.post_with_retry_after("/api/v1/sessions/import", body.device_id.as_deref(), body)
            .await
    }

    /// [`Self::session_import_held`], keeping the hub's `Retry-After` of a
    /// refusal and naming the body's `device_id` in the device header (as
    /// [`Self::import_session_with_retry_after`]).
    pub async fn session_import_held_with_retry_after(
        &self,
        body: &ah_rest_api_contract::SessionImportHeldRequest,
    ) -> Result<ah_rest_api_contract::SessionImportHeldResponse, crate::herd::HubError> {
        self.post_with_retry_after(
            "/api/v1/sessions/import/held",
            body.device_id.as_deref(),
            body,
        )
        .await
    }

    /// [`Self::recording_append`] for an imported session: the request names
    /// the recording generation of the registration it uploads for
    /// ([`RECORDING_GENERATION_HEADER`]), which the server requires for an
    /// imported session and refuses with `409` when a later registration
    /// superseded it (Fleet-Session-Archive.md §3 "Recording generation").
    /// Sent in the binary frame encoding only; the server that has the import
    /// route has it.
    pub async fn imported_recording_append(
        &self,
        session_id: &str,
        body: &RecordingAppendRequest,
        recording_generation: u64,
    ) -> RestClientResult<RecordingAppendResponse> {
        let url = format!("/api/v1/sessions/{}/recording/append", session_id);
        self.recording_append_binary(&url, body, Some(recording_generation)).await
    }

    /// [`Self::recording_finalize`] for an imported session, naming its
    /// recording generation (see [`Self::imported_recording_append`]).
    pub async fn imported_recording_finalize(
        &self,
        session_id: &str,
        body: &RecordingFinalizeRequest,
        recording_generation: u64,
    ) -> RestClientResult<RecordingFinalizeResponse> {
        let url = self.base_url.join(&format!(
            "/api/v1/sessions/{}/recording/finalize",
            session_id
        ))?;
        let request = self
            .http_client
            .post(url)
            .header(
                RECORDING_GENERATION_HEADER,
                recording_generation.to_string(),
            )
            .json(body);
        let response = self.send_authenticated(request).await?;
        self.handle_response(response).await
    }

    /// Get session info (fleet and endpoints)
    pub async fn get_session_info(
        &self,
        session_id: &str,
    ) -> RestClientResult<SessionInfoResponse> {
        let url = format!("/api/v1/sessions/{}/info", session_id);
        self.get(&url).await
    }

    /// Export a session's conversation using the legacy JSON envelope.
    ///
    /// This is primarily for `format=markdown`, preserving backwards
    /// compatibility with the original endpoint behavior.
    pub async fn export_conversation(
        &self,
        session_id: &str,
        format: Option<&str>,
    ) -> RestClientResult<ConversationExportResponse> {
        let mut url = format!("/api/v1/sessions/{}/conversation", session_id);
        if let Some(format) = format {
            url.push_str("?format=");
            url.push_str(format);
        }
        self.get(&url).await
    }

    /// Export a session's conversation as a downloadable document.
    ///
    /// `html` and `pdf` use a raw response path and are not parsed as JSON.
    /// `markdown` is converted from the legacy JSON envelope into bytes.
    pub async fn export_conversation_document(
        &self,
        session_id: &str,
        format: &str,
    ) -> RestClientResult<ConversationExportDocument> {
        if format == "markdown" {
            let response = self.export_conversation(session_id, Some("markdown")).await?;
            let filename = format!("session-{}.md", sanitize_filename_component(session_id));
            return Ok(ConversationExportDocument {
                bytes: response.content.into_bytes(),
                content_type: Some("text/markdown; charset=utf-8".to_string()),
                content_disposition: None,
                filename: Some(filename),
                session_id: Some(response.session_id),
                format: Some(response.format),
            });
        }

        let url = format!(
            "/api/v1/sessions/{}/conversation?format={}",
            session_id, format
        );
        self.get_raw_export(&url).await
    }

    /// List available agents
    pub async fn list_agents(&self) -> RestClientResult<Vec<AgentCapability>> {
        #[derive(Deserialize)]
        struct AgentListResponse {
            items: Vec<AgentCapability>,
        }
        let response: AgentListResponse = self.get("/api/v1/agents").await?;
        Ok(response.items)
    }

    /// List available runtimes
    pub async fn list_runtimes(&self) -> RestClientResult<Vec<RuntimeCapability>> {
        #[derive(Deserialize)]
        struct RuntimeListResponse {
            items: Vec<RuntimeCapability>,
        }
        let response: RuntimeListResponse = self.get("/api/v1/runtimes").await?;
        Ok(response.items)
    }

    /// List executors
    pub async fn list_executors(&self) -> RestClientResult<Vec<Executor>> {
        #[derive(Deserialize)]
        struct ExecutorListResponse {
            items: Vec<Executor>,
        }
        let response: ExecutorListResponse = self.get("/api/v1/executors").await?;
        Ok(response.items)
    }

    /// `GET /api/v1/executors/{id}/features` — the features the executor
    /// advertised, as the server returns them (`{"features": [...]}`).
    pub async fn executor_features(
        &self,
        executor_id: &str,
    ) -> RestClientResult<serde_json::Value> {
        self.get(&format!("/api/v1/executors/{executor_id}/features")).await
    }

    /// The server's own executor summary, without the executors of servers
    /// it is connected to (`GET /api/v1/executors/summary?scope=local`):
    /// what a daemon adds to its own badge (DAPP-AREQ3). Asking for the local
    /// scope keeps two daemons connected to each other from asking each
    /// other in a loop.
    pub async fn get_executor_summary(
        &self,
    ) -> RestClientResult<ah_rest_api_contract::ExecutorSummaryResponse> {
        self.get("/api/v1/executors/summary?scope=local").await
    }

    /// `GET /api/v1/executors` — the full discovery envelope.
    ///
    /// Distinct from [`Self::list_executors`], which throws away everything but
    /// the items and so cannot tell an empty fleet from a forbidden one. Agentic
    /// UX M9's `ah executor list` needs the [`FleetEntitlement`] verdict, so it
    /// reads the whole response; the older accessor is kept for the callers that
    /// only ever wanted the rows.
    ///
    /// [`FleetEntitlement`]: ah_rest_api_contract::FleetEntitlement
    pub async fn list_executor_inventory(
        &self,
        page: Option<u32>,
        per_page: Option<u32>,
    ) -> RestClientResult<ah_rest_api_contract::ExecutorInventory> {
        let mut query = Vec::new();
        if let Some(page) = page {
            query.push(format!("page={page}"));
        }
        if let Some(per_page) = per_page {
            query.push(format!("perPage={per_page}"));
        }
        let path = if query.is_empty() {
            "/api/v1/executors".to_string()
        } else {
            format!("/api/v1/executors?{}", query.join("&"))
        };
        self.get(&path).await
    }

    /// List projects
    pub async fn list_projects(&self, org_id: Option<&str>) -> RestClientResult<Vec<Project>> {
        let mut url = "/api/v1/projects".to_string();
        if let Some(org_id) = org_id {
            url.push('?');
            url.push_str(&format!("tenantId={}", org_id));
        }
        self.get(&url).await
    }

    /// List repositories
    pub async fn list_repositories(
        &self,
        org_id: Option<&str>,
        project_id: Option<&str>,
    ) -> RestClientResult<Vec<ah_rest_api_contract::Repository>> {
        let mut url = "/api/v1/repositories".to_string();
        let mut params = Vec::new();

        if let Some(org_id) = org_id {
            params.push(format!("tenantId={}", org_id));
        }
        if let Some(project_id) = project_id {
            params.push(format!("projectId={}", project_id));
        }

        if !params.is_empty() {
            url.push('?');
            url.push_str(&params.join("&"));
        }

        self.get(&url).await
    }

    /// Get branches for a repository
    pub async fn get_repository_branches(
        &self,
        repository_id: &str,
    ) -> RestClientResult<Vec<BranchInfo>> {
        let url = format!("/api/v1/repositories/{}/branches", repository_id);
        let response: RepositoryBranchesResponse = self.get(&url).await?;
        Ok(response.branches)
    }

    pub async fn get_repository_files(
        &self,
        repository_id: &str,
    ) -> RestClientResult<Vec<RepositoryFile>> {
        let url = format!("/api/v1/repositories/{}/files", repository_id);
        let response: RepositoryFilesResponse = self.get(&url).await?;
        Ok(response.files)
    }

    /// Unified autocomplete for repository files, workflows, workspace terms,
    /// absolute paths, and shell commands.
    ///
    /// Calls `GET /api/v1/repositories/{id}/autocomplete` with the given query
    /// parameters. Only the types listed in `query.types` are returned; omitted
    /// types produce `None` in the response.
    pub async fn autocomplete(
        &self,
        repository_id: &str,
        query: &AutocompleteQuery,
    ) -> RestClientResult<AutocompleteResponse> {
        let mut url = self.base_url.join(&format!(
            "/api/v1/repositories/{}/autocomplete",
            repository_id
        ))?;

        let query_params = self.build_query_params(query);
        if !query_params.is_empty() {
            url.set_query(Some(&query_params));
        }

        self.get(url.as_ref()).await
    }

    /// List the workspaces of the caller's team (`GET /api/v1/workspaces`).
    pub async fn list_workspaces(&self) -> RestClientResult<Vec<Workspace>> {
        self.get("/api/v1/workspaces").await
    }

    /// Read one workspace by its `ws_<ULID>` identity.
    pub async fn get_workspace(&self, workspace_id: &str) -> RestClientResult<Workspace> {
        self.get(&format!("/api/v1/workspaces/{workspace_id}")).await
    }

    /// Create an unenrolled workspace owned by the caller's team.
    pub async fn create_workspace(
        &self,
        request: &ah_rest_api_contract::CreateWorkspaceRequest,
    ) -> RestClientResult<Workspace> {
        self.post("/api/v1/workspaces", request).await
    }

    /// Enroll workspace `workspace_id` for the caller's team, registering the
    /// identity when the catalog does not have it.
    pub async fn enroll_workspace(
        &self,
        workspace_id: &str,
        request: &ah_rest_api_contract::EnrollWorkspaceRequest,
    ) -> RestClientResult<Workspace> {
        self.put(
            &format!("/api/v1/workspaces/{workspace_id}/enrollment"),
            request,
        )
        .await
    }

    /// Revoke the enrollment of workspace `workspace_id`.
    pub async fn unenroll_workspace(&self, workspace_id: &str) -> RestClientResult<Workspace> {
        self.delete(&format!("/api/v1/workspaces/{workspace_id}/enrollment")).await
    }

    /// Delete workspace `workspace_id` from the catalog; answers the workspace
    /// as it was. The tasks and sessions that referenced it remain.
    pub async fn delete_workspace(&self, workspace_id: &str) -> RestClientResult<Workspace> {
        self.delete(&format!("/api/v1/workspaces/{workspace_id}")).await
    }

    /// Read workspace `workspace_id` and its DB workspace configuration layer.
    pub async fn get_workspace_configuration(
        &self,
        workspace_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::WorkspaceConfiguration> {
        self.get(&format!("/api/v1/workspaces/{workspace_id}/configuration")).await
    }

    /// The named starting-point definitions of workspace `workspace_id`
    /// (`GET /api/v1/workspaces/{id}/starting-points`).
    pub async fn list_named_starting_points(
        &self,
        workspace_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::NamedStartingPointList> {
        self.get(&format!(
            "/api/v1/workspaces/{workspace_id}/starting-points"
        ))
        .await
    }

    /// One named starting-point definition of workspace `workspace_id`.
    pub async fn get_named_starting_point(
        &self,
        workspace_id: &str,
        name: &str,
    ) -> RestClientResult<ah_rest_api_contract::NamedStartingPoint> {
        self.get(&format!(
            "/api/v1/workspaces/{workspace_id}/starting-points/{name}"
        ))
        .await
    }

    /// Resolve a named starting point of workspace `workspace_id` to its
    /// descriptor (`GET .../starting-points/{name}/resolution`). Pure: the
    /// server plans from a recorded snapshot and never fetches.
    pub async fn resolve_named_starting_point(
        &self,
        workspace_id: &str,
        name: &str,
    ) -> RestClientResult<ah_rest_api_contract::NamedStartingPointResolution> {
        self.get(&format!(
            "/api/v1/workspaces/{workspace_id}/starting-points/{name}/resolution"
        ))
        .await
    }

    /// Read the Org-Chart & Heartbeat projection of workspace `workspace_id`
    /// (`GET /api/v1/workspaces/{id}/org-chart`).
    pub async fn get_workspace_org_chart(
        &self,
        workspace_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::org::WorkspaceOrgChartResponse> {
        self.get(&format!("/api/v1/workspaces/{workspace_id}/org-chart")).await
    }

    /// Preview a launch's execution contract
    /// (`POST /api/v1/execution-profiles/preview`). Pure: the server clones,
    /// runs, releases and creates nothing.
    pub async fn preview_execution_profile(
        &self,
        request: &ah_rest_api_contract::ExecutionProfilePreviewRequest,
    ) -> RestClientResult<ah_rest_api_contract::ExecutionProfilePreview> {
        self.post("/api/v1/execution-profiles/preview", request).await
    }

    /// Publish profile `name` as an immutable revision of the caller's team.
    pub async fn publish_execution_profile(
        &self,
        name: &str,
        request: &ah_rest_api_contract::PublishExecutionProfileRequest,
    ) -> RestClientResult<ah_rest_api_contract::ExecutionProfileRevision> {
        self.post(
            &format!(
                "/api/v1/execution-profiles/{}/publish",
                encode_path_segment(name)
            ),
            request,
        )
        .await
    }

    /// Read a published execution profile revision of the caller's team.
    pub async fn get_execution_profile_revision(
        &self,
        revision: &str,
    ) -> RestClientResult<ah_rest_api_contract::ExecutionProfileRevision> {
        self.get(&format!(
            "/api/v1/execution-profile-revisions/{}",
            encode_path_segment(revision)
        ))
        .await
    }

    /// The execution contract task `task_id` was admitted under.
    pub async fn get_task_execution_contract(
        &self,
        task_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::ExecutionContractRecord> {
        self.get(&format!(
            "/api/v1/tasks/{}/execution-contract",
            encode_path_segment(task_id)
        ))
        .await
    }

    /// The execution contract session `session_id` launches under: its own
    /// (a sub-session's, an operation's), else its task's.
    pub async fn get_session_execution_contract(
        &self,
        session_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::ExecutionContractRecord> {
        self.get(&format!(
            "/api/v1/sessions/{}/execution-contract",
            encode_path_segment(session_id)
        ))
        .await
    }

    /// The budget ledger of `binding` (`schedule:<id>`,
    /// `conversation:<channel-id>`): its ceiling, what its tasks spent (child
    /// sessions included) and its unfinished obligations.
    pub async fn get_binding_budget(
        &self,
        binding: &str,
    ) -> RestClientResult<ah_rest_api_contract::BindingLedger> {
        self.get(&format!(
            "/api/v1/binding-budgets/{}",
            encode_path_segment(binding)
        ))
        .await
    }

    /// Set (or top up) `binding`'s lifetime spend ceiling; the ledger under
    /// it.
    pub async fn put_binding_budget(
        &self,
        binding: &str,
        budget: &ah_rest_api_contract::PutBindingBudgetRequest,
    ) -> RestClientResult<ah_rest_api_contract::BindingLedger> {
        self.put(
            &format!("/api/v1/binding-budgets/{}", encode_path_segment(binding)),
            budget,
        )
        .await
    }

    /// The organization's conversation dispatches, optionally in one
    /// `state`, oldest first.
    pub async fn list_conversation_dispatches(
        &self,
        state: Option<ah_rest_api_contract::ConversationDispatchState>,
    ) -> RestClientResult<ah_rest_api_contract::ConversationDispatchList> {
        let query = state.map(|state| format!("?state={}", state.as_str())).unwrap_or_default();
        self.get(&format!("/api/v1/conversation-dispatches{query}")).await
    }

    /// Approve (`true`) or reject a draft conversation reply.
    pub async fn decide_conversation_dispatch(
        &self,
        dispatch_id: &str,
        approve: bool,
    ) -> RestClientResult<ah_rest_api_contract::ConversationDispatch> {
        let decision = if approve { "approve" } else { "reject" };
        self.post(
            &format!(
                "/api/v1/conversation-dispatches/{}/{decision}",
                encode_path_segment(dispatch_id)
            ),
            &serde_json::json!({}),
        )
        .await
    }

    /// Read the database configuration session `session_id` resolves.
    pub async fn get_session_configuration(
        &self,
        session_id: &str,
    ) -> RestClientResult<ah_rest_api_contract::SessionConfiguration> {
        self.get(&format!("/api/v1/sessions/{session_id}/configuration")).await
    }

    /// Save a draft task
    pub async fn save_draft_task(
        &self,
        draft_id: &str,
        description: &str,
        repository: &str,
        branch: &str,
        models: &[ah_domain_types::AgentChoice],
    ) -> RestClientResult<()> {
        // Use selected agents directly
        if models.is_empty() {
            return Err(RestClientError::UnexpectedResponse(
                "No model selected".to_string(),
            ));
        }

        let agents = models.to_vec();

        // Create repo config
        let repo = RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(repository).map_err(|e| {
                RestClientError::UnexpectedResponse(format!("Invalid repository URL: {}", e))
            })?),
            branch: Some(branch.to_string()),
            commit: None,
        };

        // Create the draft request
        let draft_request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: description.to_string(),
            repo,
            agents,
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: None,
            working_copy_mode: None,
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: ah_rest_api_contract::OutputConfig::default(),
            task_executor: None, // Uses default (native for API)
            extensions: None,
            manager: None,
            labels: std::collections::HashMap::new(),
            webhooks: vec![],
            fleet: None, // No fleet configuration for drafts
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: None,
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };

        // If draft_id is "draft-123" (placeholder), this is a new draft, so POST to create
        // Otherwise, it's an update, so PUT to the specific draft ID
        if draft_id == "draft-123" || draft_id.is_empty() {
            // Create new draft
            let _: serde_json::Value = self.post("/api/v1/drafts", &draft_request).await?;
        } else {
            // Update existing draft
            let url = format!("/api/v1/drafts/{}", draft_id);
            let _: serde_json::Value = self.put(&url, &draft_request).await?;
        }

        Ok(())
    }

    // Private helper methods

    async fn get<T: DeserializeOwned>(&self, path: &str) -> RestClientResult<T> {
        self.request(Method::GET, path, None::<&()>).await
    }

    async fn post<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> RestClientResult<T> {
        self.request(Method::POST, path, Some(body)).await
    }

    /// [`Self::post`] of an import route, naming `device_id` (when there is
    /// one) in `SESSION_IMPORT_DEVICE_ID_HEADER`, and keeping the
    /// `Retry-After` of a refusal ([`crate::herd::retry_after_header`]),
    /// which the generic error drops.
    async fn post_with_retry_after<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        device_id: Option<&str>,
        body: &B,
    ) -> Result<T, crate::herd::HubError> {
        let unhinted = |error: RestClientError| crate::herd::HubError {
            error,
            retry_after: None,
        };
        let url = self.base_url.join(path).map_err(|error| unhinted(error.into()))?;
        let mut request = self.http_client.post(url).json(body);
        if let Some(device_id) = device_id.map(str::trim).filter(|id| !id.is_empty()) {
            request = request.header(
                ah_rest_api_contract::SESSION_IMPORT_DEVICE_ID_HEADER,
                device_id,
            );
        }
        let response = self.send_authenticated(request).await.map_err(unhinted)?;
        let retry_after = if response.status().is_success() {
            None
        } else {
            crate::herd::retry_after_header(response.headers())
        };
        self.handle_response(response)
            .await
            .map_err(|error| crate::herd::HubError { error, retry_after })
    }

    async fn put<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> RestClientResult<T> {
        self.request(Method::PUT, path, Some(body)).await
    }

    async fn post_empty(&self, path: &str) -> RestClientResult<()> {
        self.request(Method::POST, path, Some(&())).await
    }

    async fn patch<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> RestClientResult<T> {
        self.request(Method::PATCH, path, Some(body)).await
    }

    async fn delete<T: DeserializeOwned>(&self, path: &str) -> RestClientResult<T> {
        self.request(Method::DELETE, path, None::<&()>).await
    }

    async fn get_raw_export(&self, path: &str) -> RestClientResult<ConversationExportDocument> {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            self.base_url.join(path)?.to_string()
        };

        let response = self.send_authenticated(self.http_client.get(&url)).await?;
        let status = response.status();

        if !status.is_success() {
            return self.handle_raw_error(status, response).await;
        }

        let headers = response.headers().clone();
        let bytes = response.bytes().await?.to_vec();
        let content_disposition = header_to_string(&headers, CONTENT_DISPOSITION.as_str());

        Ok(ConversationExportDocument {
            bytes,
            content_type: header_to_string(&headers, CONTENT_TYPE.as_str()),
            filename: content_disposition.as_deref().and_then(filename_from_content_disposition),
            content_disposition,
            session_id: header_to_string(&headers, HEADER_AH_SESSION_ID),
            format: header_to_string(&headers, HEADER_AH_EXPORT_FORMAT),
        })
    }

    async fn handle_raw_error(
        &self,
        status: StatusCode,
        response: Response,
    ) -> RestClientResult<ConversationExportDocument> {
        let text = response.text().await?;
        Err(error_for_status(status, text))
    }

    async fn recording_append_binary(
        &self,
        path: &str,
        body: &RecordingAppendRequest,
        recording_generation: Option<u64>,
    ) -> RestClientResult<RecordingAppendResponse> {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            self.base_url.join(path)?.to_string()
        };

        let mut request = self
            .http_client
            .post(&url)
            .header(CONTENT_TYPE, AHR_FRAMES_CONTENT_TYPE)
            .header(HEADER_LAST_EVENT_SEQ, body.last_event_seq.to_string())
            .body(body.frames.clone());
        if let Some(frame_count) = count_length_prefixed_frames(&body.frames) {
            request = request.header(HEADER_FRAME_COUNT, frame_count.to_string());
        }
        if let Some(generation) = recording_generation {
            request = request.header(RECORDING_GENERATION_HEADER, generation.to_string());
        }
        // The uploader's credential is renewed the same way as every other
        // request's: once, then the server's answer stands.
        let response = self.send_authenticated(request).await?;
        if response.status() == StatusCode::UNSUPPORTED_MEDIA_TYPE {
            let detail = response
                .text()
                .await
                .unwrap_or_else(|_| "binary upload unsupported".to_string());
            return Err(RestClientError::ServerError {
                status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
                details: Box::new(ProblemDetails {
                    problem_type: "unsupported-media-type".to_string(),
                    title: "Unsupported Media Type".to_string(),
                    status: Some(StatusCode::UNSUPPORTED_MEDIA_TYPE.as_u16()),
                    detail,
                    errors: Default::default(),
                }),
            });
        }
        self.handle_response(response).await
    }

    async fn request<T: DeserializeOwned, B: serde::Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> RestClientResult<T> {
        let url = if path.starts_with("http") {
            path.to_string()
        } else {
            self.base_url.join(path)?.to_string()
        };

        let mut request = self.http_client.request(method, &url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = self.send_authenticated(request).await?;
        self.handle_response(response).await
    }

    fn agentharborfs_manifest_url(
        &self,
        path: &str,
        query: Option<&AgentHarborFsManifestQuery>,
    ) -> RestClientResult<Url> {
        let mut url = self.base_url.join(path)?;
        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }
        Ok(url)
    }

    fn agentharborfs_ahr_url(
        &self,
        path: &str,
        query: Option<&AgentHarborFsAhrExportQuery>,
    ) -> RestClientResult<Url> {
        let mut url = self.base_url.join(path)?;
        if let Some(query) = query {
            let query_params = self.build_query_params(query);
            if !query_params.is_empty() {
                url.set_query(Some(&query_params));
            }
        }
        Ok(url)
    }

    async fn get_agentharborfs_manifest(
        &self,
        url: &str,
    ) -> RestClientResult<AgentHarborFsManifestDocument> {
        let request = self.http_client.get(url);

        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(response_to_client_error(response).await);
        }

        let headers = response.headers().clone();
        let manifest = response.json::<AgentHarborFsManifestResponse>().await?;
        Ok(AgentHarborFsManifestDocument {
            manifest,
            etag: header_to_string(&headers, ETAG.as_str()),
        })
    }

    async fn get_agentharborfs_ahr(&self, url: &str) -> RestClientResult<AgentHarborFsAhrDocument> {
        let request = self.http_client.get(url).header("Accept", AHR_CONTENT_TYPE);

        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(response_to_client_error(response).await);
        }

        let headers = response.headers().clone();
        let bytes = response.bytes().await?.to_vec();
        Ok(AgentHarborFsAhrDocument {
            bytes,
            status,
            content_type: header_to_string(&headers, CONTENT_TYPE.as_str()),
            content_length: header_to_string(&headers, CONTENT_LENGTH.as_str())
                .and_then(|value| value.parse().ok()),
            etag: header_to_string(&headers, ETAG.as_str()),
            source_kind: header_to_string(&headers, "X-AH-AgentHarborFS-Source-Kind"),
            source_id: header_to_string(&headers, "X-AH-AgentHarborFS-Source-Id"),
            snapshot_id: header_to_string(&headers, "X-AH-AgentHarborFS-Snapshot-Id"),
            manifest_hash: header_to_string(&headers, "X-AH-AgentHarborFS-Manifest-Hash"),
            include_snapshot: header_to_string(&headers, "X-AH-AgentHarborFS-Include-Snapshot"),
            carried_blobs: header_to_string(&headers, "X-AH-AgentHarborFS-Carried-Blobs")
                .and_then(|value| value.parse().ok()),
            carried_bytes: header_to_string(&headers, "X-AH-AgentHarborFS-Carried-Bytes")
                .and_then(|value| value.parse().ok()),
        })
    }

    async fn handle_response<T: DeserializeOwned>(
        &self,
        response: Response,
    ) -> RestClientResult<T> {
        let status = response.status();

        if status.is_success() {
            let text = response.text().await?;
            if text.trim().is_empty() {
                serde_json::from_value(serde_json::Value::Null).map_err(RestClientError::from)
            } else {
                serde_json::from_str(&text).map_err(RestClientError::from)
            }
        } else {
            let text = response.text().await?;
            Err(error_for_status(status, text))
        }
    }

    /// `params` as a query string, each value form-encoded
    /// (<https://url.spec.whatwg.org/#urlencoded-serializing>), so a value
    /// holding `&`, `#`, `+` or a space (a handle filter, a status with
    /// spaces) reaches the server as one value.
    fn build_query_params<T: serde::Serialize>(&self, params: &T) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(params) {
            for (key, val) in map {
                if !val.is_null() {
                    let val_str = match val {
                        serde_json::Value::String(s) => s,
                        serde_json::Value::Number(n) => n.to_string(),
                        serde_json::Value::Bool(b) => b.to_string(),
                        _ => val.to_string().trim_matches('"').to_string(),
                    };
                    query.append_pair(&key, &val_str);
                }
            }
        }
        query.finish()
    }
}

/// What the server's resolver answered for a session reference
/// ([`RestClient::resolve_session_reference`]).
#[derive(Debug, Clone)]
pub enum SessionResolution {
    /// The one session it names, as `GET /api/v1/sessions/{id}` shows it.
    Found(Box<ah_rest_api_contract::ResolvedSession>),
    /// It names several sessions (`409`): each candidate's id and handle.
    Ambiguous(Vec<ah_rest_api_contract::SessionReferenceCandidate>),
    /// It names no session the caller may address (`404`).
    NotFound,
    /// A `responsibility:<label>` that names no one session
    /// (`specs/Session-Handles.md` SH-AREQ9): bound to nothing, found in
    /// several sources, bound to a handle no live session holds, or naming
    /// only a person. The refusal says which.
    ResponsibilityRefused(Box<ah_rest_api_contract::ResponsibilityRefusal>),
}

/// Why [`RestClient::get_context_breakdown`] failed: the server refused (its
/// status, and the body's `code` and the code's own fields when the body is a
/// context-breakdown problem), or the request did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBreakdownClientError {
    /// The HTTP status; `None` when the request never completed.
    pub status: Option<u16>,
    /// The body's `code`, `reason` and `latestRequestId`.
    pub problem: Option<ah_rest_api_contract::ContextBreakdownProblem>,
    /// The `Retry-After` of a `429`, seconds.
    pub retry_after_secs: Option<u64>,
    /// What went wrong when there was no answer to read.
    pub transport: Option<String>,
}

impl ContextBreakdownClientError {
    fn transport(detail: String) -> Self {
        Self {
            status: None,
            problem: None,
            retry_after_secs: None,
            transport: Some(detail),
        }
    }
}

impl std::fmt::Display for ContextBreakdownClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.problem, self.status, &self.transport) {
            (Some(problem), _, _) => {
                write!(f, "context breakdown refused: {}", problem.code.as_str())
            }
            (None, Some(status), _) => write!(f, "context breakdown refused (HTTP {status})"),
            (None, None, Some(detail)) => write!(f, "context breakdown request failed: {detail}"),
            (None, None, None) => f.write_str("context breakdown request failed"),
        }
    }
}

impl std::error::Error for ContextBreakdownClientError {}

/// Why [`RestClient::post_account_switch`] failed: the server refused (its
/// status, the `409` reason and the body's `error` code when it carries them),
/// or the request did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSwitchClientError {
    /// The HTTP status; `None` when the request never completed.
    pub status: Option<u16>,
    /// The `409` body's `reason`.
    pub reason: Option<ah_rest_api_contract::AccountSwitchRefusalReason>,
    /// The `400`, `503`, `504` and `429` bodies' `error` code
    /// (`unknown_strategy`, `target_and_strategy`, `holder_unreachable`,
    /// `holder_timeout`, ...).
    pub code: Option<String>,
    /// What went wrong when there was no answer to read.
    pub transport: Option<String>,
}

impl AccountSwitchClientError {
    fn transport(detail: String) -> Self {
        Self {
            status: None,
            reason: None,
            code: None,
            transport: Some(detail),
        }
    }
}

impl std::fmt::Display for AccountSwitchClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.reason, &self.code, self.status, &self.transport) {
            (Some(reason), _, _, _) => write!(f, "account switch refused: {}", reason.as_str()),
            (None, Some(code), _, _) => write!(f, "account switch refused: {code}"),
            (None, None, Some(status), _) => write!(f, "account switch refused (HTTP {status})"),
            (None, None, None, Some(detail)) => {
                write!(f, "account switch request failed: {detail}")
            }
            (None, None, None, None) => f.write_str("account switch request failed"),
        }
    }
}

impl std::error::Error for AccountSwitchClientError {}

fn header_to_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(ToOwned::to_owned)
}

/// The longest non-problem error body kept as a synthesized problem's
/// `detail`; an HTML error page from a proxy can be large.
const MAX_SYNTHESIZED_DETAIL_BYTES: usize = 2048;

/// The error for a non-success response with body `text`.
///
/// A problem document (RFC 9457, <https://www.rfc-editor.org/rfc/rfc9457>)
/// becomes [`RestClientError::ServerError`] as is. Any other body (the auth
/// middleware's `{"error":"unauthorized",…}`, a proxy's HTML page, an empty
/// body) still becomes a `ServerError` carrying the real status, with the
/// RFC's default `about:blank` problem whose title is the status phrase
/// (RFC 9457 §4.2.1) and whose detail is the body.
///
/// It used to become [`RestClientError::UnexpectedResponse`], which drops the
/// status. A caller that decides by status then could not tell a refusal from
/// a transport hiccup: the AHR uploader retried a `401` forever as transient,
/// which held a placed session's result past its dispatch window and ended a
/// session that had run successfully as `failed` (Self-Hosted-Fleet M4).
fn error_for_status(status: StatusCode, text: String) -> RestClientError {
    let details = serde_json::from_str::<ProblemDetails>(&text).unwrap_or_else(|_| {
        let mut detail = text.trim().to_string();
        if detail.len() > MAX_SYNTHESIZED_DETAIL_BYTES {
            let mut end = MAX_SYNTHESIZED_DETAIL_BYTES;
            while !detail.is_char_boundary(end) {
                end -= 1;
            }
            detail.truncate(end);
            detail.push('…');
        }
        ProblemDetails {
            problem_type: "about:blank".to_string(),
            title: status.canonical_reason().unwrap_or("HTTP error").to_string(),
            status: Some(status.as_u16()),
            detail,
            errors: Default::default(),
        }
    });
    RestClientError::ServerError {
        status,
        details: Box::new(details),
    }
}

async fn response_to_client_error(response: Response) -> RestClientError {
    let status = response.status();
    match response.text().await {
        Ok(text) => error_for_status(status, text),
        Err(err) => RestClientError::Http(err),
    }
}

fn filename_from_content_disposition(value: &str) -> Option<String> {
    value
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("filename="))
        .map(|filename| filename.trim_matches('"').to_string())
        .filter(|filename| !filename.is_empty())
}

fn sanitize_filename_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

fn append_session_file_query(url: &mut Url, query: Option<&SessionFileQuery>) {
    if let Some(query) = query {
        if let Some(snapshot_id) = query.snapshot_id.as_deref() {
            url.query_pairs_mut().append_pair("snapshotId", snapshot_id);
        }
    }
}

/// Percent-encode one path segment (RFC 3986 unreserved characters pass
/// through; everything else, including `/`, is escaped), so an identifier can
/// never address a different route.
fn encode_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(*byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// `path`, a file path under a route's file root (`.../diff/`, a branch's
/// `.../files/`, ...), encoded for that route: every byte outside the RFC 3986
/// unreserved set except `/` becomes `%XX`, so a nested path such as
/// `src/main.rs` keeps its directories. A path holding a dot segment (`..`,
/// `.`, or a percent-encoded spelling of either) is refused before anything
/// is sent, by the rule of [`confined_url_on`]: `Url::join` would resolve it
/// and move the credentialed request off its file route onto another route
/// of the same server (issue 2026-11-01, a routed session read amplifies into
/// credentialed upstream requests, § 2).
fn encode_file_path(path: &str) -> RestClientResult<String> {
    if holds_dot_segment(path) {
        return Err(RestClientError::UnexpectedResponse(
            "the file path holds a dot segment".to_string(),
        ));
    }
    let mut encoded = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                encoded.push(*byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    Ok(encoded)
}

/// Whether `path` holds a dot segment (`..`, `.`, or a percent-encoded
/// spelling such as `%2e%2e` or `.%2E`, which the URL standard resolves
/// exactly like `..` and `.`), splitting on `/` and on `\`, which a special
/// URL's parser also treats as a separator
/// (<https://url.spec.whatwg.org/#double-dot-path-segment>).
fn holds_dot_segment(path: &str) -> bool {
    path.split(['/', '\\']).any(|segment| {
        let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
        decoded == "." || decoded == ".."
    })
}

fn count_length_prefixed_frames(buf: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    let mut count = 0usize;
    while i < buf.len() {
        if i + 4 > buf.len() {
            return None;
        }
        let len = u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as usize;
        i += 4;
        if i + len > buf.len() {
            return None;
        }
        i += len;
        count += 1;
    }
    Some(count)
}

/// `path` resolved against `base_url` (a client's base URL or one of its
/// alternates), refused unless the result stays
/// on the base URL's origin **and under its path**. A dot segment (`..`,
/// `.`, and their percent-encoded spellings `%2e%2e`, `.%2E`, …, which the
/// URL standard resolves exactly like `..` and `.`) is refused outright:
/// it would move a request built from a value such as an account id onto
/// another route of the same server
/// (<https://url.spec.whatwg.org/#double-dot-path-segment>).
fn confined_url_on(base_url: &Url, path: &str) -> RestClientResult<Url> {
    let refuse = |why: &str| Err(RestClientError::UnexpectedResponse(why.to_string()));
    let path_part = path.split(['?', '#']).next().unwrap_or_default();
    if holds_dot_segment(path_part) {
        return refuse("the request path holds a dot segment");
    }
    let url = base_url.join(path)?;
    if url.origin() != base_url.origin() {
        return refuse("the request path names another server");
    }
    // The base's directory: everything up to its last `/`, which is what
    // a relative path resolves under.
    let base_path = base_url.path();
    let base_dir = &base_path[..base_path.rfind('/').map_or(0, |at| at + 1)];
    if !url.path().starts_with(base_dir) {
        return refuse("the request path leaves the base URL");
    }
    Ok(url)
}

/// Percent-encode one URL path segment or query value: every byte outside the
/// RFC 3986 unreserved set becomes `%XX`, so an id or filter cannot add path
/// segments or query parameters.
fn path_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// How close to its expiry a bearer JWT is renewed before it is presented
/// ([`RestClient::ensure_fresh_credential`]): long enough for a request sent
/// now to reach the server before the token runs out.
const JWT_EXPIRY_MARGIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether `method` is a bearer JWT whose `exp` claim (RFC 7519 §4.1.4,
/// seconds since the epoch) is within `margin` of now or past. Only the
/// claims are read, never verified: the server verifies the token, and this
/// only decides to renew it early. A token that is not a JWT, or names no
/// `exp`, is `false` (it is renewed after a `401`, as before).
fn bearer_jwt_expires_within(method: &AuthMethod, margin: std::time::Duration) -> bool {
    use base64::Engine as _;
    let AuthMethod::Bearer(token) = method else {
        return false;
    };
    let mut parts = token.split('.');
    let (Some(_header), Some(claims), Some(_signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let Ok(claims) =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims.trim_end_matches('='))
    else {
        return false;
    };
    let Some(exp) = serde_json::from_slice::<serde_json::Value>(&claims)
        .ok()
        .and_then(|claims| claims.get("exp").and_then(serde_json::Value::as_f64))
    else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64());
    exp <= now + margin.as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::ProblemDetails;
    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path as AxumPath, State},
        http::{
            HeaderMap, HeaderValue, StatusCode as AxumStatusCode,
            header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE},
        },
        response::IntoResponse,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};

    /// Verifies that RestClient can be created from a URL string and properly normalizes
    /// the base URL with a trailing slash.
    #[tokio::test]
    async fn test_client_creation() {
        let base_url = "http://localhost:3001";
        let auth = AuthConfig::default();
        let client = RestClient::from_url(base_url, auth).unwrap();

        assert_eq!(client.base_url().to_string(), format!("{}/", base_url));
    }

    /// `get_response` never leaves the base URL's origin (milestone AL40):
    /// an absolute or scheme-relative path is refused before anything is
    /// sent, so the client's credential cannot be presented elsewhere.
    #[tokio::test]
    async fn get_response_stays_on_the_base_origin() {
        let client =
            RestClient::from_url("http://127.0.0.1:9", AuthConfig::with_api_key("k")).unwrap();
        for path in [
            "http://other.invalid/api",
            "//other.invalid/api",
            "https://127.0.0.1:9/a",
        ] {
            let error = client.get_response(path, "application/json").await.expect_err(path);
            assert!(
                matches!(error, RestClientError::UnexpectedResponse(_)),
                "{path}: {error}"
            );
        }
    }

    /// `get_response` never leaves the base URL's path either (milestone
    /// AL40): a dot segment, literal or percent-encoded (which the URL
    /// standard resolves as `..`), or an absolute path above a base with a
    /// path prefix, is refused before anything is sent; a path under the base
    /// resolves there.
    #[test]
    fn get_response_stays_under_the_base_path() {
        let client =
            RestClient::from_url("http://127.0.0.1:9/hub/", AuthConfig::with_api_key("k")).unwrap();
        for path in [
            "api/v1/account-limits/%2E%2E",
            "api/v1/account-limits/%2e%2E/history?window_kind=rolling_5h",
            "api/v1/account-limits/.%2e/history",
            "api/v1/account-limits/%2e",
            "api/v1/account-limits/../../admin",
            "api/v1/account-limits/./x",
            "api/v1\\..\\x",
            "/api/v1/account-limits",
        ] {
            let error = client.confined_url(path).expect_err(path);
            assert!(
                matches!(error, RestClientError::UnexpectedResponse(_)),
                "{path}: {error}"
            );
        }
        let url = client
            .confined_url("api/v1/account-limits/claude%3Awork-a%2E%2E?provider=..")
            .expect("a path under the base");
        assert_eq!(
            url.as_str(),
            "http://127.0.0.1:9/hub/api/v1/account-limits/claude%3Awork-a%2E%2E?provider=.."
        );
    }

    /// A client's alternate addresses (a catalog entry's `fallback_urls`,
    /// Self-Hosted-Fleet.md §3.10, milestone AL49) must share its scheme,
    /// port and path; the refusal names no address.
    #[test]
    fn alternate_bases_share_the_scheme_port_and_path() {
        let base = || {
            RestClient::from_url("http://127.0.0.1:9/hub/", AuthConfig::with_api_key("k")).unwrap()
        };
        for other in [
            "https://127.0.0.2:9/hub/",
            "http://127.0.0.2:10/hub/",
            "http://127.0.0.2:9/other/",
            "http://127.0.0.2:9/",
            "not a url",
        ] {
            let error =
                base().with_alternate_bases(&[other.to_string()]).expect_err(other).to_string();
            assert!(!error.contains("127.0.0.2"), "{error}");
        }
        let client = base()
            .with_alternate_bases(&["http://127.0.0.2:9/hub".to_string()])
            .expect("the same scheme, port and path");
        assert_eq!(
            client.addresses(),
            ["http://127.0.0.1:9/hub/", "http://127.0.0.2:9/hub/"]
        );
    }

    /// Origin confinement by set (milestone AL49): a request through
    /// `get_response_via` or `send_with_headers_via` goes only to one of the
    /// client's addresses, and its path is confined at that address as
    /// `get_response` confines it at the base. A request naming another
    /// origin is refused before anything is sent: a real listener at that
    /// origin sees no connection.
    #[tokio::test]
    async fn requests_via_an_address_stay_within_the_entrys_origins() {
        // A loopback origin outside the set, on a port of its own, whose
        // listener counts what reaches it.
        //
        // 127.0.0.1, not 127.0.0.3: an origin is scheme, host *and* port, and
        // the set here is 127.0.0.1:9 and 127.0.0.2:9, so an ephemeral port on
        // 127.0.0.1 is outside it just as surely as another host would be --
        // and it binds everywhere. Linux puts the whole of 127.0.0.0/8 on the
        // loopback interface, so 127.0.0.3 binds there; macOS configures only
        // 127.0.0.1 and needs `ifconfig lo0 alias` for the rest, so this test
        // failed on every aarch64-darwin run with
        // `bind: Os { code: 49, kind: AddrNotAvailable }`. The addresses in
        // the set above are never bound -- port 9 is discard, they are only
        // origin strings -- so this listener was the only part that needed a
        // real address.
        let outside = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let outside_url = format!("http://{}/hub/", outside.local_addr().unwrap());
        let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&reached);
        let accepting = tokio::spawn(async move {
            while let Ok((_socket, _)) = outside.accept().await {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let client = RestClient::from_url("http://127.0.0.1:9/hub/", AuthConfig::with_api_key("k"))
            .unwrap()
            .with_alternate_bases(&["http://127.0.0.2:9/hub/".to_string()])
            .unwrap();
        let refused = client
            .get_response_via(&outside_url, "api/v1/account-limits", "application/json")
            .await
            .expect_err("an origin outside the set");
        assert!(
            matches!(refused, RestClientError::UnexpectedResponse(_)),
            "{refused}"
        );
        let refused = client
            .send_with_headers_via::<()>(
                &outside_url,
                Method::GET,
                "/api/v1/account-limits",
                reqwest::header::HeaderMap::new(),
                None,
            )
            .await
            .expect_err("an origin outside the set");
        assert!(
            matches!(refused, RestClientError::UnexpectedResponse(_)),
            "{refused}"
        );
        // An address of the set with a path naming another server, or a dot
        // segment: refused there too.
        let refused = client
            .send_with_headers_via::<()>(
                "http://127.0.0.2:9/hub/",
                Method::GET,
                &format!("{outside_url}api"),
                reqwest::header::HeaderMap::new(),
                None,
            )
            .await
            .expect_err("a path naming another server");
        assert!(
            matches!(refused, RestClientError::UnexpectedResponse(_)),
            "{refused}"
        );
        let refused = client
            .get_response_via(
                "http://127.0.0.2:9/hub/",
                "api/v1/account-limits/%2E%2E",
                "application/json",
            )
            .await
            .expect_err("a dot segment at an alternate");
        assert!(
            matches!(refused, RestClientError::UnexpectedResponse(_)),
            "{refused}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            reached.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nothing reached the origin outside the set"
        );
        accepting.abort();
    }

    /// Verifies that FilterQuery structs are correctly serialized into URL query parameters,
    /// including only non-null fields.
    #[test]
    fn test_query_params_building() {
        let client = RestClient::from_url("http://localhost:3001", AuthConfig::default()).unwrap();

        let filters = FilterQuery {
            status: Some("running".to_string()),
            agent: Some("claude-code".to_string()),
            page: Some(2),
            per_page: Some(25),
            handle: Some("host-a:term@mgr".to_string()),
            manager: Some("a&b c".to_string()),
            parent_session_id: Some("s-1".to_string()),
            ..FilterQuery::default()
        };

        let params = client.build_query_params(&filters);
        assert!(params.contains("status=running"));
        assert!(params.contains("agent=claude-code"));
        assert!(params.contains("page=2"));
        assert!(params.contains("perPage=25"));
        assert!(params.contains("parentSessionId=s-1"), "{params}");
        let decoded: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(params.as_bytes()).into_owned().collect();
        assert_eq!(
            decoded.get("handle").map(String::as_str),
            Some("host-a:term@mgr")
        );
        assert_eq!(decoded.get("manager").map(String::as_str), Some("a&b c"));
    }

    #[derive(Clone, Debug)]
    struct CapturedAppendRequest {
        content_type: Option<String>,
        last_event_seq: Option<String>,
        frame_count: Option<String>,
        body: Vec<u8>,
    }

    type CapturedRequests = Arc<Mutex<Vec<CapturedAppendRequest>>>;

    #[derive(Clone, Debug)]
    struct CapturedBranchFileRequest {
        branch_id: String,
        path: String,
        range: Option<String>,
    }

    type CapturedBranchFileRequests = Arc<Mutex<Vec<CapturedBranchFileRequest>>>;

    async fn capture_append(
        State(captured): State<CapturedRequests>,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        let snapshot = CapturedAppendRequest {
            content_type: headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            last_event_seq: headers
                .get(HEADER_LAST_EVENT_SEQ)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            frame_count: headers
                .get(HEADER_FRAME_COUNT)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            body: body.to_vec(),
        };
        captured.lock().expect("capture lock").push(snapshot);
        Json(RecordingAppendResponse {
            acknowledged_seq: 7,
        })
        .into_response()
    }

    async fn capture_append_with_415_once(
        State(captured): State<CapturedRequests>,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        let request_index = {
            let mut guard = captured.lock().expect("capture lock");
            let request_index = guard.len();
            guard.push(CapturedAppendRequest {
                content_type: headers
                    .get(CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned),
                last_event_seq: headers
                    .get(HEADER_LAST_EVENT_SEQ)
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned),
                frame_count: headers
                    .get(HEADER_FRAME_COUNT)
                    .and_then(|value| value.to_str().ok())
                    .map(ToOwned::to_owned),
                body: body.to_vec(),
            });
            request_index
        };

        if request_index == 0 {
            (
                AxumStatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(ProblemDetails {
                    problem_type: "unsupported".to_string(),
                    title: "Unsupported Media Type".to_string(),
                    status: Some(415),
                    detail: "binary unsupported".to_string(),
                    errors: Default::default(),
                }),
            )
                .into_response()
        } else {
            Json(RecordingAppendResponse {
                acknowledged_seq: 7,
            })
            .into_response()
        }
    }

    async fn legacy_json_only_append(
        State(captured): State<CapturedRequests>,
        headers: HeaderMap,
        Json(body): Json<RecordingAppendRequest>,
    ) -> axum::response::Response {
        captured.lock().expect("capture lock").push(CapturedAppendRequest {
            content_type: headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            last_event_seq: headers
                .get(HEADER_LAST_EVENT_SEQ)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            frame_count: headers
                .get(HEADER_FRAME_COUNT)
                .and_then(|value| value.to_str().ok())
                .map(ToOwned::to_owned),
            body: serde_json::to_vec(&body).expect("serialize captured JSON body"),
        });
        Json(RecordingAppendResponse {
            acknowledged_seq: 7,
        })
        .into_response()
    }

    async fn capture_branch_file(
        State(captured): State<CapturedBranchFileRequests>,
        AxumPath((branch_id, path)): AxumPath<(String, String)>,
        headers: HeaderMap,
    ) -> axum::response::Response {
        let range = headers.get(RANGE).and_then(|value| value.to_str().ok()).map(ToOwned::to_owned);
        captured
            .lock()
            .expect("capture branch file lock")
            .push(CapturedBranchFileRequest {
                branch_id,
                path,
                range: range.clone(),
            });

        if range.as_deref() == Some("bytes=99-100") {
            let mut response =
                (AxumStatusCode::RANGE_NOT_SATISFIABLE, Bytes::new()).into_response();
            response.headers_mut().insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            response
                .headers_mut()
                .insert(CONTENT_RANGE, HeaderValue::from_static("bytes */6"));
            return response;
        }

        let mut response =
            (AxumStatusCode::PARTIAL_CONTENT, Bytes::from_static(b"234")).into_response();
        response.headers_mut().insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        response.headers_mut().insert(CONTENT_LENGTH, HeaderValue::from_static("3"));
        response
            .headers_mut()
            .insert(CONTENT_RANGE, HeaderValue::from_static("bytes 2-4/6"));
        response
            .headers_mut()
            .insert("X-AH-Branch-Id", HeaderValue::from_static("branch-client"));
        response.headers_mut().insert(
            "X-AH-Snapshot-Id",
            HeaderValue::from_static("snapshot-client"),
        );
        response.headers_mut().insert(
            "X-AH-File-Path",
            HeaderValue::from_static("dir/with space.txt"),
        );
        response
    }

    async fn spawn_capture_server(fallback_once: bool) -> (String, CapturedRequests) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let app = if fallback_once {
            Router::new().route(
                "/api/v1/sessions/:id/recording/append",
                post(capture_append_with_415_once),
            )
        } else {
            Router::new().route(
                "/api/v1/sessions/:id/recording/append",
                post(capture_append),
            )
        }
        .with_state(captured.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind capture server");
        let addr = listener.local_addr().expect("capture server addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("capture server");
        });
        (format!("http://{addr}"), captured)
    }

    async fn spawn_legacy_json_only_server() -> (String, CapturedRequests) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/api/v1/sessions/:id/recording/append",
                post(legacy_json_only_append),
            )
            .with_state(captured.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind capture server");
        let addr = listener.local_addr().expect("capture server addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("capture server");
        });
        (format!("http://{addr}"), captured)
    }

    async fn spawn_branch_file_server() -> (String, CapturedBranchFileRequests) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/api/v1/branches/:id/files/*path", get(capture_branch_file))
            .with_state(captured.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind branch server");
        let addr = listener.local_addr().expect("branch server addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("branch server");
        });
        (format!("http://{addr}"), captured)
    }

    /// Regression (Self-Hosted-Fleet M4): a refusal whose body is not a
    /// problem document — what the auth middleware answers an unauthenticated
    /// upload — keeps its status, so the uploader can tell a terminal `401`
    /// from a retryable failure; a real problem document passes through.
    #[tokio::test]
    async fn non_problem_error_bodies_keep_their_status() {
        async fn unauthorized() -> impl IntoResponse {
            (
                AxumStatusCode::UNAUTHORIZED,
                Json(serde_json::json!({
                    "error": "unauthorized",
                    "message": "Missing or invalid Authorization header.",
                })),
            )
        }
        async fn problem() -> impl IntoResponse {
            (
                AxumStatusCode::CONFLICT,
                Json(ProblemDetails {
                    problem_type: "https://docs.example.com/errors/x".to_string(),
                    title: "Conflict".to_string(),
                    status: Some(409),
                    detail: "real problem".to_string(),
                    errors: Default::default(),
                }),
            )
        }
        async fn bad_gateway() -> impl IntoResponse {
            (AxumStatusCode::BAD_GATEWAY, "x".repeat(10_000))
        }
        let app = Router::new()
            .route("/api/v1/sessions/:id/recording/append", post(unauthorized))
            .route("/api/v1/sessions/:id/recording/finalize", post(problem))
            .route("/api/v1/sessions/:id", get(bad_gateway));
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind error server");
        let addr = listener.local_addr().expect("error server addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("error server");
        });
        let client =
            RestClient::from_url(&format!("http://{addr}"), AuthConfig::default()).unwrap();

        let err = client
            .recording_append(
                "session-1",
                &RecordingAppendRequest {
                    frames: vec![1, 0, 0, 0, 42],
                    last_event_seq: 1,
                },
            )
            .await
            .expect_err("unauthenticated append is refused");
        let RestClientError::ServerError { status, details } = err else {
            panic!("a non-problem 401 must keep its status, got {err:?}");
        };
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(details.problem_type, "about:blank");
        assert_eq!(details.title, "Unauthorized");
        assert_eq!(details.status, Some(401));
        assert!(
            details.detail.contains("Missing or invalid Authorization"),
            "{details:?}"
        );

        let err = client
            .recording_finalize(
                "session-1",
                &RecordingFinalizeRequest { final_event_seq: 1 },
            )
            .await
            .expect_err("conflict");
        let RestClientError::ServerError { status, details } = err else {
            panic!("a problem document is a ServerError, got {err:?}");
        };
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(details.detail, "real problem");

        let err = client.get_session("session-1").await.expect_err("bad gateway");
        let RestClientError::ServerError { status, details } = err else {
            panic!("a plain-text 502 must keep its status, got {err:?}");
        };
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(
            details.detail.len() <= MAX_SYNTHESIZED_DETAIL_BYTES + '…'.len_utf8(),
            "a large body is bounded: {} bytes",
            details.detail.len()
        );
    }

    /// A credential renewal that hands out `Bearer renewed-<n>` and counts its
    /// calls.
    struct CountingRenewal {
        calls: std::sync::atomic::AtomicUsize,
        refuse: bool,
    }

    #[async_trait::async_trait]
    impl CredentialRenewal for CountingRenewal {
        async fn renew(&self, _rejected: &AuthMethod) -> Result<AuthMethod, String> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if self.refuse {
                return Err("refused: run `ah login`".to_string());
            }
            Ok(AuthMethod::bearer(format!("renewed-{n}")))
        }
    }

    /// Self-Hosted-Fleet M5: a `401` renews the credential once and retries,
    /// later requests present the renewed credential without renewing again,
    /// and a refused renewal surfaces its own message.
    #[tokio::test]
    async fn unauthorized_renews_once_and_later_requests_reuse_the_renewal() {
        async fn guarded(headers: HeaderMap) -> axum::response::Response {
            let authorized = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value == "Bearer renewed-1");
            if authorized {
                Json(serde_json::json!({ "finalized_at": "now" })).into_response()
            } else {
                (AxumStatusCode::UNAUTHORIZED, "expired").into_response()
            }
        }
        let app = Router::new()
            .route("/api/v1/sessions/:id/recording/finalize", post(guarded))
            .route(
                "/api/v1/sessions/:id/recording/append",
                post(|headers: HeaderMap| async move {
                    let authorized = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|value| value == "Bearer renewed-1");
                    if authorized {
                        Json(serde_json::json!({ "acknowledged_seq": 3 })).into_response()
                    } else {
                        (AxumStatusCode::UNAUTHORIZED, "expired").into_response()
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        let renewal = Arc::new(CountingRenewal {
            calls: Default::default(),
            refuse: false,
        });
        let client =
            RestClient::from_url(&format!("http://{addr}"), AuthConfig::with_bearer("stale"))
                .unwrap()
                .with_credential_renewal(renewal.clone());
        let finalize = RecordingFinalizeRequest { final_event_seq: 3 };
        client.recording_finalize("s-1", &finalize).await.expect("renewed and retried");
        assert_eq!(renewal.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The binary append path presents the renewed credential at once.
        let ack = client
            .recording_append(
                "s-1",
                &RecordingAppendRequest {
                    frames: vec![1, 0, 0, 0, 42],
                    last_event_seq: 3,
                },
            )
            .await
            .expect("append with the renewed credential");
        assert_eq!(ack.acknowledged_seq, 3);
        assert_eq!(
            renewal.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a renewed credential is reused, not renewed per request"
        );
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("renewed-1"), "{rendered}");

        // A credential known to be expired is renewed before it is presented.
        let refused_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits = refused_hits.clone();
        let counting_app = Router::new().route(
            "/api/v1/sessions/:id/recording/finalize",
            post(move |headers: HeaderMap| {
                let hits = hits.clone();
                async move {
                    let response = guarded(headers).await;
                    if response.status() == AxumStatusCode::UNAUTHORIZED {
                        hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    response
                }
            }),
        );
        let counting = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let counting_addr = counting.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(counting, counting_app).await.expect("serve");
        });
        let due = Arc::new(CountingRenewal {
            calls: Default::default(),
            refuse: false,
        });
        let client = RestClient::from_url(
            &format!("http://{counting_addr}"),
            AuthConfig::with_bearer("expired"),
        )
        .unwrap()
        .with_credential_renewal_due(due.clone(), true);
        client.recording_finalize("s-1", &finalize).await.expect("renewed up front");
        assert_eq!(due.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            refused_hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "an expired credential is never presented"
        );

        let refusing = Arc::new(CountingRenewal {
            calls: Default::default(),
            refuse: true,
        });
        let client =
            RestClient::from_url(&format!("http://{addr}"), AuthConfig::with_bearer("stale"))
                .unwrap()
                .with_credential_renewal(refusing);
        let err = client.recording_finalize("s-1", &finalize).await.expect_err("refused");
        assert!(
            matches!(&err, RestClientError::Auth(message) if message.contains("ah login")),
            "{err:?}"
        );
    }

    /// A bearer JWT whose `exp` (RFC 7519 §4.1.4) is `exp`, unsigned: the
    /// client reads only its claims, never verifies it.
    fn jwt_expiring_at(exp: i64) -> String {
        use base64::Engine as _;
        let part = |json: serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.to_string())
        };
        format!(
            "{}.{}.signature",
            part(serde_json::json!({"alg": "HS256", "typ": "JWT"})),
            part(serde_json::json!({"sub": "daemon", "exp": exp}))
        )
    }

    /// A daemon's reply on the hub's daemon channel was refused for an
    /// expired JWT (high-mem, 2026-12-08): the reply was sent with a token
    /// whose `exp` had passed while the request was served. A bearer JWT the
    /// client can see has expired is renewed before it is presented, on the
    /// JSON path and on the byte-stream path, whose body cannot be replayed
    /// after a `401`. A token that has not expired, or that is not a JWT, is
    /// presented as it is.
    #[tokio::test]
    async fn an_expired_bearer_jwt_is_renewed_before_a_reply_is_sent() {
        let presented = Arc::new(Mutex::new(Vec::<String>::new()));
        let record = |presented: Arc<Mutex<Vec<String>>>| {
            move |headers: HeaderMap| {
                let presented = presented.clone();
                async move {
                    let value = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    let fresh = value == "Bearer renewed-1";
                    presented.lock().expect("log").push(value);
                    if fresh {
                        Json(serde_json::json!({})).into_response()
                    } else {
                        (AxumStatusCode::UNAUTHORIZED, "token expired").into_response()
                    }
                }
            }
        };
        let app = Router::new().route(
            "/api/v1/daemon-channel/:id",
            post(record(presented.clone())),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let now = chrono::Utc::now().timestamp();

        // The JSON reply.
        let renewal = Arc::new(CountingRenewal {
            calls: Default::default(),
            refuse: false,
        });
        let client = RestClient::from_url(
            &format!("http://{addr}"),
            AuthConfig::with_bearer(jwt_expiring_at(now - 60)),
        )
        .unwrap()
        .with_credential_renewal(renewal.clone());
        let _: serde_json::Value = client
            .request_json_with_headers(
                reqwest::Method::POST,
                "/api/v1/daemon-channel/r-1",
                HeaderMap::new(),
                Some(&serde_json::json!({"status": 200})),
            )
            .await
            .expect("the reply is delivered");
        assert_eq!(
            presented.lock().expect("log").as_slice(),
            ["Bearer renewed-1".to_string()],
            "the expired token is never presented; it is renewed first"
        );
        assert_eq!(renewal.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // The byte-stream reply (an attachment's), which cannot be retried.
        presented.lock().expect("log").clear();
        let renewal = Arc::new(CountingRenewal {
            calls: Default::default(),
            refuse: false,
        });
        let client = RestClient::from_url(
            &format!("http://{addr}"),
            AuthConfig::with_bearer(jwt_expiring_at(now - 60)),
        )
        .unwrap()
        .with_credential_renewal(renewal.clone());
        let body = futures::stream::iter(vec![Ok::<_, std::io::Error>(b"frame".to_vec())]);
        client
            .post_byte_stream(
                "/api/v1/daemon-channel/r-2",
                HeaderMap::new(),
                "application/octet-stream",
                body,
            )
            .await
            .expect("the streamed reply is delivered");
        assert_eq!(
            presented.lock().expect("log").as_slice(),
            ["Bearer renewed-1".to_string()],
            "the streamed reply presents the renewed token"
        );

        // Negative control: a token that has not expired is not renewed.
        presented.lock().expect("log").clear();
        let renewal = Arc::new(CountingRenewal {
            calls: Default::default(),
            refuse: false,
        });
        let fresh = jwt_expiring_at(now + 3600);
        let client = RestClient::from_url(
            &format!("http://{addr}"),
            AuthConfig::with_bearer(fresh.clone()),
        )
        .unwrap()
        .with_credential_renewal(renewal.clone());
        let _ = client
            .request_json_with_headers::<serde_json::Value, _>(
                reqwest::Method::POST,
                "/api/v1/daemon-channel/r-3",
                HeaderMap::new(),
                Some(&serde_json::json!({"status": 200})),
            )
            .await;
        assert_eq!(
            presented.lock().expect("log").first().map(String::as_str),
            Some(format!("Bearer {fresh}").as_str()),
            "a token that has not expired is presented as it is"
        );
    }

    /// A credential renewal that hands out `Bearer renewed-<n>` and records
    /// the credential each call was told the server refused.
    #[derive(Default)]
    struct RecordingRenewal {
        rejected: Mutex<Vec<AuthMethod>>,
    }

    #[async_trait::async_trait]
    impl CredentialRenewal for RecordingRenewal {
        async fn renew(&self, rejected: &AuthMethod) -> Result<AuthMethod, String> {
            let mut calls = self.rejected.lock().expect("renewal log");
            calls.push(rejected.clone());
            Ok(AuthMethod::bearer(format!("renewed-{}", calls.len())))
        }
    }

    impl RecordingRenewal {
        fn rejected(&self) -> Vec<AuthMethod> {
            self.rejected.lock().expect("renewal log").clone()
        }
    }

    /// Requests a guarded stand-in route saw, and whether each was authorized.
    #[derive(Clone, Default)]
    struct GuardLog(Arc<Mutex<Vec<bool>>>);

    impl GuardLog {
        /// Record one request; `true` when it presented `Bearer renewed-1`.
        fn admit(&self, headers: &HeaderMap) -> bool {
            let authorized = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value == "Bearer renewed-1");
            self.0.lock().expect("guard log").push(authorized);
            authorized
        }

        fn seen(&self) -> Vec<bool> {
            self.0.lock().expect("guard log").clone()
        }
    }

    /// Serve `app` on an ephemeral loopback port and return its base URL.
    async fn serve(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        format!("http://{addr}")
    }

    /// Self-Hosted-Fleet M5 (raw-helper gap): a session event stream whose
    /// request is refused with `401` renews the credential once, naming the
    /// credential the refused request presented, and connects again with the
    /// renewed one, so `session view`/`attach`/follow keep streaming past the
    /// access token's expiry. A credential the renewed request is refused too
    /// ends the stream with the server's answer after that one renewal.
    #[tokio::test]
    async fn event_stream_renews_its_credential_on_unauthorized() {
        use axum::response::sse::{Event, Sse};
        use futures::StreamExt;

        let log = GuardLog::default();
        let guard = log.clone();
        let app = Router::new().route(
            "/api/v1/sessions/:id/events",
            get(move |headers: HeaderMap| {
                let guard = guard.clone();
                async move {
                    if !guard.admit(&headers) {
                        return (AxumStatusCode::UNAUTHORIZED, "expired").into_response();
                    }
                    let event = SessionEvent::status(SessionStatus::Running, 1);
                    let payload = serde_json::to_string(&event).expect("encode event");
                    let frames = futures::stream::iter([Ok::<_, std::convert::Infallible>(
                        Event::default().event("session").data(payload),
                    )]);
                    Sse::new(frames).into_response()
                }
            }),
        );
        let base_url = serve(app).await;

        let renewal = Arc::new(RecordingRenewal::default());
        let client = RestClient::from_url(&base_url, AuthConfig::with_bearer("stale"))
            .unwrap()
            .with_credential_renewal(renewal.clone());
        let mut stream = client.stream_session_events("s-1").await.expect("connect");
        let first = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
            .await
            .expect("an event within the timeout")
            .expect("the stream yields an item");
        assert!(
            matches!(first, Ok(SessionEvent::Status(ref status)) if status.status == SessionStatus::Running),
            "the renewed stream delivers the session's events: {first:?}"
        );
        assert_eq!(
            renewal.rejected(),
            vec![AuthMethod::bearer("stale")],
            "renewed once, naming the credential the refused request carried"
        );
        assert_eq!(log.seen(), vec![false, true], "refused once, then admitted");

        // A renewed credential that is refused as well is the server's answer:
        // one renewal, then the stream ends with the refusal.
        let refusing_log = GuardLog::default();
        let refusing_guard = refusing_log.clone();
        let refusing = Router::new().route(
            "/api/v1/sessions/:id/events",
            get(move |headers: HeaderMap| {
                let guard = refusing_guard.clone();
                async move {
                    guard.admit(&headers);
                    (AxumStatusCode::UNAUTHORIZED, "expired").into_response()
                }
            }),
        );
        let refusing_url = serve(refusing).await;
        let renewal = Arc::new(RecordingRenewal::default());
        let client = RestClient::from_url(&refusing_url, AuthConfig::with_bearer("stale"))
            .unwrap()
            .with_credential_renewal(renewal.clone());
        let mut stream = client.stream_session_events("s-1").await.expect("connect");
        let refused = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
            .await
            .expect("an answer within the timeout")
            .expect("the stream yields an item");
        assert!(
            matches!(&refused, Err(RestClientError::Sse(message)) if message.contains("401")),
            "{refused:?}"
        );
        assert_eq!(renewal.rejected().len(), 1, "renewed once, not per attempt");
        assert_eq!(refusing_log.seen().len(), 2, "one retry after the renewal");
    }

    /// Self-Hosted-Fleet M5 (raw-helper gap): a download whose request is
    /// refused with `401` renews the credential once, naming the credential
    /// the refused request presented, and is sent again with the renewed one;
    /// the file endpoints share that path.
    #[tokio::test]
    async fn download_renews_its_credential_on_unauthorized() {
        let log = GuardLog::default();
        let ahr_guard = log.clone();
        let file_guard = log.clone();
        let app = Router::new()
            .route(
                "/api/v1/agentharborfs/branches/:id/ahr",
                get(move |headers: HeaderMap| {
                    let guard = ahr_guard.clone();
                    async move {
                        if !guard.admit(&headers) {
                            return (AxumStatusCode::UNAUTHORIZED, "expired").into_response();
                        }
                        ([(CONTENT_TYPE, AHR_CONTENT_TYPE)], b"AHR-BYTES".to_vec()).into_response()
                    }
                }),
            )
            .route(
                "/api/v1/sessions/:id/files/content/*path",
                get(move |headers: HeaderMap| {
                    let guard = file_guard.clone();
                    async move {
                        if !guard.admit(&headers) {
                            return (AxumStatusCode::UNAUTHORIZED, "expired").into_response();
                        }
                        b"file-bytes".to_vec().into_response()
                    }
                }),
            );
        let base_url = serve(app).await;

        let renewal = Arc::new(RecordingRenewal::default());
        let client = RestClient::from_url(&base_url, AuthConfig::with_bearer("stale"))
            .unwrap()
            .with_credential_renewal(renewal.clone());
        let document = client
            .download_agentharborfs_branch_ahr("branch-1", None)
            .await
            .expect("renewed and downloaded");
        assert_eq!(document.bytes, b"AHR-BYTES");
        assert_eq!(
            renewal.rejected(),
            vec![AuthMethod::bearer("stale")],
            "renewed once, naming the credential the refused request carried"
        );
        assert_eq!(log.seen(), vec![false, true], "refused once, then admitted");

        // A file read on a fresh client goes through the same path.
        let renewal = Arc::new(RecordingRenewal::default());
        let client = RestClient::from_url(&base_url, AuthConfig::with_bearer("stale"))
            .unwrap()
            .with_credential_renewal(renewal.clone());
        let file = client.read_session_file("s-1", "src/main.rs").await.expect("renewed and read");
        assert_eq!(file.bytes, b"file-bytes");
        assert_eq!(renewal.rejected(), vec![AuthMethod::bearer("stale")]);
        assert_eq!(log.seen(), vec![false, true, false, true]);
    }

    #[tokio::test]
    async fn recording_append_sends_binary_by_default() {
        let (base_url, captured) = spawn_capture_server(false).await;
        let client = RestClient::from_url(&base_url, AuthConfig::default()).unwrap();
        let frames = vec![1, 0, 0, 0, 42];

        let response = client
            .recording_append(
                "session-1",
                &RecordingAppendRequest {
                    frames: frames.clone(),
                    last_event_seq: 7,
                },
            )
            .await
            .expect("recording append");

        assert_eq!(response.acknowledged_seq, 7);
        let guard = captured.lock().expect("capture lock");
        assert_eq!(guard.len(), 1);
        let request = &guard[0];
        assert_eq!(
            request.content_type.as_deref(),
            Some(AHR_FRAMES_CONTENT_TYPE)
        );
        assert_eq!(request.last_event_seq.as_deref(), Some("7"));
        assert_eq!(request.frame_count.as_deref(), Some("1"));
        assert_eq!(request.body, frames);
    }

    #[tokio::test]
    async fn recording_append_falls_back_to_legacy_json_on_unsupported_media_type() {
        let (base_url, captured) = spawn_capture_server(true).await;
        let client = RestClient::from_url(&base_url, AuthConfig::default()).unwrap();
        let frames = vec![1, 0, 0, 0, 42];

        let response = client
            .recording_append(
                "session-1",
                &RecordingAppendRequest {
                    frames: frames.clone(),
                    last_event_seq: 7,
                },
            )
            .await
            .expect("recording append fallback");

        assert_eq!(response.acknowledged_seq, 7);
        let guard = captured.lock().expect("capture lock");
        assert_eq!(guard.len(), 2);
        assert_eq!(
            guard[0].content_type.as_deref(),
            Some(AHR_FRAMES_CONTENT_TYPE)
        );
        assert_eq!(guard[1].content_type.as_deref(), Some("application/json"));
        let legacy_body: RecordingAppendRequest =
            serde_json::from_slice(&guard[1].body).expect("legacy JSON body");
        assert_eq!(legacy_body.frames, frames);
        assert_eq!(legacy_body.last_event_seq, 7);
    }

    #[tokio::test]
    async fn recording_append_falls_back_after_axum_plain_unsupported_media_type() {
        let (base_url, captured) = spawn_legacy_json_only_server().await;
        let client = RestClient::from_url(&base_url, AuthConfig::default()).unwrap();
        let frames = vec![1, 0, 0, 0, 42];

        let response = client
            .recording_append(
                "session-1",
                &RecordingAppendRequest {
                    frames: frames.clone(),
                    last_event_seq: 7,
                },
            )
            .await
            .expect("recording append fallback");

        assert_eq!(response.acknowledged_seq, 7);
        let guard = captured.lock().expect("capture lock");
        assert_eq!(guard.len(), 1);
        assert_eq!(guard[0].content_type.as_deref(), Some("application/json"));
        let legacy_body: RecordingAppendRequest =
            serde_json::from_slice(&guard[0].body).expect("legacy JSON body");
        assert_eq!(legacy_body.frames, frames);
        assert_eq!(legacy_body.last_event_seq, 7);
    }

    #[tokio::test]
    async fn branch_file_read_encodes_path_sends_range_and_preserves_416() {
        let (base_url, captured) = spawn_branch_file_server().await;
        let client = RestClient::from_url(&base_url, AuthConfig::default()).unwrap();

        let document = client
            .read_agentharborfs_branch_file_with_range(
                "branch-client",
                "dir/with space.txt",
                Some("bytes=2-4"),
            )
            .await
            .expect("read branch file");
        assert_eq!(document.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(document.bytes, b"234");
        assert_eq!(document.accept_ranges.as_deref(), Some("bytes"));
        assert_eq!(document.content_type.as_deref(), Some("text/plain"));
        assert_eq!(document.content_length, Some(3));
        assert_eq!(document.content_range.as_deref(), Some("bytes 2-4/6"));
        assert_eq!(document.branch_id.as_deref(), Some("branch-client"));
        assert_eq!(document.snapshot_id.as_deref(), Some("snapshot-client"));
        assert_eq!(document.path.as_deref(), Some("dir/with space.txt"));

        let unsatisfiable = client
            .read_agentharborfs_branch_file_with_range(
                "branch-client",
                "dir/with space.txt",
                Some("bytes=99-100"),
            )
            .await
            .expect("read unsatisfiable range");
        assert_eq!(unsatisfiable.status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(unsatisfiable.bytes, b"");
        assert_eq!(unsatisfiable.accept_ranges.as_deref(), Some("bytes"));
        assert_eq!(unsatisfiable.content_range.as_deref(), Some("bytes */6"));

        let captured = captured.lock().expect("captured branch file requests");
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].branch_id, "branch-client");
        assert_eq!(captured[0].path, "dir/with space.txt");
        assert_eq!(captured[0].range.as_deref(), Some("bytes=2-4"));
        assert_eq!(captured[1].range.as_deref(), Some("bytes=99-100"));
    }

    /// Every request a stand-in server received, as `(method, raw path and
    /// query)`, so a test can prove where a request landed, or that none was
    /// sent at all.
    type ReceivedRequests = Arc<Mutex<Vec<(String, String)>>>;

    /// A server that answers every request with `404` and records it.
    async fn spawn_recording_server() -> (String, ReceivedRequests) {
        let received: ReceivedRequests = Arc::default();
        let log = received.clone();
        let app = Router::new().fallback(move |method: Method, uri: axum::http::Uri| {
            let log = log.clone();
            async move {
                let target = uri
                    .path_and_query()
                    .map_or_else(|| uri.path().to_string(), |pq| pq.as_str().to_string());
                log.lock().expect("received requests").push((method.to_string(), target));
                AxumStatusCode::NOT_FOUND
            }
        });
        (serve(app).await, received)
    }

    /// The `RestClient` methods that splice a caller's file `path` into a
    /// route, each called with `path`, and the method and route a well-formed
    /// `path` must reach.
    const FILE_PATH_METHODS: [&str; 8] = [
        "diff_session_file",
        "get_session_file_metadata",
        "read_session_file_with_range",
        "read_feedback_content",
        "read_agentharborfs_branch_file_with_range",
        "write_agentharborfs_branch_file",
        "create_agentharborfs_branch_directory",
        "delete_agentharborfs_branch_path",
    ];

    async fn call_file_path_method(
        client: &RestClient,
        method: &str,
        path: &str,
    ) -> RestClientResult<()> {
        match method {
            "diff_session_file" => client.diff_session_file("s-1", path, None).await.map(drop),
            "get_session_file_metadata" => {
                client.get_session_file_metadata("s-1", path, None).await.map(drop)
            }
            "read_session_file_with_range" => {
                client.read_session_file_with_range("s-1", path, None, None).await.map(drop)
            }
            "read_feedback_content" => {
                client.read_feedback_content("t-1", "f-1", path).await.map(drop)
            }
            "read_agentharborfs_branch_file_with_range" => client
                .read_agentharborfs_branch_file_with_range("b-1", path, None)
                .await
                .map(drop),
            "write_agentharborfs_branch_file" => client
                .write_agentharborfs_branch_file("b-1", path, b"bytes".to_vec(), None)
                .await
                .map(drop),
            "create_agentharborfs_branch_directory" => {
                client.create_agentharborfs_branch_directory("b-1", path, None).await.map(drop)
            }
            "delete_agentharborfs_branch_path" => {
                client.delete_agentharborfs_branch_path("b-1", path, None).await.map(drop)
            }
            other => panic!("no such method {other}"),
        }
    }

    /// The method and route `src/main.rs` must reach through `method`.
    fn expected_file_route(method: &str) -> (&'static str, &'static str) {
        match method {
            "diff_session_file" => ("GET", "/api/v1/sessions/s-1/diff/src/main.rs"),
            "get_session_file_metadata" => ("GET", "/api/v1/sessions/s-1/files/src/main.rs"),
            "read_session_file_with_range" => {
                ("GET", "/api/v1/sessions/s-1/files/content/src/main.rs")
            }
            "read_feedback_content" => {
                ("GET", "/api/v1/tasks/t-1/feedback/f-1/content/src/main.rs")
            }
            "read_agentharborfs_branch_file_with_range" => {
                ("GET", "/api/v1/branches/b-1/files/src/main.rs")
            }
            "write_agentharborfs_branch_file" => ("PUT", "/api/v1/branches/b-1/files/src/main.rs"),
            "create_agentharborfs_branch_directory" => {
                ("POST", "/api/v1/branches/b-1/directories/src/main.rs")
            }
            "delete_agentharborfs_branch_path" => {
                ("DELETE", "/api/v1/branches/b-1/files/src/main.rs")
            }
            other => panic!("no such method {other}"),
        }
    }

    /// Issue 2026-11-01 (a routed session read amplifies into credentialed
    /// upstream requests) § 2: a file `path` holding a dot segment, literal or
    /// percent-encoded, must not move a credentialed request off its file
    /// route (`/api/v1/sessions/<id>/diff/`, a branch's `/files/`, …) onto
    /// another route of the same server. It is refused before anything is
    /// sent, for the reads and for the branch writes alike.
    #[tokio::test]
    async fn a_file_path_with_a_dot_segment_cannot_leave_its_route() {
        let (base_url, received) = spawn_recording_server().await;
        let client = RestClient::from_url(&base_url, AuthConfig::with_api_key("k")).unwrap();
        // Every escape is collected before the test fails, so a failure names
        // each method and path that left its route, and where it went.
        let mut escapes = Vec::new();
        for method in FILE_PATH_METHODS {
            for path in [
                "../../x",
                "..",
                ".",
                "a/%2e%2e/b",
                "a/%2E%2e/../../../admin",
                "src/./main.rs",
                "src/../../../../api/v1/admin",
                "%2e%2e/%2e%2e/x",
                ".%2e",
                "a/..",
            ] {
                let outcome = call_file_path_method(&client, method, path).await;
                let sent = std::mem::take(&mut *received.lock().expect("received requests"));
                if !sent.is_empty()
                    || !matches!(outcome, Err(RestClientError::UnexpectedResponse(_)))
                {
                    escapes.push(format!("{method}({path:?}) sent {sent:?}, got {outcome:?}"));
                }
            }
        }
        assert!(escapes.is_empty(), "not refused:\n{}", escapes.join("\n"));
    }

    /// The same methods still reach their own route for a nested path, and a
    /// name that merely contains dots is a file name, not a dot segment.
    #[tokio::test]
    async fn a_nested_file_path_reaches_its_route() {
        let (base_url, received) = spawn_recording_server().await;
        let client = RestClient::from_url(&base_url, AuthConfig::with_api_key("k")).unwrap();
        for method in FILE_PATH_METHODS {
            let _ = call_file_path_method(&client, method, "src/main.rs").await;
            let (verb, route) = expected_file_route(method);
            let sent = std::mem::take(&mut *received.lock().expect("received requests"));
            assert_eq!(
                sent,
                vec![(verb.to_string(), route.to_string())],
                "{method}"
            );

            let _ = call_file_path_method(&client, method, "a/..b/.c/d..").await;
            let sent = std::mem::take(&mut *received.lock().expect("received requests"));
            let expected = route.replace("src/main.rs", "a/..b/.c/d..");
            assert_eq!(sent, vec![(verb.to_string(), expected)], "{method}");
        }
    }

    /// Issue 2026-11-01 § 3: `open_event_stream` and
    /// `open_event_stream_with_headers` confine their path like
    /// `get_response` does, so an events path spliced from a dot-laden
    /// session id (ah-server's `events_path.replace("{id}", …)`) is refused
    /// before anything is sent, while the absolute `/api/v1/...` paths and
    /// `?after=` queries their callers pass still resolve on the base URL.
    #[tokio::test]
    async fn an_event_stream_path_with_a_dot_segment_is_refused() {
        let (base_url, received) = spawn_recording_server().await;
        let client = RestClient::from_url(&base_url, AuthConfig::with_api_key("k")).unwrap();
        for id in ["..", ".", "%2e%2e", "%2E.", "../../admin", "a/../.."] {
            let path = "/api/v1/sessions/{id}/events".replace("{id}", id);
            let plain = client.open_event_stream(&path).await;
            let with_headers = client
                .open_event_stream_with_headers(&path, reqwest::header::HeaderMap::new())
                .await;
            let sent = std::mem::take(&mut *received.lock().expect("received requests"));
            assert!(sent.is_empty(), "{path:?} sent {sent:?}");
            for (name, outcome) in [("plain", plain), ("with_headers", with_headers)] {
                assert!(
                    matches!(outcome, Err(RestClientError::UnexpectedResponse(_))),
                    "{name} {path:?} was not refused: {:?}",
                    outcome.err()
                );
            }
        }

        for path in [
            "/api/v1/sessions/s-1/events",
            "/api/v1/sessions/s-1/events?after=1700000000-0",
            "/api/v1/session-lifecycle/events?after=..",
        ] {
            let _ = client.open_event_stream(path).await;
            let _ = client
                .open_event_stream_with_headers(path, reqwest::header::HeaderMap::new())
                .await;
            let sent = std::mem::take(&mut *received.lock().expect("received requests"));
            let expected = ("GET".to_string(), path.to_string());
            assert_eq!(sent, vec![expected.clone(), expected], "{path}");
        }
    }
}
