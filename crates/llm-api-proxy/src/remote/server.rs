// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `serve-remote` listener (`specs/Remote-LLM-Proxy.md` § The proxy
//! service).
//!
//! # Connection flow
//!
//! 1. **TLS first.** Every connection starts with a TLS handshake on a leaf
//!    for the proxy's public names, signed by its persistent CA, so
//!    device-to-proxy traffic (including the device token) is encrypted even
//!    on an untrusted network. Nothing is read before the handshake.
//! 2. **One HTTP/1.1 request** is read inside that TLS session: first its
//!    head; the body only once the request is authenticated (step 4), so an
//!    unauthenticated client cannot make the proxy buffer a body.
//! 3. `GET /.well-known/agent-harbor/proxy-ca.pem` and `.../proxy-ca.json` are
//!    answered without a token: devices fetch the certificate before they can
//!    verify anything, and both are public. The key is never served.
//! 4. **Every other request is authenticated** through the
//!    [`DeviceTokenVerifier`] before any route lookup or upstream dial:
//!    `407` for a missing `Proxy-Authorization`, `401` for a malformed,
//!    unknown, revoked or expired token, `503` when the verifier cannot
//!    decide. No status is a fallback to an unauthenticated path.
//! 5. `CONNECT host:port` to a routed provider host is answered `200` and the
//!    TLS inside the tunnel is intercepted by the shared MITM request path
//!    (`crate::mitm`). The tunnel is bound to `host`: an inner TLS SNI for
//!    another host closes it, and an inner request (HTTP/1.1 `Host` or h2
//!    `:authority`) for another host is answered `421` without being
//!    forwarded. Any other target is refused with `403` without being
//!    dialed ([`ConnectPolicy::DenyUnrouted`]).
//! 6. Any other request is **base-URL mode**: `/p/<provider-host>/<path>` is
//!    forwarded to `<provider-host>` as `/<path>`. A host outside the route
//!    table is refused with `403`; a path without the prefix is `404`.
//! 7. `POST /.well-known/agent-harbor/capture-sessions` (authenticated, no
//!    upstream) issues a capture session ([`super::capture`]).
//! 8. `POST /.well-known/agent-harbor/credential-shim` (authenticated, bound
//!    to the capture session it names, no upstream) upgrades the connection
//!    to the session's credential shim channel ([`super::shim_link`]),
//!    attached to the session's switch coordinator until it closes.
//!
//! # The admin surface
//!
//! `GET /.well-known/agent-harbor/health` is public, like the CA: the status
//! and the CA's public fingerprint and expiry. `GET
//! /.well-known/agent-harbor/status` (the inner state as JSON) and `GET
//! /.well-known/agent-harbor/metrics` (Prometheus) are decided by the
//! [`AdminAuth`] alone, before and instead of the device-token check: the
//! device verifier is never asked about them, so a device token is refused
//! there (`401`) and a disabled surface answers `404`. The other way round,
//! a request to any device endpoint that carries an admin token is refused
//! `403` before the device verifier sees it ([`crate::admin`]). With
//! [`RemoteProxyConfig::admin_listen`] the same routes (and their short
//! spellings `/health`, `/status`, `/metrics`) are also served over plain
//! HTTP on a separate socket, for a local collector; that socket serves
//! nothing else.
//!
//! # Credential injection
//!
//! A `CONNECT` tunnel or base-URL request to a routed host is served only
//! with a capture session issued to the same device and token (`403`
//! `remote_proxy_capture_session_required` / `..._rejected` otherwise). The
//! session's account selection is resolved through the
//! [`UpstreamCredentialSource`] **before** the `200` / the upstream dial; a
//! resolution failure, or a credential that does not belong to the requested
//! host, is answered with the [`InjectionError`] code and nothing is dialed:
//! `403` for a refusal the proxy decides from its own registry (final;
//! decision Q111), `503` with `Retry-After` for a held login that cannot be
//! refreshed now, `502` for a provider's verdict on the account's credential
//! ([`InjectionError::http_status`]). Every request then goes upstream through
//! [`super::injection`]'s rewrite (agent credentials dropped, the account's
//! headers added; a held login's current access token is looked up for each
//! request) and is appended to the session's log. Refusals carry a JSON body
//! `{"error": "<code>", "message": "..."}`.
//!
//! # Routes
//!
//! The route table is exactly [`ah_domain_types::remote_proxy_intercept_hosts`],
//! the function the CA's name constraints are generated from, so the proxy
//! cannot route a host its CA cannot sign for. `--route HOST=URL` may only
//! change the upstream of a host already in that table (tests point it at a
//! loopback simulator); it can never add a host.
//!
//! The token endpoint hosts of the logins the proxy refreshes
//! (`auth.openai.com`, `auth.x.ai`, `oauth2.googleapis.com`) are in that
//! table, but nothing a device sends there is forwarded: their
//! connections get [`super::auth_host::AuthHostHooks`], which answer a
//! placeholder refresh and the issuer's discovery document themselves and
//! refuse everything else. A `--route` for one of them redirects the proxy's
//! own refreshes (`serve-remote` hands it to the held-login refresher) and
//! its issuer-document fetches. A CA generated before an auth host joined
//! the table does not permit it: the listener then keeps serving every other
//! host, does not route that auth host, and refuses a capture session whose
//! placeholder refreshes there with `remote_proxy_ca_rotation_required`
//! until the CA is rotated (decision Q26, per host since Q32).
//!
//! # Revocation
//!
//! The verifier is asked on every new connection (the server verifier
//! caches a positive answer for at most its TTL and never a negative one).
//! When it rejects a token, every capture session issued under that token is
//! closed, so a request inside a tunnel opened earlier is refused before
//! anything goes upstream. The tokens of open connections are also verified
//! again every [`RemoteProxyConfig::token_revalidate_interval`], so a revoked
//! token stops even when its device opens no new connection. Revalidation
//! asks past the verifier's positive cache
//! ([`DeviceTokenVerifier::verify_fresh`]), and a rejection, at admission or
//! at revalidation, also closes every connection open under the token, its
//! tunnels included. A verifier that
//! cannot decide never closes a session (decision Q117,
//! `specs/LLM-Request-Capture.md` § Remote proxy service, "Hub outages"):
//! while the server does not answer, the server verifier answers a token it
//! accepted before from that last good answer, and refuses only a token it
//! never accepted (`503` `remote_proxy_token_verifier_unavailable`); only
//! the server's answer of revoked, expired or unknown ends a token. A device
//! revocation on the server revokes all of the device's tokens, so it closes
//! every session the device holds.
//!
//! # Bounds
//!
//! [`ListenerLimits`] bounds what a client can hold: a connection that has
//! not authenticated yet takes one of
//! [`ListenerLimits::max_pre_auth_connections`] slots, from its accept until
//! its request is authenticated, and must finish its TLS handshake and send
//! its request head within short deadlines; with every slot taken a new
//! connection is closed at once. An authenticated request (an open tunnel or
//! shim link until it closes) takes one of its device's
//! [`ListenerLimits::max_open_requests_per_device`] slots and one of
//! [`ListenerLimits::max_open_requests`], or is refused `503`
//! `remote_proxy_too_many_open_requests`. A body is buffered only as its
//! bytes arrive, and a tunnel's requests have their own read deadline.
//!
//! # CA rotation
//!
//! The CA lives in a [`CaStateDir`]. Each new connection compares the
//! on-disk `ca.json` with the CA in use; after `serve-remote rotate-ca` it
//! reloads the directory (fully re-checked) and new connections use the new
//! CA at once. A state that does not load keeps the current CA and logs why.
//! With [`RemoteProxyConfig::ca_watch_interval`] the directory is also
//! checked periodically, and every CA the listener starts serving (at start
//! and after each reload) is handed to the
//! [`RemoteProxyServer::set_ca_change_sink`], which pushes the fingerprint report
//! to the Agent Harbor server (`super::server_verifier`).
//!
//! # Request path
//!
//! Requests reach the MITM request path only after [`authenticate`] produced
//! an [`AuthenticatedDevice`] and the connection's capture session and
//! credential resolved; the interceptor is shared by all connections and the
//! per-connection injection is passed to it as
//! [`crate::mitm::UpstreamRequestHooks`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use super::auth::{
    AuthFailure, AuthenticatedDevice, DeviceToken, DeviceTokenVerifier, TokenRejection,
    TokenVerdict, authenticate, proxy_credentials,
};
use super::auth_host::{AuthHostHooks, CA_ROTATION_REQUIRED, IssuerUpstream, is_auth_host};
use super::ca::PublicName;
use super::capture::{
    AccountEventLine, CaptureSessionError, CaptureSessionIssued, CaptureSessionLimits,
    CaptureSessions, WELL_KNOWN_CAPTURE_SESSIONS,
};
use super::injection::{
    ConnectionInjection, InjectionError, RemoteAccounts, UpstreamCredentialSource,
    has_injection_rule,
};
use super::observability::{RemoteStatus, StatusSources};
use super::request_metrics::{Answered, CredentialKind, RequestMetrics, Route};
use super::server_verifier::CaChangeSink;
use super::state::{
    CaMetadata, CaStateDir, CaStateError, ProxyCa, dns_name_permitted, second_ca_state,
};
use crate::admin::{AdminAuth, AdminRefusal, AdminRoute, PROMETHEUS_CONTENT_TYPE};
use crate::mitm::{
    ConnectDecision, ConnectPolicy, Http11RequestHead, MitmInterceptor, MitmRoute, RawHttpRequest,
    TlsMitmConfig, connect_authority_host, decide_connect, first_pem_cert_der,
    issue_server_certificate, read_http11_body, read_http11_head, tunnel_unconfigured_connect,
    write_error_response,
};

/// Error code of a `CONNECT` to a host this proxy does not route (its JSON
/// refusal body; decision Q104).
pub const CONNECT_UNROUTED: &str = "remote_proxy_connect_unrouted";

/// Error code of a `CONNECT` whose target is not `host:port` (decision Q104).
pub const CONNECT_BAD_TARGET: &str = "remote_proxy_connect_bad_target";

/// Path of the published CA certificate (PEM).
pub const WELL_KNOWN_CA_PEM: &str = "/.well-known/agent-harbor/proxy-ca.pem";
/// Path of the published CA metadata ([`CaMetadata`] as JSON).
pub const WELL_KNOWN_CA_JSON: &str = "/.well-known/agent-harbor/proxy-ca.json";
/// Path prefix of base-URL requests: `/p/<provider-host>/<path>`.
pub const BASE_URL_PREFIX: &str = "/p/";
/// Authentication realm named in `407`/`401` challenges.
pub const AUTH_REALM: &str = "agent-harbor-llm-proxy";

/// The refusal code of an authenticated request over the open-request
/// bounds ([`ListenerLimits::max_open_requests_per_device`],
/// [`ListenerLimits::max_open_requests`]).
pub const TOO_MANY_OPEN_REQUESTS: &str = "remote_proxy_too_many_open_requests";

/// What one client can hold of the listener (module documentation,
/// "Bounds"). [`Default`] is what `serve-remote` runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListenerLimits {
    /// How long a client may take to complete the listener's TLS handshake.
    pub tls_handshake_timeout: Duration,
    /// How long a client may take, after the handshake, to send its request
    /// head (read before the token is checked).
    pub request_head_timeout: Duration,
    /// How long a client may take to send its request head and body.
    pub request_read_timeout: Duration,
    /// Connections accepted but not authenticated yet, at most. A connection
    /// over it is closed at accept.
    pub max_pre_auth_connections: usize,
    /// Authenticated requests open at once over every device (an open
    /// tunnel or shim link counts until it closes).
    pub max_open_requests: usize,
    /// Authenticated requests one device has open at once.
    pub max_open_requests_per_device: usize,
    /// How long a client may take to complete the TLS handshake inside a
    /// `CONNECT` tunnel and to send each HTTP/1.1 request in it.
    pub tunnel_read_timeout: Duration,
}

impl ListenerLimits {
    /// Default TLS handshake deadline.
    pub const DEFAULT_TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
    /// Default request head deadline.
    pub const DEFAULT_REQUEST_HEAD_TIMEOUT: Duration = Duration::from_secs(10);
    /// Default request (head and body) deadline.
    pub const DEFAULT_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(120);
    /// Default bound on unauthenticated connections.
    pub const DEFAULT_MAX_PRE_AUTH_CONNECTIONS: usize = 256;
    /// Default bound on open authenticated requests.
    pub const DEFAULT_MAX_OPEN_REQUESTS: usize = 4096;
    /// Default bound on one device's open authenticated requests: many
    /// concurrent agent sessions, each with several tunnels, a shim link and
    /// a capture-records read.
    pub const DEFAULT_MAX_OPEN_REQUESTS_PER_DEVICE: usize = 512;
    /// Default tunnel request deadline.
    pub const DEFAULT_TUNNEL_READ_TIMEOUT: Duration = Duration::from_secs(120);
}

impl Default for ListenerLimits {
    fn default() -> Self {
        Self {
            tls_handshake_timeout: Self::DEFAULT_TLS_HANDSHAKE_TIMEOUT,
            request_head_timeout: Self::DEFAULT_REQUEST_HEAD_TIMEOUT,
            request_read_timeout: Self::DEFAULT_REQUEST_READ_TIMEOUT,
            max_pre_auth_connections: Self::DEFAULT_MAX_PRE_AUTH_CONNECTIONS,
            max_open_requests: Self::DEFAULT_MAX_OPEN_REQUESTS,
            max_open_requests_per_device: Self::DEFAULT_MAX_OPEN_REQUESTS_PER_DEVICE,
            tunnel_read_timeout: Self::DEFAULT_TUNNEL_READ_TIMEOUT,
        }
    }
}

/// How long the admin socket waits for a request head.
const ADMIN_REQUEST_READ_TIMEOUT: Duration = ListenerLimits::DEFAULT_REQUEST_READ_TIMEOUT;
/// How long a connection kept alive after a capture-records read waits for
/// the device's next request before it is closed. A device relay reads
/// every 15 s (`traffic_report::REPORT_INTERVAL`), so its one connection
/// stays open while the agent runs; one idle for longer is closed without an
/// answer, and the relay dials again on its next read
/// (`specs/LLM-Traffic-Sources.md` § "Proxy capture records").
const CAPTURE_READ_KEEP_ALIVE: Duration = Duration::from_secs(60);
/// The most connections the server keeps alive after capture-records reads
/// at once, over every device. A relay holds one per session, so a fleet of
/// a few hundred sessions stays well under it; past it, a read is answered
/// `connection: close` as before keep-alive existed, so the bound costs a
/// handshake per read, never a refused read. With the 60 s idle bound it
/// caps the tasks and descriptors that idle or stuck clients can hold.
const MAX_KEPT_CAPTURE_CONNECTIONS: usize = 1024;

/// The slots for connections kept alive after a capture-records read
/// ([`MAX_KEPT_CAPTURE_CONNECTIONS`]). A connection takes one with its first
/// keep-alive answer and holds it until it closes.
struct KeptConnections(Arc<tokio::sync::Semaphore>);

impl KeptConnections {
    fn new(capacity: usize) -> Self {
        Self(Arc::new(tokio::sync::Semaphore::new(capacity)))
    }

    /// A slot, or `None` when every slot is held.
    fn try_keep(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.0).try_acquire_owned().ok()
    }
}

/// The slots of authenticated requests open now, over every device and per
/// device ([`ListenerLimits::max_open_requests`],
/// [`ListenerLimits::max_open_requests_per_device`]).
struct OpenRequests {
    total: Arc<tokio::sync::Semaphore>,
    per_device: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    max_per_device: usize,
}

/// One open authenticated request's slots, freed when it drops.
struct OpenRequestSlot {
    _total: tokio::sync::OwnedSemaphorePermit,
    per_device: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    device_id: String,
}

impl OpenRequests {
    fn new(max_total: usize, max_per_device: usize) -> Self {
        Self {
            total: Arc::new(tokio::sync::Semaphore::new(max_total)),
            per_device: Arc::default(),
            max_per_device,
        }
    }

    /// A slot for a request of `device_id`, or `None` when the device or
    /// the listener has every slot open.
    fn try_open(&self, device_id: &str) -> Option<OpenRequestSlot> {
        let total = Arc::clone(&self.total).try_acquire_owned().ok()?;
        let mut per_device =
            self.per_device.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let open = per_device.entry(device_id.to_string()).or_insert(0);
        if *open >= self.max_per_device {
            if *open == 0 {
                per_device.remove(device_id);
            }
            return None;
        }
        *open += 1;
        Some(OpenRequestSlot {
            _total: total,
            per_device: self.per_device.clone(),
            device_id: device_id.to_string(),
        })
    }
}

impl Drop for OpenRequestSlot {
    fn drop(&mut self) {
        let mut per_device =
            self.per_device.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(open) = per_device.get_mut(&self.device_id) {
            *open = open.saturating_sub(1);
            if *open == 0 {
                per_device.remove(&self.device_id);
            }
        }
    }
}

/// An upstream override for one intercepted host (`--route HOST=URL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteOverride {
    /// The intercepted host whose upstream changes.
    pub host: String,
    /// The upstream base URL requests for that host are sent to.
    pub upstream_base_url: String,
}

impl FromStr for RouteOverride {
    type Err = RemoteProxyError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = |reason: &'static str| RemoteProxyError::InvalidRoute {
            route: input.to_string(),
            reason,
        };
        let (host, url) = input.split_once('=').ok_or_else(|| invalid("expected HOST=URL"))?;
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return Err(invalid("empty host"));
        }
        let parsed = reqwest::Url::parse(url.trim()).map_err(|_| invalid("URL does not parse"))?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(invalid("URL must be http(s) with a host"));
        }
        Ok(Self {
            host,
            upstream_base_url: url.trim().to_string(),
        })
    }
}

/// Configuration of a remote proxy listener.
pub struct RemoteProxyConfig {
    /// Address to bind.
    pub listen_addr: SocketAddr,
    /// The CA state directory.
    pub state_dir: PathBuf,
    /// Where the CA key is kept (RLP-AREQ3): the OS secret store, with
    /// whether a host without one may fall back to `ca-key.pem`; `None`
    /// keeps the key in `ca-key.pem` (a debug build under a test harness).
    pub ca_key_store: Option<(Arc<dyn ah_proxy_ca_custody::CaKeyStore>, bool)>,
    /// The CA key as a systemd credential (decision Q62): read before the
    /// store and the file when the unit loads it
    /// (`$CREDENTIALS_DIRECTORY/agent-harbor.llm-proxy-ca-key`); never
    /// written.
    pub ca_key_credential: Option<ah_proxy_ca_custody::SystemdCredential>,
    /// Names the listener is reachable under; its certificate covers them
    /// and the CA permits them. At least one is required.
    pub public_names: Vec<PublicName>,
    /// Upstream overrides for intercepted hosts.
    pub route_overrides: Vec<RouteOverride>,
    /// Extra CA trusted only by the upstream client (for simulated providers).
    pub upstream_ca_cert_path: Option<PathBuf>,
    /// Decides whether a device token is valid.
    pub verifier: Arc<dyn DeviceTokenVerifier>,
    /// Resolves a capture session's account selection to the credential
    /// injected upstream.
    pub credentials: Arc<dyn UpstreamCredentialSource>,
    /// Bounds of the capture-session table (idle TTL, optional maximum age,
    /// per-device cap; `super::capture` § Bounds).
    pub capture_session_limits: CaptureSessionLimits,
    /// How often the state directory is checked for a rotated CA even when
    /// no connection arrives (`None`: only on new connections).
    pub ca_watch_interval: Option<Duration>,
    /// How often the tokens of open connections are verified again, so a
    /// revoked token stops carrying requests inside tunnels opened before
    /// the revocation (`None`: never).
    pub token_revalidate_interval: Option<Duration>,
    /// Who may read the admin surface (module documentation, "The admin
    /// surface"); [`AdminAuth::disabled`] answers `404` there.
    pub admin: Arc<AdminAuth>,
    /// A separate plain-HTTP socket serving only the admin surface (a
    /// local collector scrapes it). Needs an enabled [`Self::admin`].
    pub admin_listen: Option<SocketAddr>,
    /// What one client can hold of the listener (module documentation,
    /// "Bounds").
    pub limits: ListenerLimits,
}

/// Errors starting a remote proxy.
#[derive(Debug, thiserror::Error)]
pub enum RemoteProxyError {
    /// No `--public-name` was given.
    #[error("serve-remote needs at least one --public-name for its listener certificate")]
    NoPublicNames,
    /// A `--route` value is malformed.
    #[error("invalid --route {route:?}: {reason}")]
    InvalidRoute {
        /// The rejected value.
        route: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// A `--route` names a host the remote proxy does not intercept.
    #[error(
        "--route {0}: the remote proxy routes only the intercepted provider hosts and the \
         second CA's own hosts (ah_domain_types::remote_proxy_all_routed_hosts)"
    )]
    RouteNotIntercepted(String),
    /// The CA state directory cannot be used.
    #[error(transparent)]
    State(#[from] CaStateError),
    /// The capture-session log directory cannot be created.
    #[error("open capture-session logs: {0}")]
    CaptureLogs(#[source] std::io::Error),
    /// The listener's TLS material or interceptor cannot be built.
    #[error("build listener TLS: {0:#}")]
    Tls(anyhow::Error),
    /// `--admin-listen` without an admin authentication mode.
    #[error(
        "--admin-listen needs --admin-auth (token-file:<PATH>, token-hashes:<PATH> or none): \
         the admin surface is disabled"
    )]
    AdminListenWithoutAuth,
    /// The admin authentication cannot be served on the admin socket
    /// address ([`crate::admin::validate_admin_listen`]).
    #[error(transparent)]
    AdminListen(#[from] crate::admin::AdminListenError),
    /// The address cannot be bound.
    #[error("bind {addr}: {source}")]
    Bind {
        /// The address.
        addr: SocketAddr,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

/// The remote proxy's route table: every intercepted host to its real
/// `https://` origin, with `overrides` applied.
///
/// This is [`ah_domain_types::remote_proxy_all_routed_hosts`], the fleet's
/// intercepted hosts plus the second CA's own hosts (decision Q113,
/// "per-host CA selection"): a host the second CA covers is routed the same
/// way as any fleet host, but [`Generation::build`] signs its leaf under
/// that CA alone and removes the route entirely when the second CA did not
/// load, rather than ever falling back to the fleet CA.
pub fn remote_routes(
    overrides: &[RouteOverride],
) -> Result<HashMap<String, MitmRoute>, RemoteProxyError> {
    let mut routes: HashMap<String, MitmRoute> = ah_domain_types::remote_proxy_all_routed_hosts()
        .into_iter()
        .map(|host| {
            (
                host.to_string(),
                MitmRoute {
                    upstream_base_url: format!("https://{host}"),
                    custom_backend_base_url: None,
                },
            )
        })
        .collect();
    for route in overrides {
        let entry = routes
            .get_mut(&route.host)
            .ok_or_else(|| RemoteProxyError::RouteNotIntercepted(route.host.clone()))?;
        entry.upstream_base_url = route.upstream_base_url.clone();
    }
    Ok(routes)
}

/// Settings that do not change across CA rotations.
struct Settings {
    listen_addr: SocketAddr,
    public_names: Vec<PublicName>,
    routes: HashMap<String, MitmRoute>,
    upstream_ca_cert_path: Option<PathBuf>,
    /// Where the auth hosts' discovery documents are fetched from.
    issuers: Arc<IssuerUpstream>,
}

/// Everything derived from one CA: the listener's TLS acceptor, the
/// interceptor and the published metadata.
struct Generation {
    ca: ProxyCa,
    ca_json: Vec<u8>,
    listener_acceptor: TlsAcceptor,
    interceptor: MitmInterceptor,
    /// The hosts of [`ah_domain_types::remote_proxy_optional_ca_hosts`] (the
    /// auth hosts and agy's identity host) the CA permits. A CA generated
    /// before such a host joined the intercepted set does not permit it: the
    /// listener then does not route it and refuses a capture session whose
    /// placeholder needs it with [`CA_ROTATION_REQUIRED`] until `serve-remote
    /// rotate-ca` (decision Q26; per host since Q32, so a CA rotated for the
    /// Codex and grok hosts keeps serving them before the Google hosts are
    /// permitted).
    permitted_optional_hosts: Vec<&'static str>,
}

impl Generation {
    /// `second_ca` is the second, narrowly-scoped CA (decision Q113,
    /// "per-host CA selection", `specs/Remote-LLM-Proxy-Trust.md` § Per-host
    /// CA selection), when one loaded at `bind()`: `None` (it failed to load,
    /// or this proxy predates the feature) routes none of
    /// [`ah_domain_types::remote_proxy_second_ca_hosts`], exactly like a
    /// fleet CA that predates an optional host below. Unlike the fleet `ca`,
    /// `second_ca` is not reloaded on rotation in this version: a `reload()`
    /// (triggered by the fleet CA's own `ca.json` changing) carries the same
    /// `second_ca` forward.
    fn build(
        ca: ProxyCa,
        second_ca: Option<&ProxyCa>,
        settings: &Settings,
    ) -> anyhow::Result<Self> {
        // The interceptor issues one leaf for every routed host; a CA that
        // does not permit one of them would make every device reject it.
        // The auth hosts are the exception (decision Q26): a CA from before
        // they joined the intercepted set keeps serving everything else, and
        // the auth hosts are not routed until the CA is rotated.
        let constraints = &ca.metadata().name_constraints;
        let (permitted_optional_hosts, missing_optional_hosts): (
            Vec<&'static str>,
            Vec<&'static str>,
        ) = ah_domain_types::remote_proxy_optional_ca_hosts()
            .partition(|host| dns_name_permitted(constraints, host));
        let mut routes = settings.routes.clone();
        if !missing_optional_hosts.is_empty() {
            routes.retain(|host, _| !missing_optional_hosts.contains(&host.as_str()));
            tracing::warn!(
                sha256 = %ca.metadata().sha256,
                missing = %missing_optional_hosts.join(", "),
                "the proxy CA predates these intercepted hosts in its name constraints; the \
                 accounts whose placeholder needs them are refused \
                 ({CA_ROTATION_REQUIRED}) until `llm-api-proxy serve-remote rotate-ca`"
            );
        }
        // The second CA's own hosts (decision Q113): routed only while that
        // CA is loaded, so a missing or unavailable second CA fails the
        // `CONNECT` for its host up front rather than at the TLS handshake
        // (which `multi_ca_server_config` would also refuse, but with a less
        // legible error) — fail closed, never fall back to the fleet CA.
        let second_ca_hosts: Vec<&'static str> =
            ah_domain_types::remote_proxy_second_ca_hosts().collect();
        if second_ca.is_none() {
            routes.retain(|host, _| !second_ca_hosts.contains(&host.as_str()));
        }
        if let Some(host) = routes.keys().find(|host| {
            !dns_name_permitted(constraints, host) && !second_ca_hosts.contains(&host.as_str())
        }) {
            return Err(anyhow!(
                "the CA does not permit routed host {host}; rotate the CA"
            ));
        }

        let names: Vec<String> = settings.public_names.iter().map(ToString::to_string).collect();
        let leaf = issue_server_certificate(ca.cert_pem(), ca.key_pem(), &names)
            .context("issue listener certificate")?;
        let ca_der = first_pem_cert_der(ca.cert_pem()).context("decode CA certificate")?;
        let mut tls_config =
            ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .context("configure listener TLS protocol versions")?
                .with_no_client_auth()
                .with_single_cert(
                    vec![
                        CertificateDer::from(leaf.cert_der),
                        CertificateDer::from(ca_der),
                    ],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
                )
                .context("build listener TLS config")?;
        // The listener speaks HTTP/1.1 only: CONNECT and the base-URL request
        // are parsed as HTTP/1.1. HTTP/2 is offered inside intercepted tunnels.
        tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

        let tls_mitm_config = TlsMitmConfig {
            listen_addr: settings.listen_addr,
            ca_cert_path: PathBuf::new(),
            ca_key_path: PathBuf::new(),
            routes,
            upstream_ca_cert_path: settings.upstream_ca_cert_path.clone(),
            enable_http2: true,
            capture_tx: None,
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
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        };
        // Additive (decision Q113): with no second CA this is the exact same
        // call as before, unchanged. With one, the interceptor resolves the
        // leaf per connection by SNI among both CAs
        // (`MitmInterceptor::from_config_with_cas`), each signing only the
        // hosts its own name constraints permit.
        let interceptor = match second_ca {
            None => {
                MitmInterceptor::from_config_with_ca(tls_mitm_config, ca.cert_pem(), ca.key_pem())?
            }
            Some(second) => MitmInterceptor::from_config_with_cas(
                tls_mitm_config,
                &[
                    (ca.cert_pem().to_string(), ca.key_pem().to_string()),
                    (second.cert_pem().to_string(), second.key_pem().to_string()),
                ],
            )?,
        }
        .pin_upstream_origin();
        let ca_json = serde_json::to_vec_pretty(ca.metadata()).context("serialise CA metadata")?;
        Ok(Self {
            ca,
            ca_json,
            listener_acceptor: TlsAcceptor::from(Arc::new(tls_config)),
            interceptor,
            permitted_optional_hosts,
        })
    }

    /// Whether `host` may be served: any host but one of the optional CA
    /// hosts the CA does not permit (decision Q26, per host).
    fn host_permitted(&self, host: &str) -> bool {
        let host = crate::mitm::normalize_host(host);
        !ah_domain_types::remote_proxy_optional_ca_hosts().any(|optional| optional == host)
            || self.permitted_optional_hosts.contains(&host.as_str())
    }
}

// The file in the state directory that holds the account cache ledger the
// cold-cache loss counters derive from (LOSS-AREQ3, LOSS-INV2); the offline
// report reads the same name (`llm-api-proxy cold-cache-ledger report`).
use crate::cold_cache_loss::COLD_CACHE_LEDGER_FILE;

/// Open the cold-cache feed on the state directory's ledger, rebuilding its
/// counters from what an earlier process wrote.
///
/// A ledger that cannot be read (damaged by something other than an
/// interrupted write) must not stop the proxy from serving: the feed then
/// runs in memory, the file is left exactly as it is for an operator to
/// inspect, and the failure is logged as an error. The counters restart from
/// zero in that case, which a Prometheus counter reset represents correctly.
fn open_cold_cache_feed(state_dir: &Path) -> Arc<crate::cold_cache_loss::ColdCacheFeed> {
    let path = state_dir.join(COLD_CACHE_LEDGER_FILE);
    match crate::cold_cache_loss::ColdCacheFeed::open(
        &path,
        crate::cold_cache_loss::CacheLifetimeTable::default(),
    ) {
        Ok(feed) => Arc::new(feed),
        Err(error) => {
            tracing::error!(
                ledger = %path.display(),
                error = format!("{error:#}"),
                "cannot open the cold-cache account ledger; the cold-cache counters restart from \
                 zero and are kept in memory only"
            );
            Arc::default()
        }
    }
}

struct Shared {
    state: CaStateDir,
    /// The second, narrowly-scoped CA (decision Q113, "per-host CA
    /// selection"), loaded once at [`RemoteProxyServer::bind`]; `None` when
    /// it failed to load (logged there) or this is a build without the
    /// feature. Unlike `state`, it is not watched for rotation in this
    /// version: [`Shared::reload`] carries it forward unchanged.
    second_ca: Option<ProxyCa>,
    settings: Settings,
    verifier: Arc<dyn DeviceTokenVerifier>,
    capture_sessions: Arc<CaptureSessions>,
    /// Account selection and runtime switching (`super::selection`), and
    /// the credential source they resolve accounts with.
    accounts: Arc<RemoteAccounts>,
    current: RwLock<Arc<Generation>>,
    /// Told the CA the listener serves (see
    /// [`RemoteProxyServer::set_ca_change_sink`]).
    ca_change_sink: std::sync::OnceLock<Arc<dyn CaChangeSink>>,
    /// The device tokens of the connections open now (see
    /// [`LiveTokens`]).
    live_tokens: Arc<LiveTokens>,
    /// The slots of the connections kept alive after capture-records reads.
    kept_connections: KeptConnections,
    /// The listener's bounds.
    limits: ListenerLimits,
    /// The slots of connections not authenticated yet
    /// ([`ListenerLimits::max_pre_auth_connections`]).
    pre_auth: Arc<tokio::sync::Semaphore>,
    /// The slots of open authenticated requests.
    open_requests: OpenRequests,
    /// Who may read the admin surface.
    admin: Arc<AdminAuth>,
    /// The unspent-limits-loss counters of the metrics exposition
    /// (`super::loss_metrics`, milestone LSM2).
    loss: super::loss_metrics::LossFeed,
    /// Every request either listener answers, counted, timed and attributed
    /// (`super::request_metrics`, OBS-AREQ19).
    requests: Arc<RequestMetrics>,
}

/// The device tokens of open connections, by SHA-256, with how many
/// connections hold each. Kept in memory only, so the revalidation task can
/// ask the verifier about them again; a token leaves when its last
/// connection ends. The verifier is told which tokens are held, so it never
/// forgets their last good answers (decision Q117, "Bounds"). Each token has
/// a cancellation its connections watch: [`Self::end`] closes them all.
struct LiveTokens {
    tokens: std::sync::Mutex<HashMap<String, LiveToken>>,
    verifier: Arc<dyn DeviceTokenVerifier>,
}

/// One token of [`LiveTokens`].
struct LiveToken {
    token: DeviceToken,
    connections: usize,
    /// Cancelled when the token is rejected; its connections then close.
    ended: tokio_util::sync::CancellationToken,
}

impl LiveTokens {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LiveToken>> {
        self.tokens.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn new(verifier: Arc<dyn DeviceTokenVerifier>) -> Self {
        Self {
            tokens: std::sync::Mutex::default(),
            verifier,
        }
    }

    fn register(self: &Arc<Self>, token: DeviceToken) -> LiveTokenGuard {
        let digest = token.sha256_hex();
        let ended = {
            let mut tokens = self.lock();
            let entry = tokens.entry(digest.clone()).or_insert_with(|| LiveToken {
                token,
                connections: 0,
                ended: tokio_util::sync::CancellationToken::new(),
            });
            // A token accepted again after it was ended starts afresh; the
            // connections that were ended hold the old cancellation.
            if entry.ended.is_cancelled() {
                entry.ended = tokio_util::sync::CancellationToken::new();
            }
            entry.connections += 1;
            entry.ended.clone()
        };
        self.verifier.hold(&digest);
        LiveTokenGuard {
            live: self.clone(),
            digest,
            ended,
        }
    }

    /// Close every connection open under the token with SHA-256 `digest`.
    /// Returns how many there were.
    fn end(&self, digest: &str) -> usize {
        self.lock().get(digest).map_or(0, |entry| {
            entry.ended.cancel();
            entry.connections
        })
    }

    /// (distinct tokens, connections holding them).
    fn counts(&self) -> (usize, usize) {
        let tokens = self.lock();
        (
            tokens.len(),
            tokens.values().map(|entry| entry.connections).sum(),
        )
    }

    fn snapshot(&self) -> Vec<(String, DeviceToken)> {
        self.lock()
            .iter()
            .map(|(digest, entry)| (digest.clone(), entry.token.clone()))
            .collect()
    }
}

/// Removes a connection's token from [`LiveTokens`] when the connection ends.
struct LiveTokenGuard {
    live: Arc<LiveTokens>,
    digest: String,
    /// Cancelled when the token is rejected ([`LiveTokens::end`]).
    ended: tokio_util::sync::CancellationToken,
}

impl Drop for LiveTokenGuard {
    fn drop(&mut self) {
        self.live.verifier.release(&self.digest);
        let mut tokens = self.live.lock();
        if let Some(entry) = tokens.get_mut(&self.digest) {
            entry.connections = entry.connections.saturating_sub(1);
            if entry.connections == 0 {
                tokens.remove(&self.digest);
            }
        }
    }
}

impl Shared {
    /// The admin surface's status document, for the CA of `generation`.
    async fn status(&self, generation: &Generation) -> RemoteStatus {
        RemoteStatus::collect(
            &StatusSources {
                ca: &generation.ca,
                permitted_optional_hosts: &generation.permitted_optional_hosts,
                accounts: &self.accounts,
                live_tokens: self.live_tokens.counts(),
                verifier: self.verifier.status(),
                loss: &self.loss,
            },
            chrono::Utc::now(),
        )
        .await
    }

    fn current(&self) -> Arc<Generation> {
        self.current.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The generation for a new connection, reloading the state directory
    /// first if `ca.json` changed.
    fn generation(&self) -> Arc<Generation> {
        let current = self.current();
        match self.state.read_metadata() {
            Ok(on_disk) if &on_disk == current.ca.metadata() => current,
            Ok(_) => self.reload(current),
            Err(error) => {
                tracing::warn!(%error, "cannot read CA metadata; keeping the current CA");
                current
            }
        }
    }

    fn reload(&self, current: Arc<Generation>) -> Arc<Generation> {
        let loaded = self
            .state
            .load(&self.settings.public_names)
            .map_err(anyhow::Error::from)
            .and_then(|ca| Generation::build(ca, self.second_ca.as_ref(), &self.settings));
        match loaded {
            Ok(generation) => {
                tracing::info!(
                    previous_sha256 = %current.ca.metadata().sha256,
                    sha256 = %generation.ca.metadata().sha256,
                    "reloaded rotated CA"
                );
                report_key_source(&self.state, &generation.ca);
                let generation = Arc::new(generation);
                *self.current.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    generation.clone();
                if let Some(sink) = self.ca_change_sink.get() {
                    sink.ca_changed(generation.ca.metadata());
                }
                generation
            }
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "CA state changed but does not load; keeping the current CA"
                );
                current
            }
        }
    }
}

/// Log where the CA key came from and record it in `ca-key-source.json`
/// for `ah health` (decision Q62). A failed record is a warning: the proxy
/// serves either way.
fn report_key_source(state: &CaStateDir, ca: &crate::remote::ProxyCa) {
    tracing::info!(
        sha256 = %ca.metadata().sha256,
        key_source = ?ca.key_source(),
        "the proxy CA key was loaded from {}",
        ca.key_source().describe()
    );
    if let Err(error) = state.record_key_source(ca) {
        tracing::warn!(
            %error,
            "could not record where the proxy CA key came from; `ah health --proxy-state-dir` \
             cannot report a systemd credential"
        );
    }
}

/// A bound remote proxy listener.
pub struct RemoteProxyServer {
    listener: TcpListener,
    /// The plain-HTTP admin socket ([`RemoteProxyConfig::admin_listen`]).
    admin_listener: Option<TcpListener>,
    shared: Arc<Shared>,
    generated_ca: bool,
    ca_watch_interval: Option<Duration>,
    token_revalidate_interval: Option<Duration>,
}

impl RemoteProxyServer {
    /// Load (or, on first start, generate) the CA and bind the listener.
    pub async fn bind(config: RemoteProxyConfig) -> Result<Self, RemoteProxyError> {
        if config.public_names.is_empty() {
            return Err(RemoteProxyError::NoPublicNames);
        }
        if config.admin_listen.is_some() && !config.admin.is_enabled() {
            return Err(RemoteProxyError::AdminListenWithoutAuth);
        }
        crate::admin::validate_admin_listen(&config.admin, config.admin_listen)?;
        // The auth hosts' `--route` overrides point the proxy's discovery
        // fetches at simulated issuers too; nothing else goes to them.
        let auth_overrides: HashMap<String, String> = config
            .route_overrides
            .iter()
            .filter(|route| is_auth_host(&route.host))
            .map(|route| (route.host.clone(), route.upstream_base_url.clone()))
            .collect();
        let upstream_ca_pem = match &config.upstream_ca_cert_path {
            Some(path) => Some(std::fs::read(path).map_err(|error| {
                RemoteProxyError::Tls(anyhow!("read the upstream CA {}: {error}", path.display()))
            })?),
            None => None,
        };
        let issuers = IssuerUpstream::new(&auth_overrides, upstream_ca_pem.as_deref())
            .map_err(|error| RemoteProxyError::Tls(error.context("build the issuer client")))?;
        let settings = Settings {
            listen_addr: config.listen_addr,
            routes: remote_routes(&config.route_overrides)?,
            public_names: config.public_names,
            upstream_ca_cert_path: config.upstream_ca_cert_path,
            issuers: Arc::new(issuers),
        };
        let capture_root = config.state_dir.clone();
        let second_ca_key_store = config.ca_key_store.clone();
        let state = match config.ca_key_store {
            Some((store, file_fallback)) => {
                CaStateDir::new(config.state_dir).with_key_store(store, file_fallback)
            }
            None => CaStateDir::new(config.state_dir),
        }
        .with_systemd_credential(config.ca_key_credential);
        let (ca, generated_ca) = state.load_or_generate(&settings.public_names)?;
        report_key_source(&state, &ca);
        // The second, narrowly-scoped CA (decision Q113, "per-host CA
        // selection"): the same custody machinery (key store, key-file
        // fallback, atomic rotation) as the fleet CA above, under a sibling
        // directory, never the systemd credential (that is the fleet CA's
        // alone; decision Q62 names one credential, not two). A failure here
        // is logged and non-fatal: the fleet proxy still starts, and the
        // second CA's hosts are simply not routed
        // ([`Generation::build`]) until it is fixed.
        let second_ca = second_ca_state(&capture_root, second_ca_key_store)
            .load_or_generate(&[])
            .map(|(ca, _generated)| ca)
            .map_err(|error| {
                tracing::warn!(
                    %error,
                    "the second, narrowly-scoped proxy CA (decision Q113) could not be loaded or \
                     generated; its hosts are not routed until this is fixed"
                );
            })
            .ok();
        // After the CA load: that checked the state directory is private.
        let capture_sessions = Arc::new(
            CaptureSessions::open(&capture_root, config.capture_session_limits)
                .map_err(RemoteProxyError::CaptureLogs)?,
        );
        let accounts = Arc::new(RemoteAccounts {
            source: config.credentials.clone(),
            book: Arc::default(),
            sessions: capture_sessions.clone(),
            selection_turn: tokio::sync::Mutex::new(()),
            coordinator: super::switch_coordinator::SwitchCoordinator::default(),
            traffic: Default::default(),
            bindings: Default::default(),
            selection_counters: Default::default(),
            usage: std::sync::OnceLock::new(),
            context: std::sync::OnceLock::new(),
            cold_cache: open_cold_cache_feed(&capture_root),
            usage_metrics: Default::default(),
        });
        // Account health (decision Q95) is kept in the store's health file,
        // restored here so an unhealthy mark survives a restart, and read by
        // `ah credentials status` on this host.
        if let Some(dir) = config.credentials.health_store() {
            accounts.book.health().attach_store(dir);
        }
        // M6c: each account's plan, for the `plan` label of its token
        // counter, resolved once before the first request; every scrape
        // resolves it again (`RemoteStatus`). Without this a request served
        // before the first scrape would count as `unmapped`, leaving a stale
        // `unmapped` set of series beside the plan's after every restart.
        accounts.usage_metrics.set_plans(accounts.source.served_plan_tiers().await);
        let generation =
            Generation::build(ca, second_ca.as_ref(), &settings).map_err(RemoteProxyError::Tls)?;
        let listener = TcpListener::bind(config.listen_addr).await.map_err(|source| {
            RemoteProxyError::Bind {
                addr: config.listen_addr,
                source,
            }
        })?;
        let admin_listener = match config.admin_listen {
            Some(addr) => Some(
                TcpListener::bind(addr)
                    .await
                    .map_err(|source| RemoteProxyError::Bind { addr, source })?,
            ),
            None => None,
        };
        if config.admin.is_enabled() {
            crate::admin::warn_if_exposed(&config.admin, "serve-remote", &config.listen_addr);
        }
        if let Some(addr) = config.admin_listen {
            crate::admin::warn_if_exposed(&config.admin, "serve-remote --admin-listen", &addr);
        }
        Ok(Self {
            listener,
            admin_listener,
            shared: Arc::new(Shared {
                state,
                second_ca,
                settings,
                live_tokens: Arc::new(LiveTokens::new(config.verifier.clone())),
                kept_connections: KeptConnections::new(MAX_KEPT_CAPTURE_CONNECTIONS),
                limits: config.limits,
                pre_auth: Arc::new(tokio::sync::Semaphore::new(
                    config.limits.max_pre_auth_connections,
                )),
                open_requests: OpenRequests::new(
                    config.limits.max_open_requests,
                    config.limits.max_open_requests_per_device,
                ),
                verifier: config.verifier,
                capture_sessions,
                accounts,
                current: RwLock::new(Arc::new(generation)),
                ca_change_sink: std::sync::OnceLock::new(),
                admin: config.admin,
                loss: super::loss_metrics::LossFeed::default(),
                requests: Arc::new(RequestMetrics::new()),
            }),
            generated_ca,
            ca_watch_interval: config.ca_watch_interval,
            token_revalidate_interval: config.token_revalidate_interval,
        })
    }

    /// The bound address (useful after binding port 0).
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// The bound admin socket's address, with
    /// [`RemoteProxyConfig::admin_listen`].
    pub fn admin_local_addr(&self) -> Option<std::io::Result<SocketAddr>> {
        self.admin_listener.as_ref().map(TcpListener::local_addr)
    }

    /// The admin surface's status document now (what `GET
    /// /.well-known/agent-harbor/status` answers).
    pub async fn status(&self) -> RemoteStatus {
        let generation = self.shared.current();
        self.shared.status(&generation).await
    }

    /// Metadata of the CA currently in use.
    pub fn ca_metadata(&self) -> CaMetadata {
        self.shared.current().ca.metadata().clone()
    }

    /// Report the limit windows of every response the listener serves to
    /// `reporter` (sink (c): the server ingest, milestone AL17). Set once; a
    /// second call is ignored and returns `false`.
    pub fn set_limit_reporter(
        &self,
        reporter: Arc<dyn crate::account_limits::AccountLimitSink>,
    ) -> bool {
        self.shared.accounts.book.set_reporter(reporter)
    }

    /// Read the hub's limit history from `source` for the unspent-limits-loss
    /// counters (LOSS-AREQ1; `ah_llm_proxy_account_unspent_limit_loss_ratio_total`
    /// and `ah_llm_proxy_account_windows_ended_total`). Without it the
    /// families are exported empty. Set once; a second call is ignored and
    /// returns `false`.
    pub fn set_limit_history_source(
        &self,
        source: Arc<dyn ah_credentials::unspent_loss::LimitHistorySource>,
    ) -> bool {
        // The exported loss counters count the windows that end from now on,
        // starting at 0 (LOSS-AREQ7): this process starts counting here.
        self.shared.loss.count_from(chrono::Utc::now().timestamp_millis());
        self.shared.loss.set_history_source(source)
    }

    /// Emit the usage record of every inference request of a capture session,
    /// and a notice for every capture session opened, to `sink`
    /// (`super::usage_feed`, `specs/LLM-Request-Capture.md` LRC-AREQ1). Set
    /// once; a second call is ignored and returns `false`.
    pub fn set_usage_sink(&self, sink: Arc<dyn super::usage_feed::UsageSink>) -> bool {
        self.shared.accounts.usage.set(sink).is_ok()
    }

    /// Keep the latest request bodies of each capture session in memory and
    /// answer the hub's asks for a context breakdown with `holder`
    /// (`crate::context_breakdown`, `specs/LLM-Request-Capture.md`
    /// LRC-AREQ4): bodies are dropped when their capture session closes. Set
    /// once; a second call is ignored and returns `false`.
    pub fn set_context_holder(&self, holder: Arc<crate::context_breakdown::ContextHolder>) -> bool {
        let closed = Arc::clone(&holder);
        self.shared
            .capture_sessions
            .set_closed_observer(Arc::new(move |id: &str| closed.end_session(id)));
        self.shared.accounts.context.set(holder).is_ok()
    }

    /// Perform the operator's account switches the hub queues for this proxy
    /// (`super::switch_asks`, `specs/Remote-LLM-Proxy-Account-Selection.md`
    /// § Operator-initiated switch): poll `source` and answer on it. The task
    /// owns what it reads, so it outlives a call to [`Self::run`].
    pub fn start_switch_poller(
        &self,
        source: Arc<dyn super::switch_asks::SwitchAskSource>,
    ) -> tokio::task::JoinHandle<()> {
        super::switch_asks::SwitchAskPoller::start(Arc::clone(&self.shared.accounts), source)
    }

    /// The liveness check of the context breakdown poller: whether a capture
    /// session (held in memory here) is closed or past its limits, so the
    /// poller answers `session_ended` for it. Owns what it reads, so it
    /// outlives a call to [`Self::run`].
    pub fn capture_session_ended(&self) -> Arc<dyn Fn(&str) -> bool + Send + Sync> {
        let sessions = Arc::clone(&self.shared.capture_sessions);
        Arc::new(move |id: &str| sessions.is_ended_at(id, chrono::Utc::now()))
    }

    /// Check accounts that answered a `401` through `check`
    /// (Credential-Automation's account page; decision Q95, § The second
    /// channel). Without one, the persistence rule alone marks an account
    /// unhealthy. Set once; a second call is ignored and returns `false`.
    pub fn set_second_channel_check(
        &self,
        check: Arc<dyn ah_credentials::account_health::SecondChannelCheck>,
    ) -> bool {
        self.shared.accounts.book.health().set_second_channel(check)
    }

    /// Attach the credential shim of the capture session its endpoint names
    /// (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`): from then on
    /// a switch of that session reaches its agent through the agent's own
    /// login where the agent's measured strategy allows (M1), and by
    /// substitution otherwise. The transport that carries the channel (the
    /// device relay) attaches it once the shim connected and detaches it
    /// when the channel closes. Returns whether an earlier channel of the
    /// session was replaced.
    pub fn attach_credential_shim(
        &self,
        channel: ah_credentials::switch_shim::SharedShimChannel,
    ) -> bool {
        self.shared.accounts.coordinator.attach(channel)
    }

    /// Detach the credential shim of `capture_session_id`; its switches are
    /// substituted again. Returns whether one was attached.
    pub fn detach_credential_shim(&self, capture_session_id: &str) -> bool {
        self.shared.accounts.coordinator.detach(capture_session_id)
    }

    /// Hand every CA the listener serves to `sink`: the current one now, and
    /// each one a rotation reload switches to. Set once; a second call is
    /// ignored and returns `false`.
    pub fn set_ca_change_sink(&self, sink: Arc<dyn CaChangeSink>) -> bool {
        if self.shared.ca_change_sink.set(sink.clone()).is_err() {
            return false;
        }
        sink.ca_changed(self.shared.current().ca.metadata());
        true
    }

    /// Whether [`RemoteProxyServer::bind`] generated the CA (first start).
    pub fn generated_ca(&self) -> bool {
        self.generated_ca
    }

    /// Accept and serve connections until the task is cancelled.
    pub async fn run(self) -> anyhow::Result<()> {
        // Background tasks end with the listener (the handles abort on drop).
        let _admin = self.admin_listener.map(|listener| {
            let shared = self.shared.clone();
            AbortOnDrop(tokio::spawn(async move {
                loop {
                    let (stream, peer) = match listener.accept().await {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            tracing::warn!(%error, "admin accept failed");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    };
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        if let Err(error) = handle_admin_connection(shared, stream, peer).await {
                            tracing::debug!(%peer, error = %format!("{error:#}"), "admin connection ended with an error");
                        }
                    });
                }
            }))
        });
        let _ca_watch = self.ca_watch_interval.map(|interval| {
            let shared = self.shared.clone();
            AbortOnDrop(tokio::spawn(async move {
                let mut ticks = tokio::time::interval(interval);
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    // Reloads (and notifies the CA change sink) when
                    // `ca.json` changed.
                    shared.generation();
                }
            }))
        });
        let _revalidate = self.token_revalidate_interval.map(|interval| {
            let shared = self.shared.clone();
            AbortOnDrop(tokio::spawn(async move {
                let mut ticks = tokio::time::interval(interval);
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    revalidate_live_tokens(&shared).await;
                }
            }))
        });
        // Decision Q86: this proxy's live sessions per account reach every
        // other device (through the limit reporter, the server's ingest) as
        // `load` reports, checked every minute.
        let _load_reports = {
            let accounts = self.shared.accounts.clone();
            AbortOnDrop(tokio::spawn(async move {
                let mut schedule = ah_account_limits::LoadReportSchedule::new();
                let mut ticks = tokio::time::interval(Duration::from_secs(60));
                ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    ticks.tick().await;
                    accounts.report_load(&mut schedule).await;
                }
            }))
        };
        // RLP-AREQ7: the accounts their organization refuses are re-checked
        // until their access returns. A failure to build the client is
        // logged and non-fatal: the marks then stand until an operator
        // verifies the accounts.
        let _rechecks = match super::recheck::OrganizationRefusalRechecker::new(
            self.shared.accounts.clone(),
            &self.shared.settings.routes,
            self.shared.settings.upstream_ca_cert_path.as_deref(),
        ) {
            Ok(rechecker) => Some(AbortOnDrop(tokio::spawn(
                rechecker.run(ah_credentials::account_health::recheck_poll_interval()),
            ))),
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "cannot build the organization-refusal re-check client; refused accounts \
                     are not re-checked"
                );
                None
            }
        };
        loop {
            let (stream, peer) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    // Transient (for example EMFILE): keep serving.
                    tracing::warn!(%error, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            // A connection is held unauthenticated only while a slot is
            // free; past the bound it is closed at once, before its TLS
            // handshake (module documentation, "Bounds").
            let Ok(pre_auth) = Arc::clone(&self.shared.pre_auth).try_acquire_owned() else {
                tracing::debug!(%peer, "every unauthenticated connection slot is held; closing");
                drop(stream);
                continue;
            };
            let shared = self.shared.clone();
            tokio::spawn(async move {
                if let Err(error) = handle_connection(shared, stream, peer, pre_auth).await {
                    tracing::debug!(%peer, error = %format!("{error:#}"), "remote proxy connection ended with an error");
                }
            });
        }
    }
}

async fn handle_connection(
    shared: Arc<Shared>,
    stream: TcpStream,
    peer: SocketAddr,
    pre_auth: tokio::sync::OwnedSemaphorePermit,
) -> anyhow::Result<()> {
    // Held until the first request is authenticated.
    let mut pre_auth = Some(pre_auth);
    let generation = shared.generation();
    let limits = shared.limits;
    let tls = tokio::time::timeout(
        limits.tls_handshake_timeout,
        generation.listener_acceptor.accept(stream),
    )
    .await
    .map_err(|_| anyhow!("listener TLS handshake timed out"))?
    .context("listener TLS handshake")?;
    // Each answer's status is read as it is written, for the request
    // accounting (`super::request_metrics`).
    let mut tls = Answered::new(tls);

    // One request per connection, except that a capture-records read which
    // asks for it is answered keep-alive and the connection then carries the
    // device's next request (`CAPTURE_READ_KEEP_ALIVE`). Each request on it
    // goes through every check below again, its token included, so a
    // connection kept alive grants nothing a new one would not. Every other
    // answer closes the connection, as it always did.
    let mut kept_alive = false;
    // This connection's keep-alive slot, held from its first keep-alive
    // answer until it closes.
    let mut kept_slot = None;
    loop {
        // The head and the body share one deadline. Only the head is read before
        // the token is checked, so an unauthenticated client cannot make the
        // proxy buffer a request body. On a connection kept alive the deadline
        // also bounds the wait for the next request, and running out of it, or
        // the device closing, ends the connection without an answer.
        // A new connection's head, read before its token is checked, has a
        // shorter deadline of its own (module documentation, "Bounds").
        let now = tokio::time::Instant::now();
        let (head_deadline, read_deadline) = if kept_alive {
            (now + CAPTURE_READ_KEEP_ALIVE, now + CAPTURE_READ_KEEP_ALIVE)
        } else {
            let read_deadline = now + limits.request_read_timeout;
            (
                read_deadline.min(now + limits.request_head_timeout),
                read_deadline,
            )
        };
        let read = tokio::time::timeout_at(head_deadline, read_http11_head(&mut tls)).await;
        let head = if kept_alive {
            match read {
                Ok(Ok(head)) => head,
                _ => return Ok(()),
            }
        } else {
            // A head that cannot be read is still answered (`400`, `408`),
            // and counted with no route, method or credential.
            let _unread = read.as_ref().map_or(true, Result::is_err).then(|| {
                let record = shared.requests.begin("", Route::UNMATCHED, CredentialKind::None);
                tls.watch(&record);
                record
            });
            request_read_step(&mut tls, read).await?
        };

        // In flight from here until this request's answer ends (an open
        // tunnel or shim link: until it closes), then counted.
        let route = listener_route(&head.method, &head.target);
        let credential_kind = CredentialKind::of_request(route, &head.headers);
        let _request = shared.requests.begin(&head.method, route, credential_kind);
        tls.watch(&_request);

        // The admin surface: decided by the admin authentication alone, never
        // by the device verifier (module documentation, "The admin surface").
        if let Some(route) = AdminRoute::of_well_known_target(&head.target) {
            return serve_admin_route(&shared, &generation, &mut tls, &head, route, peer, false)
                .await;
        }

        // Public, token-free: the CA certificate and its metadata. Never the key.
        if head.method.eq_ignore_ascii_case("GET") {
            if head.target == WELL_KNOWN_CA_PEM {
                let body = generation.ca.cert_pem().as_bytes();
                return respond(
                    &mut tls,
                    200,
                    "OK",
                    &[("content-type", "application/x-pem-file")],
                    body,
                )
                .await;
            }
            if head.target == WELL_KNOWN_CA_JSON {
                return respond(
                    &mut tls,
                    200,
                    "OK",
                    &[("content-type", "application/json")],
                    &generation.ca_json,
                )
                .await;
            }
        }

        // An admin token never launches or carries a session, even when an
        // operator listed the same value as a device token; it is refused before
        // the device verifier (or the server's introspection) ever sees it.
        if shared.admin.headers_carry_admin_token(
            head.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
        ) {
            // Which endpoint and which header, so a local caller holding the
            // wrong token can be found (it is counted under the same route
            // and credential kind, with its 4xx).
            let header = head
                .headers
                .iter()
                .find(|(name, value)| {
                    shared
                        .admin
                        .headers_carry_admin_token(std::iter::once((name.as_str(), value.as_str())))
                })
                .map_or("unknown", |(name, _)| {
                    if name.eq_ignore_ascii_case("proxy-authorization") {
                        "proxy-authorization"
                    } else {
                        "authorization"
                    }
                });
            tracing::warn!(
                %peer,
                route,
                method = super::request_metrics::method_label(&head.method),
                credential_kind = credential_kind.as_str(),
                header,
                "refused an admin token presented to a device endpoint"
            );
            return respond_admin_refusal(
                &mut tls,
                &AdminRefusal::admin_token_on_session_endpoint(),
            )
            .await;
        }

        // Everything else is authenticated before its body is read and before
        // any route lookup or dial.
        let device = match authenticate(shared.verifier.as_ref(), &head.headers).await {
            Ok(device) => device,
            Err(failure) => {
                if matches!(failure, AuthFailure::Unavailable) {
                    // The verifier could not decide: not the client's fault, and
                    // the verifier's own failure is already logged at WARN.
                    tracing::info!(%peer, reason = failure.code(), "refused a request while the verifier is unavailable");
                } else {
                    // specs/Fleet-Observability.md § 3.5: the token did not resolve
                    // to a device, so the refusal names a prefix of its digest.
                    let token_sha256 = proxy_credentials(&head.headers)
                        .ok()
                        .map(|credentials| credentials.token.sha256_hex());
                    crate::log_events::log_request_refused(
                        &peer,
                        failure.code(),
                        token_sha256.as_deref().map_or(
                            crate::log_events::RefusedClient::NoCredential,
                            crate::log_events::RefusedClient::CredentialSha256,
                        ),
                    );
                }
                if let AuthFailure::Rejected(rejection) = &failure {
                    // The token is revoked, expired or unknown now: whatever was
                    // issued under it stops (module documentation, "Revocation").
                    if let Ok(credentials) = proxy_credentials(&head.headers) {
                        end_token(
                            &shared,
                            &credentials.token.sha256_hex(),
                            rejection_reason(*rejection),
                        );
                    }
                }
                return respond_auth_failure(&mut tls, &failure).await;
            }
        };
        // Authenticated: the connection no longer counts against the
        // unauthenticated bound, and its request takes an open-request slot
        // instead, held until the request (an open tunnel: the tunnel) ends.
        drop(pre_auth.take());
        let Some(_open_slot) = shared.open_requests.try_open(&device.identity.device_id) else {
            tracing::info!(
                %peer,
                device_id = %device.identity.device_id,
                code = TOO_MANY_OPEN_REQUESTS,
                "refused a request over the open-request bound"
            );
            return Refusal {
                status: 503,
                reason: "Service Unavailable",
                code: TOO_MANY_OPEN_REQUESTS,
                message: "too many requests of this device, or of all devices, are open on this \
                          proxy; retry once one has ended"
                    .to_string(),
                retry_after_secs: Some(1),
                deferral: None,
            }
            .send(&mut tls)
            .await;
        };
        // Held for the connection's lifetime, so the revalidation task can ask
        // about this token again while its tunnel is open, and can close the
        // connection when the token is rejected.
        let live = proxy_credentials(&head.headers)
            .ok()
            .map(|credentials| shared.live_tokens.register(credentials.token));
        let ended = live.as_ref().map(|live| live.ended.clone());
        // Counted as in flight until the request (an open tunnel: the tunnel)
        // ends.
        let _in_flight = shared.accounts.traffic.in_flight();
        tracing::debug!(%peer, device_id = %device.identity.device_id, method = %head.method, "authenticated request");

        let serve = async {
            let read =
                tokio::time::timeout_at(read_deadline, read_http11_body(&mut tls, head)).await;
            let request = request_read_step(&mut tls, read).await?;
            if request.target == WELL_KNOWN_CAPTURE_SESSIONS {
                serve_capture_session_request(&shared, &generation, &mut tls, &request, &device)
                    .await?;
            } else if let Some((id, after)) = capture_requests_route(&request.target) {
                // Kept only when asked, and only while a slot is free; otherwise
                // answered and closed, as every read was before keep-alive.
                let keep_alive = asks_keep_alive(&request.headers)
                    && (kept_slot.is_some()
                        || {
                            kept_slot = shared.kept_connections.try_keep();
                            if kept_slot.is_none() {
                                tracing::debug!(%peer, "every keep-alive slot is held; closing after this read");
                            }
                            kept_slot.is_some()
                        });
                return serve_capture_requests(
                    &shared, &mut tls, &request, &device, id, after, keep_alive,
                )
                .await;
            } else if request.target == super::shim_link::CREDENTIAL_SHIM_PATH {
                serve_credential_shim(&shared, &mut tls, &request, &device).await?;
            } else if request.method.eq_ignore_ascii_case("CONNECT") {
                serve_connect(&shared, &generation, &mut tls, &request, &device).await?;
            } else {
                serve_base_url(&shared, &generation, &mut tls, request, &device).await?;
            }
            anyhow::Ok(false)
        };
        // A rejection of the token (at revalidation, or another connection's
        // admission) closes this connection, whatever it is doing.
        let keep_alive = tokio::select! {
            biased;
            () = async {
                match &ended {
                    Some(ended) => ended.cancelled().await,
                    None => std::future::pending().await,
                }
            } => {
                tracing::info!(
                    %peer,
                    device_id = %device.identity.device_id,
                    "closed a connection whose device token is no longer accepted"
                );
                return Ok(());
            }
            served = serve => served?,
        };
        if !keep_alive {
            return Ok(());
        }
        kept_alive = true;
    }
}

/// The route template of a request to the main listener, for the request
/// accounting (`super::request_metrics`). It mirrors [`handle_connection`]'s
/// dispatch, in its order, so a request is labelled with the route that
/// answers it; a target nothing serves is [`Route::UNMATCHED`].
fn listener_route(method: &str, target: &str) -> &'static str {
    if let Some(route) = AdminRoute::of_well_known_target(target) {
        return match route {
            AdminRoute::Health => Route::HEALTH,
            AdminRoute::Status => Route::STATUS,
            AdminRoute::Metrics => Route::METRICS,
        };
    }
    if method.eq_ignore_ascii_case("GET") {
        if target == WELL_KNOWN_CA_PEM {
            return Route::CA_PEM;
        }
        if target == WELL_KNOWN_CA_JSON {
            return Route::CA_JSON;
        }
    }
    if target == WELL_KNOWN_CAPTURE_SESSIONS {
        Route::CAPTURE_SESSIONS
    } else if capture_requests_route(target).is_some() {
        Route::CAPTURE_REQUESTS
    } else if target == super::shim_link::CREDENTIAL_SHIM_PATH {
        Route::CREDENTIAL_SHIM
    } else if method.eq_ignore_ascii_case("CONNECT") {
        Route::CONNECT
    } else if split_provider_prefix(target).is_some() {
        Route::BASE_URL
    } else {
        Route::UNMATCHED
    }
}

/// The route template of a request to the admin socket, in the spelling it
/// used ([`handle_admin_connection`]).
fn admin_socket_route(target: &str) -> &'static str {
    let well_known = target.starts_with("/.well-known/");
    match (AdminRoute::of_target(target), well_known) {
        (Some(AdminRoute::Health), true) => Route::HEALTH,
        (Some(AdminRoute::Status), true) => Route::STATUS,
        (Some(AdminRoute::Metrics), true) => Route::METRICS,
        (Some(AdminRoute::Health), false) => Route::SHORT_HEALTH,
        (Some(AdminRoute::Status), false) => Route::SHORT_STATUS,
        (Some(AdminRoute::Metrics), false) => Route::SHORT_METRICS,
        (None, _) => Route::UNMATCHED,
    }
}

/// Whether a request asks for its connection to be kept alive: a
/// `Connection` header naming `keep-alive`
/// (<https://www.rfc-editor.org/rfc/rfc9112#section-9.3>). HTTP/1.1 keeps a
/// connection by default, but this server has always closed after one
/// answer and a client may read a body to the end of the connection, so it
/// keeps one only when asked.
fn asks_keep_alive(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| value.split(','))
        .any(|option| option.trim().eq_ignore_ascii_case("keep-alive"))
}

/// Serve one plain-HTTP connection of the admin socket: its admin routes in
/// either spelling, `404` for anything else.
async fn handle_admin_connection(
    shared: Arc<Shared>,
    stream: TcpStream,
    peer: SocketAddr,
) -> anyhow::Result<()> {
    let mut stream = Answered::new(stream);
    let read =
        tokio::time::timeout(ADMIN_REQUEST_READ_TIMEOUT, read_http11_head(&mut stream)).await;
    let _unread = read.as_ref().map_or(true, Result::is_err).then(|| {
        let record = shared.requests.begin("", Route::UNMATCHED, CredentialKind::None);
        stream.watch(&record);
        record
    });
    let head = request_read_step(&mut stream, read).await?;
    let route = admin_socket_route(&head.target);
    let _request = shared.requests.begin(
        &head.method,
        route,
        CredentialKind::of_request(route, &head.headers),
    );
    stream.watch(&_request);
    let generation = shared.generation();
    match AdminRoute::of_target(&head.target) {
        Some(route) => {
            serve_admin_route(&shared, &generation, &mut stream, &head, route, peer, true).await
        }
        None => {
            respond(
                &mut stream,
                404,
                "Not Found",
                &[],
                b"the admin socket serves /health, /status and /metrics only",
            )
            .await
        }
    }
}

/// Answer an admin route: liveness for anyone, the status and the metrics
/// only for what the admin authentication grants. The request body is never
/// read.
async fn serve_admin_route<S>(
    shared: &Shared,
    generation: &Generation,
    stream: &mut S,
    head: &Http11RequestHead,
    route: AdminRoute,
    peer: SocketAddr,
    on_admin_socket: bool,
) -> anyhow::Result<()>
where
    S: AsyncWrite + Unpin,
{
    if !head.method.eq_ignore_ascii_case("GET") {
        return respond(
            stream,
            405,
            "Method Not Allowed",
            &[("allow", "GET")],
            b"the admin surface answers GET only",
        )
        .await;
    }
    if route == AdminRoute::Health {
        let body = super::observability::health_body(generation.ca.metadata());
        return respond(
            stream,
            200,
            "OK",
            &[("content-type", "application/json")],
            &body,
        )
        .await;
    }
    let access = shared.admin.check_on(
        on_admin_socket,
        head.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
    );
    if let Some(refusal) = access.refusal() {
        tracing::info!(%peer, code = refusal.code, ?route, "refused an admin request");
        return respond_admin_refusal(stream, &refusal).await;
    }
    tracing::debug!(%peer, ?route, ?access, "serving an admin request");
    let status = shared.status(generation).await;
    match route {
        AdminRoute::Metrics => {
            let mut body = super::observability::render_metrics(&status);
            shared.requests.render(&mut body);
            respond(
                stream,
                200,
                "OK",
                &[("content-type", PROMETHEUS_CONTENT_TYPE)],
                body.as_bytes(),
            )
            .await
        }
        _ => {
            let body = serde_json::to_vec_pretty(&status).context("serialise the status")?;
            respond(
                stream,
                200,
                "OK",
                &[("content-type", "application/json")],
                &body,
            )
            .await
        }
    }
}

/// Write an admin refusal (its JSON body, and its challenge on a `401`).
async fn respond_admin_refusal<W>(writer: &mut W, refusal: &AdminRefusal) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut headers = vec![("content-type", "application/json")];
    if let Some(challenge) = &refusal.www_authenticate {
        headers.push(("www-authenticate", challenge.as_str()));
    }
    respond(
        writer,
        refusal.status,
        refusal.reason,
        &headers,
        &refusal.body(),
    )
    .await
}

/// Why a token's capture sessions are closed.
fn rejection_reason(rejection: TokenRejection) -> &'static str {
    match rejection {
        TokenRejection::Revoked => "device token revoked",
        TokenRejection::Expired => "device token expired",
        TokenRejection::Unknown => "device token unknown",
    }
}

/// End a token that may no longer carry requests: close the capture
/// sessions issued under it (`reason` is recorded in each session's close
/// marker) and every connection open under it, its tunnels included.
fn end_token(shared: &Shared, token_sha256: &str, reason: &'static str) {
    let closed = shared.capture_sessions.close_bound_to_token(token_sha256, reason);
    if closed > 0 {
        tracing::info!(
            closed,
            reason,
            "closed the capture sessions of a device token that is no longer accepted"
        );
    }
    let connections = shared.live_tokens.end(token_sha256);
    if connections > 0 {
        tracing::info!(
            connections,
            reason,
            "closing the open connections of a device token that is no longer accepted"
        );
    }
}

/// Ask the verifier about every token an open connection holds, past its
/// positive cache ([`DeviceTokenVerifier::verify_fresh`]), so a revocation is
/// seen at the next revalidation. A rejection (revoked, expired, unknown)
/// closes the token's capture sessions and its open connections
/// ([`end_token`]). A verifier that
/// cannot decide closes nothing (decision Q117: only the server's answer
/// ends a token). The server verifier already answers from a token's last
/// good answer while the server does not answer, so an error here means it
/// never accepted the token, which an open connection's token always was;
/// it is logged and the token is asked about again at the next tick.
async fn revalidate_live_tokens(shared: &Shared) {
    let live = shared.live_tokens.snapshot();
    tracing::trace!(
        tokens = live.len(),
        "revalidating the device tokens of open connections"
    );
    for (digest, token) in live {
        let verdict = shared.verifier.verify_fresh(&token).await;
        if let Err(error) = &verdict {
            tracing::warn!(
                %error,
                "cannot revalidate an open connection's device token; its capture sessions stay \
                 open until the server answers (decision Q117)"
            );
        }
        if let Some(reason) = revalidation_close_reason(&verdict) {
            end_token(shared, &digest, reason);
        }
    }
}

/// Why revalidation closes a token's capture sessions: only a rejection
/// (decision Q117); an acceptance and a verifier that cannot decide close
/// nothing.
fn revalidation_close_reason(
    verdict: &Result<TokenVerdict, super::auth::VerifierError>,
) -> Option<&'static str> {
    match verdict {
        Ok(TokenVerdict::Rejected(rejection)) => Some(rejection_reason(*rejection)),
        Ok(TokenVerdict::Accepted(_)) | Err(_) => None,
    }
}

/// Aborts a background task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A refusal answered with a JSON error body.
struct Refusal {
    status: u16,
    reason: &'static str,
    code: &'static str,
    message: String,
    /// `Retry-After`, in seconds.
    retry_after_secs: Option<u64>,
    /// `retry_after_ms` and `cause` of a `409 remote_proxy_admission_deferred`,
    /// added to the body.
    deferral: Option<(u64, &'static str)>,
}

impl Refusal {
    fn injection(error: &InjectionError) -> Self {
        let status = error.http_status();
        Self {
            status,
            reason: match status {
                503 => "Service Unavailable",
                403 => "Forbidden",
                409 => "Conflict",
                _ => "Bad Gateway",
            },
            code: error.code(),
            message: error.to_string(),
            retry_after_secs: error.retry_after_secs(),
            deferral: error.deferral(),
        }
    }

    fn capture_session(error: &CaptureSessionError) -> Self {
        let (status, reason) = match error {
            CaptureSessionError::InvalidRequest(_) | CaptureSessionError::UnknownStrategy(_) => {
                (400, "Bad Request")
            }
            CaptureSessionError::Rejected | CaptureSessionError::Expired => (403, "Forbidden"),
            CaptureSessionError::Storage(_) => (503, "Service Unavailable"),
        };
        Self {
            status,
            reason,
            code: error.code(),
            message: error.to_string(),
            retry_after_secs: None,
            deferral: None,
        }
    }

    async fn send<W>(&self, writer: &mut W) -> anyhow::Result<()>
    where
        W: AsyncWrite + Unpin,
    {
        let mut body = serde_json::json!({ "error": self.code, "message": self.message });
        if let Some((retry_after_ms, cause)) = self.deferral {
            body["retry_after_ms"] = retry_after_ms.into();
            body["cause"] = cause.into();
        }
        let body = body.to_string();
        let retry_after = self.retry_after_secs.map(|seconds| seconds.to_string());
        let mut headers = vec![("content-type", "application/json")];
        if let Some(seconds) = &retry_after {
            headers.push(("retry-after", seconds.as_str()));
        }
        respond(writer, self.status, self.reason, &headers, body.as_bytes()).await
    }
}

/// The capture session a proxied request of `device` names, bound to the
/// device and its token.
fn bound_session(
    shared: &Shared,
    device: &AuthenticatedDevice,
) -> Result<Arc<super::capture::CaptureSession>, Refusal> {
    let Some(session_id) = device.capture_session_id.as_deref() else {
        tracing::info!(
            device_id = %device.identity.device_id,
            code = "remote_proxy_capture_session_required",
            "refused a request that names no capture session"
        );
        return Err(Refusal {
            status: 403,
            reason: "Forbidden",
            code: "remote_proxy_capture_session_required",
            message: "proxied requests must name a capture session issued to this device \
                      (Proxy-Authorization: Basic base64(<capture-session-id>:<token>))"
                .to_string(),
            retry_after_secs: None,
            deferral: None,
        });
    };
    shared.capture_sessions.bind(session_id, device).map_err(|error| {
        // The id, so the refusal can be matched to the session's close; only
        // in canonical form, since the device chose these bytes.
        let capture_session_id = uuid::Uuid::parse_str(session_id)
            .map(|id| id.hyphenated().to_string())
            .unwrap_or_else(|_| "<not a capture session id>".to_string());
        tracing::info!(
            device_id = %device.identity.device_id,
            %capture_session_id,
            code = error.code(),
            "refused a request naming an unusable capture session"
        );
        Refusal::capture_session(&error)
    })
}

/// The refusal of a login or a `CONNECT` that needs `host` (its
/// placeholder's token endpoint host, agy's identity host, or a provider host
/// that joined the intercepted set later, such as agy's Remote Agents host,
/// RLP-AREQ9) while the CA does not permit it (decision Q26, per host).
fn ca_rotation_required(host: &str) -> Refusal {
    Refusal {
        status: 502,
        reason: "Bad Gateway",
        code: CA_ROTATION_REQUIRED,
        message: format!(
            "the remote LLM proxy's CA does not permit {host}, which the selected login needs \
             (a host that joined the intercepted set after this CA was generated), so it cannot \
             be served; run `llm-api-proxy serve-remote rotate-ca` on the proxy host, then \
             launch again"
        ),
        retry_after_secs: None,
        deferral: None,
    }
}

/// The request hooks for a connection of `device` to `host`: on an auth
/// host the proxy's own answers ([`AuthHostHooks`]), on a provider host the
/// upstream injection ([`connection_injection`]).
async fn connection_hooks(
    shared: &Shared,
    generation: &Generation,
    device: &AuthenticatedDevice,
    host: &str,
) -> Result<Arc<dyn crate::mitm::UpstreamRequestHooks>, Refusal> {
    if !generation.host_permitted(host) {
        return Err(ca_rotation_required(host));
    }
    if is_auth_host(host) {
        let session = bound_session(shared, device)?;
        return Ok(Arc::new(AuthHostHooks::new(
            session,
            shared.accounts.clone(),
            device.identity.device_id.clone(),
            shared.settings.issuers.clone(),
        )));
    }
    let injection: Arc<dyn crate::mitm::UpstreamRequestHooks> =
        connection_injection(shared, device, host).await?;
    Ok(injection)
}

/// The upstream injection for a connection of `device` to `host`: its
/// capture session, and the session's account resolved to a credential that
/// belongs to `host`. Nothing upstream is touched.
async fn connection_injection(
    shared: &Shared,
    device: &AuthenticatedDevice,
    host: &str,
) -> Result<Arc<ConnectionInjection>, Refusal> {
    let session = bound_session(shared, device)?;
    let refuse = |error: InjectionError| {
        tracing::info!(
            device_id = %device.identity.device_id,
            ah_session_id = %session.ah_session_id(),
            capture_session_id = %session.id(),
            code = error.code(),
            error = %error,
            "refused a request: no upstream credential"
        );
        Refusal::injection(&error)
    };
    // A host no stored credential belongs to: nothing to present, and the
    // agent's own credential is never forwarded instead.
    if !has_injection_rule(host) {
        return Err(refuse(InjectionError::NoInjectionRule {
            host: host.to_string(),
        }));
    }
    let credential = shared.accounts.credential_for(&session).await.map_err(refuse)?;
    if !credential.serves_host(host) {
        return Err(refuse(InjectionError::HostNotServed {
            account: credential.account_name().to_string(),
            host: host.to_string(),
        }));
    }
    Ok(Arc::new(ConnectionInjection::new(
        credential,
        session.clone(),
        shared.accounts.clone(),
    )))
}

/// Answer `POST /.well-known/agent-harbor/capture-sessions`: validate the
/// selection, check it resolves to a credential now (so a launch fails
/// before its agent starts rather than on its first request), and issue a
/// session bound to the device and token.
///
/// For a login this host holds, the answer carries the `placeholder`
/// descriptor the device writes its agent's placeholder login from, and the
/// session is refused with [`CA_ROTATION_REQUIRED`] while the CA does not
/// permit the auth hosts the agent's own refresh would reach.
async fn serve_capture_session_request<S>(
    shared: &Shared,
    generation: &Generation,
    mut stream: S,
    request: &RawHttpRequest,
    device: &AuthenticatedDevice,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + AsyncWrite + Unpin,
{
    if !request.method.eq_ignore_ascii_case("POST") {
        return respond(
            &mut stream,
            405,
            "Method Not Allowed",
            &[("allow", "POST")],
            b"capture sessions are created with POST",
        )
        .await;
    }
    let parsed = CaptureSessions::parse_request(&request.body)
        .and_then(|body| CaptureSessions::selection_of(&body).map(|selection| (body, selection)));
    let (body, selection) = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            // No AH session id is taken from a body refused as invalid; the
            // device is authenticated (spec § Affinity, the operator's log).
            tracing::info!(
                device_id = %device.identity.device_id,
                code = error.code(),
                error = %error,
                "refused a capture session: invalid request"
            );
            return Refusal::capture_session(&error).send(&mut stream).await;
        }
    };
    // The account: named, the session's affinity, or the proxy host's
    // selection (`specs/Remote-LLM-Proxy-Account-Selection.md`). An unnamed
    // choice reads the live load, so it is serialized with the issue that
    // adds to it: concurrent openings see each other's sessions and the
    // per-account cap holds under concurrency, not only between sequential
    // openings. A named account reads no load and takes no turn.
    let selection_turn = match body.account {
        None => Some(shared.accounts.selection_turn.lock().await),
        Some(_) => None,
    };
    let selected = match shared.accounts.select_for(&body, selection.agent).await {
        Ok(selected) => selected,
        Err(error) => {
            tracing::info!(
                device_id = %device.identity.device_id,
                ah_session_id = %body.ah_session_id,
                agent = %selection.agent.cli_arg(),
                code = error.code(),
                error = %error,
                "refused a capture session: no upstream credential"
            );
            return Refusal::injection(&error).send(&mut stream).await;
        }
    };
    let credential = selected.credential;
    let decision = selected.decision;
    let placeholder = credential.placeholder().cloned();
    if let Some(missing) = placeholder.as_ref().and_then(|placeholder| {
        placeholder
            .proxy_hosts()
            .into_iter()
            .find(|host| !generation.host_permitted(host))
    }) {
        tracing::warn!(
            device_id = %device.identity.device_id,
            ah_session_id = %body.ah_session_id,
            agent = %selection.agent.cli_arg(),
            account = %credential.account_name(),
            host = missing,
            code = CA_ROTATION_REQUIRED,
            "refused a capture session: the CA predates a host the login needs"
        );
        return ca_rotation_required(missing).send(&mut stream).await;
    }
    let account = credential.account_name().to_string();
    let session = match shared.capture_sessions.issue(device, &body, &account, decision.reason) {
        Ok(session) => session,
        Err(error) => {
            tracing::warn!(
                device_id = %device.identity.device_id,
                ah_session_id = %body.ah_session_id,
                code = error.code(),
                %error,
                "cannot issue a capture session"
            );
            return Refusal::capture_session(&error).send(&mut stream).await;
        }
    };
    // Decision Q34: the AH session's next capture session (a relay that
    // reopens one, crash restore, `switch-os`) lands on the same account.
    shared
        .capture_sessions
        .record_affinity(selection.agent, &body.ah_session_id, &account);
    drop(selection_turn);
    // `MAS-AREQ7`: count the binding by decision reason and the days to its
    // account's weekly reset, and record it as the account's latest binding.
    shared.accounts.record_binding(&credential, &decision).await;
    session.record_event(&AccountEventLine {
        at: chrono::Utc::now(),
        event: "account_selected".to_string(),
        account: account.clone(),
        from_account: None,
        reason: decision.reason.as_str().to_string(),
        reset_at_ms: None,
        wait_seconds: None,
    });
    let record = session.record();
    tracing::info!(
        device_id = %record.device_id,
        ah_session_id = %record.ah_session_id,
        capture_session_id = %record.capture_session_id,
        agent = %record.agent,
        account = %account,
        selection_reason = %decision.reason.as_str(),
        placeholder = placeholder.as_ref().map(|placeholder| placeholder.shape()).unwrap_or("none"),
        "issued capture session"
    );
    // LRC-AREQ1: the hub serves the session's usage stream from now on, so
    // the device can subscribe before the first request completes.
    if let Some(usage) = shared.accounts.usage.get() {
        usage.emit(super::usage_feed::usage_item(&record, None));
    }
    let issued = CaptureSessionIssued {
        capture_session_id: record.capture_session_id.clone(),
        ah_session_id: record.ah_session_id.clone(),
        agent: record.agent.clone(),
        account: record.account.clone(),
        selection_reason: Some(decision.reason.as_str().to_string()),
        created_at: record.created_at,
        placeholder,
    };
    let body = serde_json::to_vec(&issued).context("serialise capture session")?;
    respond(
        &mut stream,
        201,
        "Created",
        &[("content-type", "application/json")],
        &body,
    )
    .await
}

/// The capture session id and `after` of a
/// `/.well-known/agent-harbor/capture-sessions/{id}/requests[?after=N]`
/// target (`specs/LLM-Traffic-Sources.md` § "Proxy capture records"), or
/// `None` for any other target. An `after` that is not a number is `0`
/// rather than a refusal: the answer then starts at the first record, which
/// a reader that deduplicates by `seq` handles.
fn capture_requests_route(target: &str) -> Option<(&str, u64)> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let id = path
        .strip_prefix(WELL_KNOWN_CAPTURE_SESSIONS)?
        .strip_prefix('/')?
        .strip_suffix("/requests")?;
    if id.is_empty() || id.contains('/') {
        return None;
    }
    let after = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("after="))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    Some((id, after))
}

/// Answer `GET /.well-known/agent-harbor/capture-sessions/{id}/requests`: the
/// session's request records after `after`, to the device and token it was
/// issued under only ([`CaptureSessions::read_requests`]). The device
/// delivers them into the session's events, which is how a hub that cannot
/// read this host's files shows them.
///
/// With `keep_alive`, a page is answered `connection: keep-alive` and the
/// connection stays open; returns whether it did. A refusal always closes.
async fn serve_capture_requests<S>(
    shared: &Shared,
    mut stream: S,
    request: &RawHttpRequest,
    device: &AuthenticatedDevice,
    id: &str,
    after: u64,
    keep_alive: bool,
) -> anyhow::Result<bool>
where
    S: tokio::io::AsyncRead + AsyncWrite + Unpin,
{
    if !request.method.eq_ignore_ascii_case("GET") {
        respond(
            &mut stream,
            405,
            "Method Not Allowed",
            &[("allow", "GET")],
            b"capture-session request records are read with GET",
        )
        .await?;
        return Ok(false);
    }
    // The log is read from disk: off the async workers, so a long log does
    // not stall the connections sharing them.
    let sessions = Arc::clone(&shared.capture_sessions);
    let (read_id, read_device) = (id.to_string(), device.clone());
    let read = tokio::task::spawn_blocking(move || {
        sessions.read_requests(
            &read_id,
            &read_device,
            after,
            super::capture::MAX_REQUEST_RECORDS_PER_PAGE,
        )
    })
    .await
    .unwrap_or_else(|join| {
        Err(super::capture::CaptureSessionError::Storage(
            std::io::Error::other(join.to_string()),
        ))
    });
    let page = match read {
        Ok(page) => page,
        Err(error) => {
            tracing::info!(
                device_id = %device.identity.device_id,
                code = error.code(),
                "refused a capture-session records read"
            );
            Refusal::capture_session(&error).send(&mut stream).await?;
            return Ok(false);
        }
    };
    let body = serde_json::to_vec(&page).context("serialise capture-session records")?;
    if keep_alive {
        respond_keep_alive(&mut stream, "application/json", &body).await?;
        return Ok(true);
    }
    respond(
        &mut stream,
        200,
        "OK",
        &[("content-type", "application/json")],
        &body,
    )
    .await?;
    Ok(false)
}

/// How often an attached shim link checks that its capture session is still
/// open (a revoked device token closes it).
const SHIM_LINK_SESSION_CHECK: Duration = Duration::from_secs(5);

/// A refusal of a shim link, with its code.
fn shim_refusal(status: u16, reason: &'static str, code: &'static str, message: &str) -> Refusal {
    Refusal {
        status,
        reason,
        code,
        message: message.to_string(),
        retry_after_secs: None,
        deferral: None,
    }
}

/// Answer `POST /.well-known/agent-harbor/credential-shim`
/// ([`super::shim_link`]): check the request, answer `101`, attach the
/// connection to the session's switch coordinator as its shim channel, and
/// detach it when the connection ends or the session is closed.
///
/// Refused, with nothing attached: another method (`405`), no `Upgrade` to
/// the shim protocol or a malformed body (`400`), a capture session not
/// issued to this device and token (`403`, as every proxied request), an
/// agent that is not the session's (`400`), and an agent version whose
/// strategy writes no native login (`409`: the shim would only be asked to
/// do nothing, and the device should not have started one).
async fn serve_credential_shim<S>(
    shared: &Shared,
    mut stream: S,
    request: &RawHttpRequest,
    device: &AuthenticatedDevice,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + AsyncWrite + Unpin,
{
    use super::shim_link::{CREDENTIAL_SHIM_PROTOCOL, ShimAttachRequest};
    use ah_credentials::switch_shim::{LineShimChannel, SharedShimChannel, ShimEndpoint};
    use ah_credentials::switch_strategy::StrategyTable;

    if !request.method.eq_ignore_ascii_case("POST") {
        return respond(
            &mut stream,
            405,
            "Method Not Allowed",
            &[("allow", "POST")],
            b"a credential shim link is opened with POST",
        )
        .await;
    }
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    if !header("upgrade").is_some_and(|value| value.eq_ignore_ascii_case(CREDENTIAL_SHIM_PROTOCOL))
    {
        return shim_refusal(
            400,
            "Bad Request",
            "remote_proxy_shim_upgrade_required",
            &format!("a credential shim link upgrades to {CREDENTIAL_SHIM_PROTOCOL}"),
        )
        .send(&mut stream)
        .await;
    }
    let session = match bound_session(shared, device) {
        Ok(session) => session,
        Err(refusal) => return refusal.send(&mut stream).await,
    };
    let attach = match ShimAttachRequest::parse(&request.body) {
        Ok(attach) => attach,
        Err(message) => {
            return shim_refusal(400, "Bad Request", "remote_proxy_shim_bad_request", message)
                .send(&mut stream)
                .await;
        }
    };
    let agent = ah_domain_types::AgentSoftware::from_str(&attach.agent).ok();
    if agent != Some(session.agent()) {
        tracing::warn!(
            device_id = %device.identity.device_id,
            capture_session_id = %session.id(),
            "refused a credential shim link for another agent than the session's"
        );
        return shim_refusal(
            400,
            "Bad Request",
            "remote_proxy_shim_agent_mismatch",
            "the credential shim runs beside another agent than the capture session's",
        )
        .send(&mut stream)
        .await;
    }
    let agent = session.agent();
    let strategy = StrategyTable::measured().lookup(agent, Some(&attach.version));
    if !strategy.writes_native_login() {
        return shim_refusal(
            409,
            "Conflict",
            "remote_proxy_shim_not_needed",
            &format!(
                "{} {} is switched by substitution ({}); it needs no credential shim",
                agent.cli_arg(),
                attach.version,
                strategy.selection.as_str()
            ),
        )
        .send(&mut stream)
        .await;
    }
    stream
        .write_all(
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: \
                 {CREDENTIAL_SHIM_PROTOCOL}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .context("write the shim link's 101")?;
    stream.flush().await.context("flush the shim link's 101")?;

    // The channel the coordinator orders through is one end of an
    // in-memory pipe; this task carries the pipe's bytes over the
    // connection, so the connection's end is seen even while no order is
    // pending.
    let (proxy_end, mut link_end) =
        tokio::io::duplex(super::shim_link::MAX_ATTACH_REQUEST_BYTES * 64);
    let (reader, writer) = tokio::io::split(proxy_end);
    let endpoint = ShimEndpoint {
        session: session.id().to_string(),
        key: attach.key.clone(),
        agent,
        version: Some(attach.version.clone()),
        root: attach.root,
    };
    let channel: SharedShimChannel = Arc::new(LineShimChannel::new(endpoint, reader, writer));
    let coordinator = &shared.accounts.coordinator;
    let replaced = coordinator.attach(Arc::clone(&channel));
    let account = session.binding().account.unwrap_or_default();
    let event = |name: &str, reason: String| AccountEventLine {
        at: chrono::Utc::now(),
        event: name.to_string(),
        account: account.clone(),
        from_account: None,
        reason,
        reset_at_ms: None,
        wait_seconds: None,
    };
    session.record_event(&event(
        "shim_attached",
        format!("{} {}", agent.cli_arg(), attach.version),
    ));
    tracing::info!(
        device_id = %device.identity.device_id,
        capture_session_id = %session.id(),
        agent = agent.cli_arg(),
        version = %attach.version,
        replaced,
        "credential shim attached"
    );

    let (mut link_read, mut link_write) = tokio::io::split(&mut link_end);
    let (mut remote_read, mut remote_write) = tokio::io::split(stream);
    let mut checks = tokio::time::interval(SHIM_LINK_SESSION_CHECK);
    checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let session_closed = async {
        loop {
            checks.tick().await;
            if session.is_closed() {
                return;
            }
        }
    };
    let ended = tokio::select! {
        result = tokio::io::copy(&mut remote_read, &mut link_write) => match result {
            Ok(_) => "link_closed",
            Err(_) => "link_failed",
        },
        _ = tokio::io::copy(&mut link_read, &mut remote_write) => "link_failed",
        () = session_closed => "session_closed",
    };
    let _ = remote_write.shutdown().await;
    let detached = coordinator.detach_channel(session.id(), &channel);
    if detached {
        session.record_event(&event("shim_detached", ended.to_string()));
    }
    tracing::info!(
        capture_session_id = %session.id(),
        reason = ended,
        detached,
        "credential shim link ended"
    );
    Ok(())
}

/// Unwrap one step of reading the proxy request, answering `400` for a
/// malformed request and `408` for one that missed its deadline.
async fn request_read_step<T, W>(
    writer: &mut W,
    step: Result<anyhow::Result<T>, tokio::time::error::Elapsed>,
) -> anyhow::Result<T>
where
    W: AsyncWrite + Unpin,
{
    match step {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => {
            let _ = respond(writer, 400, "Bad Request", &[], b"malformed request").await;
            Err(error.context("read proxy request"))
        }
        Err(_) => {
            let _ = respond(writer, 408, "Request Timeout", &[], b"request timeout").await;
            Err(anyhow!("proxy request read timed out"))
        }
    }
}

/// Answer an authenticated `CONNECT`: intercept a routed host, refuse
/// anything else without dialing it.
async fn serve_connect<S>(
    shared: &Shared,
    generation: &Generation,
    mut stream: S,
    request: &RawHttpRequest,
    device: &AuthenticatedDevice,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + AsyncWrite + Unpin,
{
    // An auth host the current CA cannot sign for is refused with the
    // reason, rather than as an unrouted host (decision Q26).
    if let Some(host) =
        connect_authority_host(&request.target).filter(|host| !generation.host_permitted(host))
    {
        // Decision Q104: every CONNECT refusal is logged with its host and
        // reason.
        tracing::info!(
            device_id = %device.identity.device_id,
            host = %host,
            code = CA_ROTATION_REQUIRED,
            "refused CONNECT: the CA does not permit the host"
        );
        return ca_rotation_required(&host).send(&mut stream).await;
    }
    let decision = decide_connect(
        generation.interceptor.routes(),
        &request.target,
        ConnectPolicy::DenyUnrouted,
    );
    match decision {
        Ok(ConnectDecision::Intercept) => {
            // `decide_connect` parsed the same authority, so this is present.
            let host = connect_authority_host(&request.target)
                .ok_or_else(|| anyhow!("CONNECT target is not host:port"))?;
            // Resolved before the 200: a tunnel that would carry no
            // credential, or another provider's, is never opened.
            let hooks = match connection_hooks(shared, generation, device, &host).await {
                Ok(hooks) => hooks,
                Err(refusal) => return refusal.send(&mut stream).await,
            };
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .context("write CONNECT response")?;
            // The tunnel is bound to the host it was authorised for: neither
            // the inner SNI nor any request's Host may name another one.
            generation
                .interceptor
                .serve_connect_tunnel(stream, &host, hooks, shared.limits.tunnel_read_timeout)
                .await
        }
        // Unreachable under `DenyUnrouted`. The policy alone decides, so the
        // listener's behaviour cannot drift from the policy it names.
        Ok(ConnectDecision::Tunnel) => {
            tunnel_unconfigured_connect(stream, request.target.trim()).await
        }
        Ok(ConnectDecision::Deny) => {
            tracing::info!(
                device_id = %device.identity.device_id,
                target = %request.target,
                code = CONNECT_UNROUTED,
                "refused CONNECT to an unrouted host"
            );
            Refusal {
                status: 403,
                reason: "Forbidden",
                code: CONNECT_UNROUTED,
                message: "CONNECT target is not a provider host routed by this proxy".to_string(),
                retry_after_secs: None,
                deferral: None,
            }
            .send(&mut stream)
            .await
        }
        Err(_) => {
            tracing::info!(
                device_id = %device.identity.device_id,
                target = %request.target,
                code = CONNECT_BAD_TARGET,
                "refused CONNECT: the target is not host:port"
            );
            Refusal {
                status: 400,
                reason: "Bad Request",
                code: CONNECT_BAD_TARGET,
                message: "CONNECT target is not host:port".to_string(),
                retry_after_secs: None,
                deferral: None,
            }
            .send(&mut stream)
            .await
        }
    }
}

/// Answer an authenticated base-URL request (`/p/<provider-host>/<path>`).
async fn serve_base_url<S>(
    shared: &Shared,
    generation: &Generation,
    mut stream: S,
    mut request: RawHttpRequest,
    device: &AuthenticatedDevice,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + AsyncWrite + Unpin,
{
    let Some((host, path)) = split_provider_prefix(&request.target) else {
        return respond(
            &mut stream,
            404,
            "Not Found",
            &[],
            b"base-URL requests use /p/<provider-host>/<path>",
        )
        .await;
    };
    if !generation.host_permitted(&host) {
        return ca_rotation_required(&host).send(&mut stream).await;
    }
    if !generation.interceptor.routes().contains_key(&host) {
        tracing::info!(
            device_id = %device.identity.device_id,
            host = %host,
            "refused base-URL request to an unrouted host"
        );
        return respond(
            &mut stream,
            403,
            "Forbidden",
            &[],
            b"provider host is not routed by this proxy",
        )
        .await;
    }
    let hooks = match connection_hooks(shared, generation, device, &host).await {
        Ok(hooks) => hooks,
        Err(refusal) => return refusal.send(&mut stream).await,
    };
    request.host = host;
    request.target = path;
    if let Err(error) =
        generation.interceptor.serve_http11_request(&mut stream, request, hooks).await
    {
        let _ = write_error_response(&mut stream, 502, "Bad Gateway").await;
        return Err(error);
    }
    Ok(())
}

/// Split `/p/<host>/<path>` into the lowercase host and the origin-form path
/// (`/` when empty; the query is kept).
///
/// Returns `None` for a target without the prefix, with an empty host, or
/// whose path could resolve to another origin (a scheme-relative `//...` or a
/// backslash, which WHATWG URL parsing treats as `/` for `https`:
/// <https://url.spec.whatwg.org/#special-scheme>).
pub(crate) fn split_provider_prefix(target: &str) -> Option<(String, String)> {
    let rest = target.strip_prefix(BASE_URL_PREFIX)?;
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(end);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let path = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    if path.starts_with("//") || path.contains('\\') {
        return None;
    }
    // Belt and braces: resolving the path must stay on the base origin.
    let base = reqwest::Url::parse("https://provider.invalid/").ok()?;
    let joined = base.join(&path).ok()?;
    if joined.origin() != base.origin() {
        return None;
    }
    Some((host, path))
}

/// The refusal code of a token the verifier cannot decide on and never
/// accepted (decision Q117).
pub const TOKEN_VERIFIER_UNAVAILABLE: &str = "remote_proxy_token_verifier_unavailable";

async fn respond_auth_failure<W>(writer: &mut W, failure: &AuthFailure) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let challenge = format!("Bearer realm=\"{AUTH_REALM}\"");
    let body = failure.describe().as_bytes();
    match failure {
        AuthFailure::Missing => {
            respond(
                writer,
                407,
                "Proxy Authentication Required",
                &[("proxy-authenticate", &challenge)],
                body,
            )
            .await
        }
        AuthFailure::Malformed(_) | AuthFailure::Rejected(_) => {
            let challenge = format!("{challenge}, error=\"invalid_token\"");
            respond(
                writer,
                401,
                "Unauthorized",
                &[("www-authenticate", &challenge)],
                body,
            )
            .await
        }
        AuthFailure::Unavailable => {
            // A named cause the device relay passes on (decision Q117).
            let body = serde_json::json!({
                "error": TOKEN_VERIFIER_UNAVAILABLE,
                "message": "the Agent Harbor server that verifies device tokens does not answer, \
                            and this token was never accepted before; try again later",
            })
            .to_string();
            respond(
                writer,
                503,
                "Service Unavailable",
                &[("content-type", "application/json")],
                body.as_bytes(),
            )
            .await
        }
    }
}

/// Write a complete response and close the connection.
async fn respond<W>(
    writer: &mut W,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    if !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
        head.push_str("content-type: text/plain; charset=utf-8\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.shutdown().await?;
    Ok(())
}

/// Write a `200` answer that keeps the connection open for the next
/// request: [`respond`] without `connection: close` and without shutting
/// the stream down.
async fn respond_keep_alive<W>(
    writer: &mut W,
    content_type: &str,
    body: &[u8],
) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: keep-alive\r\n\
         content-type: {content_type}\r\n\r\n",
        body.len()
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AD-AREQ9 (R7): keep-alive slots run out at their capacity, so the
    /// next read is answered and closed, and a connection that closes frees
    /// its slot for the next one.
    #[test]
    fn kept_connections_are_bounded_and_freed_on_close() {
        let kept = KeptConnections::new(2);
        let first = kept.try_keep().expect("a first slot");
        let second = kept.try_keep().expect("a second slot");
        assert!(kept.try_keep().is_none(), "past the cap the read is closed");
        drop(first);
        let third = kept.try_keep();
        assert!(third.is_some(), "a closed connection frees its slot");
        drop((second, third));
        assert!(kept.try_keep().is_some());
    }

    /// AD-AREQ9 (R7): a connection is kept only when the request names
    /// `keep-alive` in a `Connection` header; HTTP/1.1's default, and
    /// `close`, end it after the answer, as this server always did.
    #[test]
    fn a_connection_is_kept_only_when_asked() {
        let headers = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
        };
        assert!(asks_keep_alive(&headers(&[("Connection", "keep-alive")])));
        assert!(asks_keep_alive(&headers(&[(
            "connection",
            "Upgrade, Keep-Alive"
        )])));
        assert!(!asks_keep_alive(&headers(&[])));
        assert!(!asks_keep_alive(&headers(&[("Connection", "close")])));
        assert!(!asks_keep_alive(&headers(&[("Keep-Alive", "timeout=5")])));
    }

    /// Decision Q117: revalidation closes a token's sessions only on the
    /// server's answer of revoked, expired or unknown, never because the
    /// verifier cannot decide. (The server verifier answers an accepted
    /// token from its last good answer, so the scenario tests in
    /// `tests/device_token_hub_outage.rs` cannot reach the error arm; this
    /// pins it for any verifier.)
    #[test]
    fn revalidation_closes_sessions_only_on_a_rejection() {
        use super::super::auth::{DeviceIdentity, VerifierError};
        assert_eq!(
            revalidation_close_reason(&Err(VerifierError::Unavailable("timed out".into()))),
            None,
            "a verifier that cannot decide closes nothing"
        );
        assert_eq!(
            revalidation_close_reason(&Ok(TokenVerdict::Accepted(DeviceIdentity {
                device_id: "device".into()
            }))),
            None
        );
        for (rejection, reason) in [
            (TokenRejection::Revoked, "device token revoked"),
            (TokenRejection::Expired, "device token expired"),
            (TokenRejection::Unknown, "device token unknown"),
        ] {
            assert_eq!(
                revalidation_close_reason(&Ok(TokenVerdict::Rejected(rejection))),
                Some(reason)
            );
        }
    }

    #[test]
    fn capture_requests_route_parses_only_its_own_targets() {
        let base = WELL_KNOWN_CAPTURE_SESSIONS;
        assert_eq!(
            capture_requests_route(&format!("{base}/abc/requests")),
            Some(("abc", 0))
        );
        assert_eq!(
            capture_requests_route(&format!("{base}/abc/requests?after=41")),
            Some(("abc", 41))
        );
        assert_eq!(
            capture_requests_route(&format!("{base}/abc/requests?after=x")),
            Some(("abc", 0))
        );
        assert_eq!(capture_requests_route(base), None);
        assert_eq!(capture_requests_route(&format!("{base}//requests")), None);
        assert_eq!(
            capture_requests_route(&format!("{base}/a/b/requests")),
            None
        );
        assert_eq!(capture_requests_route(&format!("{base}/abc/events")), None);
        assert_eq!(capture_requests_route("/v1/messages"), None);
    }

    #[test]
    fn split_provider_prefix_strips_prefix_and_keeps_query() {
        assert_eq!(
            split_provider_prefix("/p/API.Anthropic.com/v1/messages?beta=true"),
            Some((
                "api.anthropic.com".to_string(),
                "/v1/messages?beta=true".to_string()
            ))
        );
        assert_eq!(
            split_provider_prefix("/p/api.openai.com"),
            Some(("api.openai.com".to_string(), "/".to_string()))
        );
        assert_eq!(
            split_provider_prefix("/p/api.openai.com?x=1"),
            Some(("api.openai.com".to_string(), "/?x=1".to_string()))
        );
    }

    #[test]
    fn split_provider_prefix_refuses_targets_that_leave_the_origin() {
        for target in [
            "/v1/messages",
            "/p/",
            "/p//v1",
            "/p/api.anthropic.com//www.example.com/x",
            "/p/api.anthropic.com/\\www.example.com/x",
            "https://www.example.com/p/api.anthropic.com/x",
        ] {
            assert_eq!(split_provider_prefix(target), None, "{target:?}");
        }
    }

    #[test]
    fn remote_routes_cover_exactly_the_intercepted_hosts() {
        let routes = remote_routes(&[]).expect("routes");
        let hosts: std::collections::BTreeSet<&str> = routes.keys().map(String::as_str).collect();
        // Decision Q113 ("per-host CA selection"): the table is the fleet's
        // intercepted hosts plus the second CA's own hosts, not the fleet's
        // intercepted hosts alone — a route exists for agy's Unleash host
        // even though its leaf is signed by a different, narrowly-scoped CA
        // ([`Generation::build`]), never the fleet CA.
        let expected: std::collections::BTreeSet<&str> =
            ah_domain_types::remote_proxy_all_routed_hosts().into_iter().collect();
        assert_eq!(hosts, expected);
        assert!(
            hosts.contains(ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST),
            "agy's Unleash host is routed"
        );
        for (host, route) in &routes {
            assert_eq!(route.upstream_base_url, format!("https://{host}"));
        }

        let overridden = remote_routes(&["api.anthropic.com=https://localhost:1"
            .parse::<RouteOverride>()
            .expect("route")])
        .expect("override");
        assert_eq!(
            overridden["api.anthropic.com"].upstream_base_url,
            "https://localhost:1"
        );
        assert_eq!(overridden.len(), routes.len());

        let error = remote_routes(&["www.example.com=https://localhost:1"
            .parse::<RouteOverride>()
            .expect("route")])
        .expect_err("non-intercepted host");
        assert!(matches!(error, RemoteProxyError::RouteNotIntercepted(_)));
        assert!("api.anthropic.com".parse::<RouteOverride>().is_err());
        assert!("api.anthropic.com=ftp://x".parse::<RouteOverride>().is_err());
    }
}
