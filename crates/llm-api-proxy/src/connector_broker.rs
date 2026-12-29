// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **SaaS connector egress broker**: the process half of the destination
//! lock (`specs/Department-SaaS-Connectors.md` § "Credential Vault Acquisition
//! and Egress Brokering", Department SaaS Connectors M7c).
//!
//! Operator decision F (2026-11-15) chose the *launcher broker*: `ah agent
//! start` runs one broker per session, outside the sandbox and under the
//! launcher's uid. The connector's MCP server inside the sandbox reaches it
//! through `HTTPS_PROXY` and trusts the broker's per-session CA; it holds only
//! `ah_broker_ref:<svc>:<cred>` placeholders. This module is that broker as a
//! library: a caller hands it the session's bindings as an
//! [`ConnectorRelay`] and runs it. Loading the bindings from the vault and
//! starting the broker at launch are the caller's (M7d).
//!
//! # What one connection goes through, in order
//!
//! 0. **Listener access.** The listener is on the host's loopback, which every
//!    local process (any uid) can reach, and a placeholder is not a secret. So
//!    the first request on a connection must carry the session's proxy secret
//!    ([`ProxySecret`]) as HTTP Basic `Proxy-Authorization` (RFC 9110
//!    §11.7.2, <https://www.rfc-editor.org/rfc/rfc9110#section-11.7.2>); the
//!    password is compared in constant time, and a missing, malformed or wrong
//!    one is answered `407` before the target is even looked at. The connector
//!    is given the secret as the userinfo of its `HTTPS_PROXY` URL
//!    ([`ConnectorEgressBroker::proxy_url_via`]), which curl, Python, Node's
//!    proxy agents and reqwest all turn into that header, so no connector
//!    needs code for it. The secret is not the credential: it opens the
//!    listener and releases nothing by itself.
//! 1. **The tunnel gate.** Only `CONNECT <host>:443`, and only to a host some
//!    bound connector allows ([`ConnectorRelay::allowed_hosts`]), is answered
//!    `200`; every other `CONNECT` (an unlisted host, an IP literal, another
//!    port) and every non-`CONNECT` request is refused with `403` and nothing is
//!    dialled. The decision is the LLM capture listener's own
//!    ([`crate::mitm::decide_connect_with`] under
//!    [`ConnectPolicy::DenyUnrouted`]), so the broker is not a general relay.
//! 2. **Interception.** The TLS that follows is terminated with one leaf naming
//!    every allowed host, signed by the per-session CA
//!    ([`crate::mitm::single_ca_server_config`], the capture listener's
//!    certificate shape). Only HTTP/1.1 is negotiated, so a request has `Host`
//!    headers and never an HTTP/2 `:authority`.
//! 3. **The tunnel's own lock.** Every request is judged with
//!    [`validate_connector_destination`] against a policy naming exactly the
//!    `CONNECT` host: the TLS SNI, every `Host` header and an absolute-form
//!    target must all name it. This holds for a request that carries no
//!    placeholder too, so a tunnel cannot be pointed at a second host by a
//!    request that the relay would pass through untouched.
//! 4. **Substitution** ([`ConnectorRelay::substitute`]) before any upstream
//!    connection exists: a placeholder outside header values, an unknown one,
//!    or a destination its binding does not allow is refused locally with `403`
//!    and the refusal's id; no issuer body and no secret is in the answer.
//! 5. **Forwarding** to `https://<validated host>` on port 443, over TLS
//!    verified against the system roots ([`BrokerUpstream::system_roots`]),
//!    never against the per-session CA. Redirects are not followed by the
//!    broker; every redirect's `Location` is judged with
//!    [`check_connector_redirect`] (§ Destination lock rule 4) and one that
//!    leaves the host is replaced by a `502` carrying the refusal id and no
//!    `Location`, so the client is never handed a redirect it could follow with
//!    the credential.
//! 6. **The answer's own check** (§ Destination lock rule 6). When a
//!    secret was substituted, the upstream is asked for an uncoded answer
//!    (`Accept-Encoding: identity`), and the answer is read whole before
//!    anything is written to the client. Its headers and its assembled body
//!    are searched with the request's [`EchoGuard`], so a secret the upstream
//!    reflects back (an error page quoting `Authorization`), in any form the
//!    guard knows and however the body was chunked, is answered `502`
//!    ([`refusal::RESPONSE_ECHOES_CREDENTIAL`]) with nothing of the upstream's
//!    answer. An answer under a content coding the client stack did not
//!    decode cannot be searched and is refused the same way
//!    ([`refusal::RESPONSE_NOT_SCANNABLE`]). Refused, not redacted: the
//!    spec rule says why.
//!
//! # One owner for the relay
//!
//! [`ConnectorRelay::substitute`] takes `&mut self` and may call the token
//! service, which refreshes over the network and re-seals into the vault. The
//! relay and its token service therefore live on one dedicated thread
//! ([`RelayHandle`]): every substitution of the session is serialised on it, so
//! a rotated refresh token is used once, and the token service may block (the
//! CLI's `VaultTokenService` runs its own runtime per refresh, which a tokio
//! worker thread could not do).

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_credential_broker::destination::{
    ConnectorDestination, ConnectorEgressPolicy, ConnectorRefusal, ObservedEgress,
    check_connector_redirect, url_authority, validate_connector_destination,
};
use ah_credential_broker::echo::EchoGuard;
use ah_credential_broker::relay::{
    ConnectorRelay, EgressRequest, OAuthTokenService, SubstitutedRequest, SubstitutionRefusal,
};
use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

use crate::mitm::{
    ConnectDecision, ConnectPolicy, GeneratedCa, MAX_BODY_BYTES, RawHttpRequest,
    connect_authority_host, decide_connect_with, origin_form_target, read_http11_body,
    read_http11_head, should_forward_request_header, should_forward_response_header,
    single_ca_server_config, write_ca_cert_to_dir,
};

/// The response header naming why the broker answered a request itself. The
/// body carries the same id; neither ever carries a secret, a header value of
/// the request, or anything the upstream sent.
pub const REFUSAL_HEADER: &str = "ah-connector-broker-refusal";

/// The only port the broker accepts a tunnel to and dials upstream.
///
/// Every connector API is served over `https` on its default port, and the
/// destination lock refuses any other port in a `Host` (§ Destination lock
/// rule 2), so a tunnel to another port could only carry a request the lock
/// would refuse.
pub const UPSTREAM_PORT: u16 = 443;

/// The service name of the per-tunnel policy that pins a tunnel's requests to
/// its `CONNECT` host. Not a binding: it releases nothing, it only lends
/// [`validate_connector_destination`] the host to compare against.
const TUNNEL_POLICY_SERVICE: &str = "connect-tunnel";

/// How long the broker waits to connect upstream, and for a whole upstream
/// exchange. A connector call is a REST request; a hung upstream must not hold
/// a sandboxed client forever.
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

/// Refusal ids the broker itself owns. The destination lock's and the relay's
/// ids ([`ConnectorRefusal::id`], [`SubstitutionRefusal::id`]) are reported
/// unchanged.
pub mod refusal {
    /// A request on the proxy port that is not `CONNECT` (plain-HTTP proxying
    /// is not offered: nothing could be checked against a TLS server name).
    pub const CONNECT_REQUIRED: &str = "connector_broker_connect_required";
    /// `CONNECT` to a port other than 443.
    pub const CONNECT_PORT: &str = "connector_broker_connect_port_not_443";
    /// `CONNECT` to a host no bound connector allows.
    pub const CONNECT_HOST: &str = "connector_broker_connect_host_not_allowed";
    /// `CONNECT` whose target is not `host:port`.
    pub const CONNECT_TARGET: &str = "connector_broker_connect_target_malformed";
    /// A request inside the tunnel that could not be parsed, or whose target
    /// is neither origin-form nor an absolute `https` URL.
    pub const MALFORMED_REQUEST: &str = "connector_broker_malformed_request";
    /// The upstream could not be reached, or its certificate was not trusted.
    pub const UPSTREAM_FAILED: &str = "connector_broker_upstream_failed";
    /// The first request on a connection did not carry the session's proxy
    /// secret (`Proxy-Authorization`), or carried a wrong one.
    pub const PROXY_AUTHENTICATION: &str = "connector_broker_proxy_authentication_required";
    /// The upstream answer exceeded the body bound.
    pub const UPSTREAM_TOO_LARGE: &str = "connector_broker_upstream_body_too_large";
    /// A redirect with several `Location` headers, or one that is not text.
    pub const REDIRECT_AMBIGUOUS: &str = "connector_broker_redirect_location_ambiguous";
    /// The relay thread is gone (it panicked); nothing can be substituted.
    pub const RELAY_UNAVAILABLE: &str = "connector_broker_relay_unavailable";
    /// The upstream's answer to a request a secret was substituted into
    /// carries that secret, in a header or the body, in some form the
    /// response check searches (§ Destination lock rule 6).
    pub const RESPONSE_ECHOES_CREDENTIAL: &str = "connector_broker_response_echoes_credential";
    /// The upstream's answer to a request a secret was substituted into is
    /// under a content coding the broker did not decode, so it cannot be
    /// searched for the secret.
    pub const RESPONSE_NOT_SCANNABLE: &str = "connector_broker_response_not_scannable";
}

/// Where the broker's upstream connections go and which certificates they
/// trust.
///
/// Production uses [`Self::system_roots`]: the platform's trust store, so a
/// SaaS host is reached exactly as any client on the host would reach it. The
/// per-session CA is **never** a root here, whichever constructor is used:
/// [`ConnectorEgressBroker::bind`] refuses a root set that contains it, because
/// trusting it upstream would let anything that can mint under it (the broker
/// itself) impersonate a SaaS host to the broker.
#[derive(Clone, Debug)]
pub struct BrokerUpstream {
    roots: UpstreamRoots,
    routes: Vec<(String, SocketAddr)>,
}

#[derive(Clone, Debug)]
enum UpstreamRoots {
    System,
    Pem(String),
}

impl BrokerUpstream {
    /// Trust the platform's root store and resolve hosts through DNS.
    pub fn system_roots() -> Self {
        Self {
            roots: UpstreamRoots::System,
            routes: Vec::new(),
        }
    }

    /// Trust only the certificates in `pem` (one or more `CERTIFICATE`
    /// blocks), instead of the platform store.
    ///
    /// For a fixture whose mock SaaS servers present certificates from a test
    /// root; production uses [`Self::system_roots`].
    pub fn with_roots_pem(pem: impl Into<String>) -> Self {
        Self {
            roots: UpstreamRoots::Pem(pem.into()),
            routes: Vec::new(),
        }
    }

    /// Dial `addr` whenever the broker connects to `host:443`, instead of
    /// resolving `host`.
    ///
    /// For a fixture that serves `api.example.test` on a loopback port: the
    /// broker still builds `https://<host>/…` without a port and still
    /// verifies the certificate for `host`, so the port-443-only rule and the
    /// name check run unchanged; only the address lookup is replaced.
    /// Production adds no route.
    #[must_use]
    pub fn route(mut self, host: &str, addr: SocketAddr) -> Self {
        self.routes.push((host.to_ascii_lowercase(), addr));
        self
    }

    /// The upstream a launched session's broker uses: [`Self::system_roots`].
    ///
    /// A build with the `connector-broker-test-upstream` feature (enabled only
    /// by `ah-cli`'s dev-dependencies, so only the `ah` that `cargo test`
    /// builds has it; never a release or package build) instead honours two
    /// variables, so an end-to-end test of `ah agent start` can serve its mock
    /// SaaS hosts from loopback with a test root:
    /// [`TEST_UPSTREAM_ROOTS_PEM_FILE_ENV`] (the only roots then trusted) and
    /// [`TEST_UPSTREAM_ROUTES_ENV`] (`host=ip:port,…`, as [`Self::route`]).
    pub fn for_launch() -> Result<Self> {
        #[cfg(feature = "connector-broker-test-upstream")]
        if let Some(path) = std::env::var_os(TEST_UPSTREAM_ROOTS_PEM_FILE_ENV) {
            let pem = std::fs::read_to_string(&path).with_context(|| {
                format!(
                    "read {TEST_UPSTREAM_ROOTS_PEM_FILE_ENV} {}",
                    path.to_string_lossy()
                )
            })?;
            let mut upstream = Self::with_roots_pem(pem);
            for route in std::env::var(TEST_UPSTREAM_ROUTES_ENV)
                .unwrap_or_default()
                .split(',')
                .filter(|route| !route.trim().is_empty())
            {
                let (host, addr) = route.split_once('=').ok_or_else(|| {
                    anyhow!("{TEST_UPSTREAM_ROUTES_ENV}: {route:?} is not host=addr")
                })?;
                let addr: SocketAddr = addr
                    .trim()
                    .parse()
                    .with_context(|| format!("{TEST_UPSTREAM_ROUTES_ENV}: {route:?}"))?;
                upstream = upstream.route(host.trim(), addr);
            }
            return Ok(upstream);
        }
        Ok(Self::system_roots())
    }

    /// The upstream HTTP client.
    ///
    /// No proxy (the broker's own environment may carry `HTTPS_PROXY`, and
    /// the broker must never send a released credential through another
    /// relay, least of all through itself), no redirect following (the client
    /// decides, after rule 4), HTTP/1.1, and only the roots chosen above.
    fn client(&self, session_ca_der: &[u8]) -> Result<reqwest::Client> {
        let roots = match &self.roots {
            UpstreamRoots::System => {
                let loaded = rustls_native_certs::load_native_certs();
                // A platform certificate rustls cannot use is skipped, as every
                // rustls client does; an empty store is refused below.
                loaded
                    .certs
                    .into_iter()
                    .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
                    .collect::<Vec<_>>()
            }
            UpstreamRoots::Pem(pem) => {
                let mut reader = pem.as_bytes();
                let mut certs = Vec::new();
                for der in rustls_pemfile::certs(&mut reader) {
                    let der = der.context("parse an upstream root certificate")?;
                    if der.as_ref() == session_ca_der {
                        bail!(
                            "the per-session CA is not an upstream root: the broker must \
                             never trust what it mints itself"
                        );
                    }
                    certs.push(
                        reqwest::Certificate::from_der(der.as_ref())
                            .context("load an upstream root certificate")?,
                    );
                }
                certs
            }
        };
        if roots.is_empty() {
            bail!("no upstream root certificate is available; refusing to start the broker");
        }
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .http1_only()
            .https_only(true)
            .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
            .timeout(UPSTREAM_REQUEST_TIMEOUT);
        for root in roots {
            builder = builder.add_root_certificate(root);
        }
        for (host, addr) in &self.routes {
            builder = builder.resolve(host, *addr);
        }
        builder.build().context("build the broker's upstream client")
    }
}

/// With the `connector-broker-test-upstream` feature: a PEM file whose
/// certificates replace the platform roots upstream ([`BrokerUpstream::for_launch`]).
#[cfg(feature = "connector-broker-test-upstream")]
pub const TEST_UPSTREAM_ROOTS_PEM_FILE_ENV: &str =
    "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROOTS_PEM_FILE";
/// With the `connector-broker-test-upstream` feature: `host=ip:port,…`
/// address overrides for the upstream ([`BrokerUpstream::for_launch`]).
#[cfg(feature = "connector-broker-test-upstream")]
pub const TEST_UPSTREAM_ROUTES_ENV: &str = "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROUTES";

/// How to start a [`ConnectorEgressBroker`].
#[derive(Debug)]
pub struct ConnectorBrokerConfig {
    /// The proxy listener. Must be a loopback address: the broker serves the
    /// sessions on this host only.
    pub listen_addr: SocketAddr,
    /// The per-session CA the broker signs its leaf with
    /// ([`crate::mitm::generate_ca`]). Its key stays in the broker's memory;
    /// the client is given only the certificate
    /// ([`ConnectorEgressBroker::write_ca_cert`]).
    pub session_ca: GeneratedCa,
    /// Upstream trust and resolution.
    pub upstream: BrokerUpstream,
    /// The secret every connection must present (step 0).
    pub proxy_secret: ProxySecret,
}

impl ConnectorBrokerConfig {
    /// A broker on an ephemeral loopback port with a fresh per-session CA and
    /// proxy secret, trusting the system roots upstream
    /// ([`BrokerUpstream::for_launch`]).
    pub fn for_session() -> Result<Self> {
        Ok(Self {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            session_ca: crate::mitm::generate_ca("Agent Harbor connector egress broker")?,
            upstream: BrokerUpstream::for_launch()?,
            proxy_secret: ProxySecret::generate(),
        })
    }
}

/// The username the broker's proxy URL carries. Any username is accepted: only
/// the password is the secret, and a fixed name keeps the URL recognisable in
/// a process listing without saying anything about the session.
pub const PROXY_USERNAME: &str = "ah-session";

/// The per-session secret that opens the broker's listener (step 0 above).
///
/// Generated from the operating system's CSPRNG (two version-4 UUIDs, which
/// `uuid` draws from `getrandom`: 244 random bits), hex only, so it needs no
/// escaping in a URL's userinfo. It lives in the broker's memory and in the
/// connector's `HTTPS_PROXY`; never in a log line or a `Debug` rendering.
#[derive(Clone)]
pub struct ProxySecret(zeroize::Zeroizing<String>);

impl ProxySecret {
    /// A fresh secret.
    pub fn generate() -> Self {
        Self(zeroize::Zeroizing::new(format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )))
    }

    /// The secret's text, for the client's proxy URL.
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }

    /// Whether `proxy_authorization`, the value of a request's
    /// `Proxy-Authorization` header, is `Basic` credentials whose password is
    /// this secret. The comparison of the password runs in time independent
    /// of where it differs (only its length, which is public, short-cuts).
    fn admits(&self, proxy_authorization: &str) -> bool {
        use base64::Engine as _;
        let mut parts = proxy_authorization.trim().splitn(2, ' ');
        let (Some(scheme), Some(token)) = (parts.next(), parts.next()) else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("basic") {
            return false;
        }
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(token.trim()) else {
            return false;
        };
        let decoded = zeroize::Zeroizing::new(decoded);
        let Some(colon) = decoded.iter().position(|byte| *byte == b':') else {
            return false;
        };
        let offered = &decoded[colon + 1..];
        let expected = self.0.as_bytes();
        if offered.len() != expected.len() {
            return false;
        }
        let difference = offered.iter().zip(expected).fold(0u8, |acc, (a, b)| acc | (a ^ b));
        std::hint::black_box(difference) == 0
    }
}

impl std::fmt::Debug for ProxySecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProxySecret(<redacted>)")
    }
}

/// A request handed to the relay thread, owned so it can cross threads.
struct RelayJob {
    observed: ObservedEgress,
    target: String,
    headers: Vec<(String, String)>,
    body: Bytes,
    reply: oneshot::Sender<Result<SubstitutedRequest, SubstitutionRefusal>>,
}

enum RelayMessage {
    Substitute(RelayJob),
    Counts(oneshot::Sender<RelayCounts>),
}

/// The relay's counters: how many secrets were read to serve a request, and
/// how many token refreshes were made. Neither ever carries a secret.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RelayCounts {
    /// [`ConnectorRelay::lend_count`].
    pub lends: usize,
    /// [`ConnectorRelay::refresh_count`].
    pub refreshes: usize,
}

/// The handle to the one thread that owns the session's [`ConnectorRelay`] and
/// its token service. Cloneable; the thread ends when the last handle is
/// dropped.
#[derive(Clone)]
pub struct RelayHandle {
    jobs: mpsc::Sender<RelayMessage>,
}

impl std::fmt::Debug for RelayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayHandle").finish_non_exhaustive()
    }
}

impl RelayHandle {
    /// Move `relay` and `tokens` onto their own thread.
    fn spawn<T>(mut relay: ConnectorRelay, tokens: T) -> Result<Self>
    where
        T: OAuthTokenService + Send + 'static,
    {
        let (jobs, inbox) = mpsc::channel::<RelayMessage>();
        std::thread::Builder::new()
            .name("connector-relay".to_string())
            .spawn(move || {
                while let Ok(message) = inbox.recv() {
                    match message {
                        RelayMessage::Substitute(job) => {
                            let now = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map_or(0, |elapsed| elapsed.as_secs());
                            let outcome = relay.substitute(
                                &EgressRequest {
                                    observed: &job.observed,
                                    target: &job.target,
                                    headers: &job.headers,
                                    body: &job.body,
                                },
                                &tokens,
                                now,
                            );
                            // A requester that went away (its connection
                            // closed) drops the answer, secret included.
                            let _ = job.reply.send(outcome);
                        }
                        RelayMessage::Counts(reply) => {
                            let _ = reply.send(RelayCounts {
                                lends: relay.lend_count(),
                                refreshes: relay.refresh_count(),
                            });
                        }
                    }
                }
            })
            .context("start the connector relay thread")?;
        Ok(Self { jobs })
    }

    async fn substitute(
        &self,
        observed: ObservedEgress,
        target: String,
        headers: Vec<(String, String)>,
        body: Bytes,
    ) -> Result<Result<SubstitutedRequest, SubstitutionRefusal>> {
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(RelayMessage::Substitute(RelayJob {
                observed,
                target,
                headers,
                body,
                reply,
            }))
            .map_err(|_| anyhow!("the connector relay thread has stopped"))?;
        answer.await.map_err(|_| anyhow!("the connector relay thread has stopped"))
    }

    /// The relay's counters, read on its own thread.
    pub async fn counts(&self) -> Result<RelayCounts> {
        let (reply, answer) = oneshot::channel();
        self.jobs
            .send(RelayMessage::Counts(reply))
            .map_err(|_| anyhow!("the connector relay thread has stopped"))?;
        answer.await.map_err(|_| anyhow!("the connector relay thread has stopped"))
    }
}

/// What every connection of one broker shares.
struct BrokerShared {
    allowed_hosts: HashSet<String>,
    acceptor: TlsAcceptor,
    upstream: reqwest::Client,
    relay: RelayHandle,
    proxy_secret: ProxySecret,
}

/// A bound, not yet running, SaaS connector egress broker.
pub struct ConnectorEgressBroker {
    listener: TcpListener,
    ca_cert_pem: String,
    shared: Arc<BrokerShared>,
}

impl std::fmt::Debug for ConnectorEgressBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut hosts: Vec<&String> = self.shared.allowed_hosts.iter().collect();
        hosts.sort();
        f.debug_struct("ConnectorEgressBroker")
            .field("listen_addr", &self.listener.local_addr().ok())
            .field("allowed_hosts", &hosts)
            .finish_non_exhaustive()
    }
}

impl ConnectorEgressBroker {
    /// Bind a broker serving `relay`'s bindings.
    ///
    /// `relay` is the session's bindings (the launcher loads them from the
    /// unlocked vault; a fixture registers them directly) and `tokens` the
    /// service that refreshes and re-seals its OAuth bindings. Refused: a
    /// non-loopback listener, a relay with no binding (it could serve nothing,
    /// and a launch that meant to broker a credential must not proceed as if it
    /// had), and an upstream root set containing the per-session CA.
    pub async fn bind<T>(
        config: ConnectorBrokerConfig,
        relay: ConnectorRelay,
        tokens: T,
    ) -> Result<Self>
    where
        T: OAuthTokenService + Send + 'static,
    {
        if !config.listen_addr.ip().is_loopback() {
            bail!(
                "the connector egress broker listens on loopback only, not {}",
                config.listen_addr
            );
        }
        let allowed: Vec<String> = relay.allowed_hosts();
        if allowed.is_empty() {
            bail!("the connector egress broker was given no binding to serve");
        }
        let ca = &config.session_ca;
        let tls = single_ca_server_config(&ca.cert_pem, &ca.key_pem, &allowed, false)
            .context("build the broker's interception certificate")?;
        let upstream = config.upstream.client(&ca.cert_der)?;
        let listener = TcpListener::bind(config.listen_addr).await.with_context(|| {
            format!("bind the connector egress broker on {}", config.listen_addr)
        })?;
        let relay = RelayHandle::spawn(relay, tokens)?;
        Ok(Self {
            listener,
            ca_cert_pem: ca.cert_pem.clone(),
            shared: Arc::new(BrokerShared {
                allowed_hosts: allowed.into_iter().collect(),
                acceptor: TlsAcceptor::from(Arc::new(tls)),
                upstream,
                relay,
                proxy_secret: config.proxy_secret,
            }),
        })
    }

    /// The listener's address.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener.local_addr().context("read the broker's listen address")
    }

    /// The value of `HTTPS_PROXY` for a connector's process on this host's
    /// loopback: the listener's address with the session's proxy secret as
    /// the URL's password ([`PROXY_USERNAME`]).
    pub fn proxy_url(&self) -> Result<String> {
        let addr = self.local_addr()?;
        Ok(self.proxy_url_via(addr.ip(), addr.port()))
    }

    /// [`Self::proxy_url`] for a client that reaches the listener at `host`
    /// and `port` instead (a sandbox reaches the host's loopback at its
    /// network uplink's host address). Carries the proxy secret: hand it only
    /// to the session's connector processes.
    pub fn proxy_url_via(&self, host: std::net::IpAddr, port: u16) -> String {
        let host = match host {
            std::net::IpAddr::V4(v4) => v4.to_string(),
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
        };
        format!(
            "http://{PROXY_USERNAME}:{}@{host}:{port}",
            self.shared.proxy_secret.expose()
        )
    }

    /// The per-session CA certificate (PEM) the client must trust. The key is
    /// never exposed.
    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    /// Write the per-session CA certificate to `dir/ca.pem` for the client's
    /// `SSL_CERT_FILE` / `NODE_EXTRA_CA_CERTS` / `CURL_CA_BUNDLE`.
    pub fn write_ca_cert(&self, dir: &Path) -> Result<PathBuf> {
        write_ca_cert_to_dir(&self.ca_cert_pem, dir)
    }

    /// The relay's handle, for its counters.
    pub fn relay(&self) -> RelayHandle {
        self.shared.relay.clone()
    }

    /// Serve until the task running this future is cancelled or the listener
    /// fails. Each connection runs on its own task; one failing does not stop
    /// the others.
    pub async fn run(self) -> Result<()> {
        loop {
            let (stream, peer) =
                self.listener.accept().await.context("accept a broker connection")?;
            let shared = Arc::clone(&self.shared);
            tokio::spawn(async move {
                if let Err(error) = serve_connection(stream, shared).await {
                    // The error names hosts and protocol faults only: request
                    // headers and bodies are never put into one.
                    tracing::debug!(%peer, error = %format!("{error:#}"), "connector broker connection ended");
                }
            });
        }
    }
}

/// A local answer: the status and the refusal id, nothing else.
struct Refusal {
    status: u16,
    code: String,
}

impl Refusal {
    fn new(status: u16, code: &str) -> Self {
        Self {
            status,
            code: code.to_string(),
        }
    }

    fn forbidden(code: &str) -> Self {
        Self::new(403, code)
    }

    fn destination(refusal: &ConnectorRefusal) -> Self {
        Self::forbidden(refusal.id())
    }

    /// A relay refusal: its id, and the destination lock's id when the relay
    /// refused the destination, so both are greppable.
    fn substitution(refusal: &SubstitutionRefusal) -> Self {
        match refusal {
            SubstitutionRefusal::Destination { refusal: inner, .. } => {
                Self::forbidden(&format!("{} {}", refusal.id(), inner.id()))
            }
            _ => Self::forbidden(refusal.id()),
        }
    }
}

/// Answer `refusal` and close the connection.
async fn write_refusal<W>(writer: &mut W, refusal: &Refusal) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let reason = match refusal.status {
        400 => "Bad Request",
        403 => "Forbidden",
        407 => "Proxy Authentication Required",
        502 => "Bad Gateway",
        _ => "Error",
    };
    let body = format!("{}\n", refusal.code);
    // RFC 9110 §15.5.8: a 407 names the scheme the proxy accepts.
    let challenge = if refusal.status == 407 {
        "proxy-authenticate: Basic realm=\"ah-connector-broker\"\r\n"
    } else {
        ""
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\ncontent-type: text/plain; charset=utf-8\r\n{REFUSAL_HEADER}: {}\r\n\
         {challenge}content-length: {}\r\nconnection: close\r\n\r\n",
        refusal.status,
        refusal.code,
        body.len()
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(body.as_bytes()).await?;
    writer.shutdown().await?;
    Ok(())
}

/// Step 0: listener access; step 1: the tunnel gate; then step 2:
/// interception.
async fn serve_connection(mut stream: TcpStream, shared: Arc<BrokerShared>) -> Result<()> {
    let head = read_http11_head(&mut stream).await.context("read the proxy request")?;
    // Step 0, before anything about the request is acted on or answered
    // differently: a process without the session's secret learns nothing,
    // not even which hosts the session's connectors may reach.
    let mut authorizations = head
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
        .map(|(_, value)| value.as_str());
    let admitted = match (authorizations.next(), authorizations.next()) {
        (Some(value), None) => shared.proxy_secret.admits(value),
        _ => false,
    };
    if !admitted {
        tracing::info!(
            code = refusal::PROXY_AUTHENTICATION,
            "connector broker refused a connection"
        );
        write_refusal(
            &mut stream,
            &Refusal::new(407, refusal::PROXY_AUTHENTICATION),
        )
        .await?;
        return Ok(());
    }
    if !head.method.eq_ignore_ascii_case("CONNECT") {
        write_refusal(&mut stream, &Refusal::forbidden(refusal::CONNECT_REQUIRED)).await?;
        return Ok(());
    }
    let target = head.target.trim();
    let port_is_443 = target
        .rsplit_once(':')
        .is_some_and(|(_, port)| port.parse::<u16>().ok() == Some(UPSTREAM_PORT));
    let decision = decide_connect_with(
        |host| shared.allowed_hosts.contains(host),
        target,
        ConnectPolicy::DenyUnrouted,
    );
    let host = match (decision, connect_authority_host(target)) {
        (Err(_), _) | (_, None) => {
            write_refusal(&mut stream, &Refusal::forbidden(refusal::CONNECT_TARGET)).await?;
            return Ok(());
        }
        (Ok(ConnectDecision::Intercept), Some(host)) if port_is_443 => host,
        (Ok(ConnectDecision::Intercept), Some(host)) => {
            tracing::info!(%host, code = refusal::CONNECT_PORT, "connector broker refused a tunnel");
            write_refusal(&mut stream, &Refusal::forbidden(refusal::CONNECT_PORT)).await?;
            return Ok(());
        }
        // `DenyUnrouted` never tunnels; an unrouted host is refused either way.
        (Ok(ConnectDecision::Deny | ConnectDecision::Tunnel), Some(host)) => {
            tracing::info!(%host, code = refusal::CONNECT_HOST, "connector broker refused a tunnel");
            write_refusal(&mut stream, &Refusal::forbidden(refusal::CONNECT_HOST)).await?;
            return Ok(());
        }
    };

    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .context("answer CONNECT")?;
    let tls = shared.acceptor.accept(stream).await.context("accept the tunnel's TLS")?;
    let sni = tls.get_ref().1.server_name().map(str::to_string);
    serve_tunnel(tls, &host, sni, &shared).await
}

/// Serve the requests of one intercepted tunnel to `connect_host`.
async fn serve_tunnel<S>(
    mut tls: S,
    connect_host: &str,
    sni: Option<String>,
    shared: &BrokerShared,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let tunnel_policy =
        ConnectorEgressPolicy::new(TUNNEL_POLICY_SERVICE, &[connect_host.to_string()], &[])
            .map_err(|error| anyhow!("tunnel policy for {connect_host}: {error}"))?;
    loop {
        // A closed connection between requests ends the tunnel; so does a head
        // that is not HTTP/1.1, which there is no point answering.
        let Ok(head) = read_http11_head(&mut tls).await else {
            return Ok(());
        };

        // Step 3, on the head alone: a request this tunnel will not carry is
        // refused before its body is read.
        let host_headers: Vec<String> = head
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
            .map(|(_, value)| value.clone())
            .collect();
        let target_authority = match url_authority(&head.target) {
            Ok(authority) => authority.map(str::to_string),
            Err(refused) => return write_refusal(&mut tls, &Refusal::destination(&refused)).await,
        };
        let observed = ObservedEgress {
            sni: sni.clone(),
            host_headers,
            target_authority,
        };
        let destination = match validate_connector_destination(&tunnel_policy, &observed) {
            Ok(destination) => destination,
            Err(refused) => {
                tracing::info!(host = %connect_host, code = refused.id(), "connector broker refused a request");
                return write_refusal(&mut tls, &Refusal::destination(&refused)).await;
            }
        };
        let keep_alive = !head.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("connection") && value.eq_ignore_ascii_case("close")
        });
        let request = match read_http11_body(&mut tls, head).await {
            Ok(request) => request,
            Err(_) => {
                return write_refusal(&mut tls, &Refusal::new(400, refusal::MALFORMED_REQUEST))
                    .await;
            }
        };
        match forward(shared, &destination, observed, request).await {
            Ok(answer) => {
                write_answer(&mut tls, &answer, keep_alive).await?;
                if !keep_alive {
                    tls.shutdown().await.ok();
                    return Ok(());
                }
            }
            Err(refused) => {
                tracing::info!(host = %connect_host, code = %refused.code, "connector broker refused a request");
                return write_refusal(&mut tls, &refused).await;
            }
        }
    }
}

/// An upstream answer the client may see.
struct Answer {
    status: reqwest::StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

/// Steps 4 and 5 for one request the tunnel lock admitted.
async fn forward(
    shared: &BrokerShared,
    destination: &ConnectorDestination,
    observed: ObservedEgress,
    request: RawHttpRequest,
) -> std::result::Result<Answer, Refusal> {
    let RawHttpRequest {
        method,
        target,
        headers,
        body,
        ..
    } = request;
    // Origin-form, or an absolute `https` URL whose authority the tunnel lock
    // already matched; asterisk- and authority-form are not requests to an API.
    let path = if target.starts_with('/') {
        target.clone()
    } else if observed.target_authority.is_some() {
        origin_form_target(&target)
    } else {
        return Err(Refusal::new(400, refusal::MALFORMED_REQUEST));
    };
    let method = reqwest::Method::from_bytes(method.as_bytes())
        .map_err(|_| Refusal::new(400, refusal::MALFORMED_REQUEST))?;
    let body = Bytes::from(body);

    // Step 4: substitute, or refuse, before any upstream connection exists.
    let mut substituted = shared
        .relay
        .substitute(observed, target, headers, body.clone())
        .await
        .map_err(|_| Refusal::new(502, refusal::RELAY_UNAVAILABLE))?
        .map_err(|refused| Refusal::substitution(&refused))?;
    // Step 6's check outlives the request's headers: it is all that is kept
    // of the secret once the headers are on the wire.
    let echo_guard = substituted.take_echo_guard();
    if let Some(released) = substituted.destination() {
        // Both judged the same observation; a disagreement would be a defect in
        // one of them, and the credential must not go out on it.
        if released.host() != destination.host() {
            return Err(Refusal::forbidden(refusal::CONNECT_HOST));
        }
    }

    // Step 5: `https://<validated host><path>`, no port: 443.
    let url = reqwest::Url::parse(&format!("https://{}{path}", destination.host()))
        .map_err(|_| Refusal::new(400, refusal::MALFORMED_REQUEST))?;
    if url.host_str() != Some(destination.host())
        || url.port_or_known_default() != Some(UPSTREAM_PORT)
    {
        return Err(Refusal::new(400, refusal::MALFORMED_REQUEST));
    }
    let mut upstream_headers = HeaderMap::new();
    let injected: HashSet<&str> = substituted.injected_header_names().into_iter().collect();
    for (name, value) in substituted.headers() {
        if !should_forward_request_header(name) {
            continue;
        }
        // A request that carries a secret asks for an uncoded answer (below):
        // the client's own coding preference is not forwarded.
        if !echo_guard.is_empty() && name.eq_ignore_ascii_case("accept-encoding") {
            continue;
        }
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| Refusal::new(400, refusal::MALFORMED_REQUEST))?;
        let mut value = HeaderValue::from_str(value)
            .map_err(|_| Refusal::new(400, refusal::MALFORMED_REQUEST))?;
        // A header that now carries a secret is marked so the HTTP stack never
        // renders it in a debug representation.
        if injected.contains(name.as_str()) {
            value.set_sensitive(true);
        }
        upstream_headers.append(name, value);
    }
    if !echo_guard.is_empty() {
        // An answer the broker can search (step 6). reqwest still decodes a
        // `gzip` answer an upstream sends regardless; any other coding is
        // refused below.
        upstream_headers.insert(
            reqwest::header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    drop(substituted);

    let response = shared
        .upstream
        .request(method, url)
        .headers(upstream_headers)
        .body(body)
        .send()
        .await
        .map_err(|error| {
            // reqwest renders the URL (no placeholder can be in it: rule 3) and
            // the transport cause, never a header.
            tracing::warn!(host = %destination.host(), error = %error, "connector broker upstream request failed");
            Refusal::new(502, refusal::UPSTREAM_FAILED)
        })?;

    // Rule 4, before the client can follow the redirect with its placeholder.
    let status = response.status();
    if status.is_redirection() {
        let locations: Vec<&HeaderValue> =
            response.headers().get_all(reqwest::header::LOCATION).iter().collect();
        match locations.as_slice() {
            [] => {}
            [location] => {
                let location = location
                    .to_str()
                    .map_err(|_| Refusal::new(502, refusal::REDIRECT_AMBIGUOUS))?;
                check_connector_redirect(destination, location).map_err(|refused| {
                    tracing::info!(host = %destination.host(), code = refused.id(), "connector broker withheld a redirect");
                    Refusal::new(502, refused.id())
                })?;
            }
            _ => return Err(Refusal::new(502, refusal::REDIRECT_AMBIGUOUS)),
        }
    }

    let headers = response.headers().clone();
    let mut response = response;
    let mut collected: Vec<u8> = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if collected.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
                    return Err(Refusal::new(502, refusal::UPSTREAM_TOO_LARGE));
                }
                collected.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => return Err(Refusal::new(502, refusal::UPSTREAM_FAILED)),
        }
    }
    check_answer_for_echo(&echo_guard, destination, &headers, &collected)?;
    Ok(Answer {
        status,
        headers,
        body: Bytes::from(collected),
    })
}

/// Step 6: refuse an answer that carries a secret the request was given, or
/// that the broker cannot search for one.
///
/// Runs over the whole assembled body, never per chunk: a secret split across
/// chunks is in no single one of them. Logs the host, the refusal id and the
/// form that matched, never the secret or the body.
fn check_answer_for_echo(
    guard: &EchoGuard,
    destination: &ConnectorDestination,
    headers: &HeaderMap,
    body: &[u8],
) -> std::result::Result<(), Refusal> {
    if guard.is_empty() {
        return Ok(());
    }
    // reqwest removes `Content-Encoding` from an answer it decoded (`gzip`),
    // so any coding still named here reached the broker undecoded.
    // A value that is not text is a coding the broker cannot name either.
    let coded = headers
        .get_all(reqwest::header::CONTENT_ENCODING)
        .iter()
        .any(|value| match value.to_str() {
            Err(_) => true,
            Ok(codings) => codings
                .split(',')
                .map(str::trim)
                .any(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case("identity")),
        });
    if coded {
        tracing::warn!(host = %destination.host(), code = refusal::RESPONSE_NOT_SCANNABLE, "connector broker withheld an answer it cannot search");
        return Err(Refusal::new(502, refusal::RESPONSE_NOT_SCANNABLE));
    }
    guard
        .check_headers(
            headers.iter().map(|(name, value)| (name.as_str().as_bytes(), value.as_bytes())),
        )
        .and_then(|()| guard.check_body(body))
        .map_err(|found| {
            tracing::warn!(
                host = %destination.host(),
                code = refusal::RESPONSE_ECHOES_CREDENTIAL,
                location = found.location.id(),
                encoding = found.encoding.id(),
                escaped = found.escaped,
                "connector broker withheld an answer that echoes the credential"
            );
            Refusal::new(502, refusal::RESPONSE_ECHOES_CREDENTIAL)
        })
}

/// Write an upstream answer to the client, with the hop-by-hop headers the
/// capture listener also drops and the body length the broker buffered.
async fn write_answer<W>(writer: &mut W, answer: &Answer, keep_alive: bool) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut head = Vec::with_capacity(512);
    head.extend_from_slice(
        format!(
            "HTTP/1.1 {} {}\r\n",
            answer.status.as_u16(),
            answer.status.canonical_reason().unwrap_or("Status")
        )
        .as_bytes(),
    );
    for (name, value) in &answer.headers {
        if should_forward_response_header(name.as_str()) {
            head.extend_from_slice(name.as_str().as_bytes());
            head.extend_from_slice(b": ");
            head.extend_from_slice(value.as_bytes());
            head.extend_from_slice(b"\r\n");
        }
    }
    // RFC 9110 §8.6: no Content-Length on a 1xx or 204; a 304 carries none of
    // its own (it would describe the cached representation, not this answer).
    let status = answer.status.as_u16();
    if !(answer.status.is_informational() || status == 204 || status == 304) {
        head.extend_from_slice(format!("content-length: {}\r\n", answer.body.len()).as_bytes());
    }
    head.extend_from_slice(if keep_alive {
        b"connection: keep-alive\r\n\r\n".as_slice()
    } else {
        b"connection: close\r\n\r\n".as_slice()
    });
    writer.write_all(&head).await.context("write the answer head")?;
    writer.write_all(&answer.body).await.context("write the answer body")?;
    writer.flush().await.context("flush the answer")?;
    Ok(())
}
