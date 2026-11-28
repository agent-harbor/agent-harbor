// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's link to the Agent Harbor server (decisions Q1, Q3 and
//! Q4 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`;
//! `specs/Remote-LLM-Proxy-Trust.md` § Device authentication and § Certificate
//! distribution).
//!
//! - [`ServerIntrospectionVerifier`] implements [`DeviceTokenVerifier`] by
//!   asking the server (`POST /api/v1/llm-proxy/tokens/introspect`) whether a
//!   device token is active. A positive answer is cached for a short TTL
//!   (default [`DEFAULT_TOKEN_CACHE_TTL`], configurable down to zero, never
//!   past the token's own expiry). A negative answer is **never** cached: a
//!   newly issued token works at once, and a rejected token is asked about
//!   again on its next use. When the server cannot be reached, or answers
//!   anything but a well-formed introspection result, the verifier returns
//!   [`VerifierError::Unavailable`], which the listener turns into a refusal
//!   (fail closed); a cached positive answer is still honoured until its TTL
//!   ends, which bounds how long a revocation can go unseen to the TTL.
//! - [`RegistrationPusher`] pushes the proxy's CA fingerprint report
//!   (`PUT /api/v1/llm-proxy/registration`: URL, SHA-256, `not_after`,
//!   `rotated_at`, name constraints; never the key) at start and after every
//!   CA change, retrying with backoff until the server accepts it.
//!
//! Both authenticate with the proxy's **service token** (`ahps_…`), which an
//! operator mints on the server (`ah servers proxy service-token mint`) and
//! stores on the proxy host in a file only the proxy user can read
//! ([`ServiceToken::read_file`] refuses anything wider than `0600`). The
//! token is never accepted on the command line, never logged, and its
//! `Debug` is redacted. The device tokens the verifier sends on are never
//! logged either; the cache is keyed by their SHA-256.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    LLM_PROXY_SERVICE_TOKEN_PREFIX, LlmProxyInactiveReason, LlmProxyIntrospectionRequest,
    LlmProxyIntrospectionResponse, LlmProxyNameConstraints, LlmProxyRegistration,
    LlmProxyRegistrationRequest,
};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;

use super::auth::{
    DeviceIdentity, DeviceToken, DeviceTokenVerifier, TokenRejection, TokenVerdict, VerifierError,
};
use super::custody::RegistrationCustody;
use super::state::{CaMetadata, OwnerOnlyReadError, read_owner_only};

/// Default positive-answer cache TTL.
pub const DEFAULT_TOKEN_CACHE_TTL: Duration = Duration::from_secs(30);
/// How long one request to the server may take.
pub const DEFAULT_SERVER_TIMEOUT: Duration = Duration::from_secs(10);
/// Introspection route, relative to the server's base URL.
pub const INTROSPECT_PATH: &str = "/api/v1/llm-proxy/tokens/introspect";
/// Registration route, relative to the server's base URL.
pub const REGISTRATION_PATH: &str = "/api/v1/llm-proxy/registration";

/// The proxy's service token. `Debug` is redacted.
#[derive(Clone)]
pub struct ServiceToken(String);

impl std::fmt::Debug for ServiceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceToken(<redacted>)")
    }
}

/// Why a service token file cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ServiceTokenError {
    /// The file cannot be read.
    #[error("{action} service token file {path}: {source}")]
    Io {
        /// What failed.
        action: &'static str,
        /// The file.
        path: std::path::PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// Another user could read it.
    #[error(
        "service token file {path} has mode {mode:03o} or another owner; it must be owned by \
         this user with mode 0600 or narrower"
    )]
    Permissions {
        /// The file.
        path: std::path::PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// The content is not a service token.
    #[error("service token file {0} does not hold an ahps_ service token")]
    Malformed(std::path::PathBuf),
}

impl ServiceToken {
    /// Wrap a token value (checked for the `ahps_` prefix).
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        let valid = value.starts_with(LLM_PROXY_SERVICE_TOKEN_PREFIX)
            && value.len() > LLM_PROXY_SERVICE_TOKEN_PREFIX.len()
            && value.len() <= 256
            && value.bytes().all(|byte| byte.is_ascii_graphic());
        valid.then_some(Self(value))
    }

    /// Read the token from `path`: a regular file owned by this user, with
    /// no group or other permission bit, not a symlink, holding one
    /// `ahps_…` value (surrounding whitespace ignored).
    pub fn read_file(path: &Path) -> Result<Self, ServiceTokenError> {
        let text = read_owner_only(path).map_err(|error| match error {
            OwnerOnlyReadError::Io { action, source } => ServiceTokenError::Io {
                action,
                path: path.to_path_buf(),
                source,
            },
            OwnerOnlyReadError::Permissions { mode } => ServiceTokenError::Permissions {
                path: path.to_path_buf(),
                mode,
            },
        })?;
        Self::new(text.trim()).ok_or_else(|| ServiceTokenError::Malformed(path.to_path_buf()))
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

/// An authenticated client of the Agent Harbor server's proxy routes.
#[derive(Debug, Clone)]
pub struct ServerClient {
    base_url: reqwest::Url,
    service_token: ServiceToken,
    http: reqwest::Client,
    /// Whether a refused limit observations batch was logged (sink (c)).
    limits_refusal_logged: Arc<std::sync::atomic::AtomicBool>,
}

/// Errors building a [`ServerClient`].
#[derive(Debug, thiserror::Error)]
pub enum ServerClientError {
    /// The URL is not `https://host[:port][/base]` (or `http://` to a
    /// loopback host).
    #[error(
        "invalid Agent Harbor server URL {0:?}: expected https://host[:port] (http:// only to \
         a loopback host: the service token and device tokens travel in every request)"
    )]
    InvalidUrl(String),
    /// The extra CA certificate cannot be used.
    #[error("server CA certificate {path}: {reason}")]
    ServerCa {
        /// The file.
        path: std::path::PathBuf,
        /// What is wrong.
        reason: String,
    },
    /// The HTTP client cannot be built.
    #[error("build the server HTTP client: {0}")]
    Client(String),
}

impl ServerClient {
    /// A client of the server at `base_url` (`https://`; `http://` only to a
    /// loopback host, anything else is refused), authenticating with
    /// `service_token`. `server_ca_cert` adds a PEM root the client trusts
    /// for that server only (a self-signed server certificate).
    pub fn new(
        base_url: &str,
        service_token: ServiceToken,
        server_ca_cert: Option<&Path>,
        timeout: Duration,
    ) -> Result<Self, ServerClientError> {
        Self::build(base_url, service_token, server_ca_cert, timeout, true)
    }

    /// [`Self::new`], but every request opens a new connection, so each one
    /// observes whether the server is reachable now. For a server whose open
    /// connections can outlive its listener (an in-process test server).
    pub fn without_connection_reuse(
        base_url: &str,
        service_token: ServiceToken,
        server_ca_cert: Option<&Path>,
        timeout: Duration,
    ) -> Result<Self, ServerClientError> {
        Self::build(base_url, service_token, server_ca_cert, timeout, false)
    }

    fn build(
        base_url: &str,
        service_token: ServiceToken,
        server_ca_cert: Option<&Path>,
        timeout: Duration,
        reuse_connections: bool,
    ) -> Result<Self, ServerClientError> {
        let mut base_url = reqwest::Url::parse(base_url)
            .ok()
            .filter(|url| match url.scheme() {
                "https" => url.host_str().is_some(),
                // Plain HTTP would put the service token and every device
                // token on the wire in clear text; only a server on this host
                // may be reached that way.
                "http" => url_host_is_loopback(url),
                _ => false,
            })
            .ok_or_else(|| ServerClientError::InvalidUrl(base_url.to_string()))?;
        if !base_url.path().ends_with('/') {
            let path = format!("{}/", base_url.path());
            base_url.set_path(&path);
        }
        let mut builder = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout)
            // Introspection carries a device token and the service token:
            // never follow a redirect to wherever the server points.
            .redirect(reqwest::redirect::Policy::none());
        if !reuse_connections {
            builder = builder.pool_max_idle_per_host(0);
        }
        if let Some(path) = server_ca_cert {
            let pem = std::fs::read(path).map_err(|error| ServerClientError::ServerCa {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
            let certificate = reqwest::Certificate::from_pem(&pem).map_err(|error| {
                ServerClientError::ServerCa {
                    path: path.to_path_buf(),
                    reason: error.to_string(),
                }
            })?;
            builder = builder.add_root_certificate(certificate);
        }
        let http = builder.build().map_err(|error| ServerClientError::Client(error.to_string()))?;
        Ok(Self {
            base_url,
            service_token,
            http,
            limits_refusal_logged: Arc::default(),
        })
    }

    fn url(&self, path: &str) -> reqwest::Url {
        // `path` is a constant starting with '/'; join it under the base path.
        self.base_url
            .join(path.trim_start_matches('/'))
            .unwrap_or_else(|_| self.base_url.clone())
    }

    /// Ask the server about `token`.
    pub async fn introspect(
        &self,
        token: &DeviceToken,
    ) -> Result<LlmProxyIntrospectionResponse, VerifierError> {
        let response = self
            .http
            .post(self.url(INTROSPECT_PATH))
            .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
            .json(&LlmProxyIntrospectionRequest {
                token: token.expose().to_string(),
            })
            .send()
            .await
            // reqwest's error text names the URL, never a header or body.
            .map_err(|error| {
                VerifierError::Unavailable(format!("introspection request: {error}"))
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(VerifierError::Unavailable(format!(
                "introspection answered HTTP {status} (is the service token valid?)"
            )));
        }
        response.json::<LlmProxyIntrospectionResponse>().await.map_err(|error| {
            VerifierError::Unavailable(format!("introspection answer is malformed: {error}"))
        })
    }

    /// `PUT` the registration `body`.
    async fn put_registration(
        &self,
        body: &LlmProxyRegistrationRequest,
    ) -> Result<reqwest::Response, String> {
        self.http
            .put(self.url(REGISTRATION_PATH))
            .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
            .json(body)
            .send()
            .await
            .map_err(|error| format!("registration request: {error}"))
    }

    /// Push the fingerprint report for `metadata`, advertising `proxy_url`,
    /// with the custody fields of the store the proxy serves.
    pub async fn push_registration(
        &self,
        proxy_url: &str,
        metadata: &CaMetadata,
        custody: &RegistrationCustody,
    ) -> Result<LlmProxyRegistration, String> {
        let mut body = registration_request(proxy_url, metadata, custody);
        let mut response = self.put_registration(&body).await?;
        let mut status = response.status();
        // A server from before decisions Q75 and Q86 refuses the field it
        // does not know (the request denies unknown fields; axum answers
        // `422` quoting serde's "unknown field `custodian`"): the CA report
        // matters more, so it is sent once more without the custodian's
        // health. Any other refusal (a newer server refusing a value of the
        // field, an authorization failure) is reported as it is.
        if body.custodian.is_some()
            && matches!(
                status,
                reqwest::StatusCode::UNPROCESSABLE_ENTITY | reqwest::StatusCode::BAD_REQUEST
            )
        {
            let text = response.text().await.unwrap_or_default();
            if text.contains("unknown field `custodian`") {
                tracing::info!(
                    "the Agent Harbor server does not take the custodian's health in the \
                     registration (an older server); reporting without it"
                );
                body.custodian = None;
                response = self.put_registration(&body).await?;
                status = response.status();
            } else {
                return Err(format!(
                    "registration answered HTTP {status}: {}",
                    text.chars().take(512).collect::<String>()
                ));
            }
        }
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(format!(
                "registration answered HTTP {status}: {}",
                text.chars().take(512).collect::<String>()
            ));
        }
        response
            .json::<LlmProxyRegistration>()
            .await
            .map_err(|error| format!("registration answer is malformed: {error}"))
    }
}

/// Sink (c) of the limit recorder (`specs/Account-Limits-Dashboard.md`
/// § "Rank 1: passive recording in the proxy", "Sink"; milestone AL17): the
/// remote proxy posts the limit windows of the responses it serves to the
/// server's `POST /api/v1/account-limits/observations:batch` with its
/// service token. The server stores them under the device
/// `proxy:<service token id>` only when the token carries the
/// `account-limits:write` scope (`ah servers proxy service-token mint --scope
/// account-limits:write`); without it every batch is `403`, which
/// [`crate::account_limits::IngestBufferSink`] drops and counts. The first
/// such refusal is logged at warn level, naming the scope, since the proxy
/// then reports nothing.
impl crate::account_limits::IngestPoster for ServerClient {
    fn post<'a>(
        &'a self,
        batch: &'a ah_rest_api_contract::AccountLimitObservationsBatch,
    ) -> BoxFuture<'a, anyhow::Result<crate::account_limits::IngestAnswer>> {
        use anyhow::Context as _;
        Box::pin(async move {
            let response = self
                .http
                .post(self.url(&format!(
                    "/api/v1{}",
                    ah_rest_api_contract::ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH
                )))
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                .json(batch)
                .send()
                .await
                // reqwest's error text names the URL, never a header or body.
                .context("post limit observations to the Agent Harbor server")?;
            let answer = crate::account_limits::read_ingest_answer(response).await?;
            if matches!(
                answer,
                crate::account_limits::IngestAnswer::Status(401 | 403)
            ) && !self.limits_refusal_logged.swap(true, Ordering::Relaxed)
            {
                tracing::warn!(
                    answer = ?answer,
                    "the Agent Harbor server refuses this proxy's limit observations; mint its \
                     service token with --scope account-limits:write to report them"
                );
            }
            Ok(answer)
        })
    }
}

/// The remote proxy's usage records (`specs/LLM-Request-Capture.md` LRC-AREQ1):
/// `POST /api/v1/llm-proxy/usage` with the service token, which the server
/// takes only with the `llm-usage:write` scope; it forwards each record on
/// the session's event stream.
impl super::usage_feed::UsagePoster for ServerClient {
    fn post<'a>(
        &'a self,
        batch: &'a ah_rest_api_contract::LlmProxyUsageBatch,
    ) -> BoxFuture<'a, anyhow::Result<u16>> {
        use anyhow::Context as _;
        Box::pin(async move {
            let response = self
                .http
                .post(self.url(ah_rest_api_contract::LLM_PROXY_USAGE_PATH))
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                .json(batch)
                .send()
                .await
                // reqwest's error text names the URL, never a header or body.
                .context("post usage records to the Agent Harbor server")?;
            Ok(response.status().as_u16())
        })
    }
}

/// Whether `url` names a loopback host (`localhost`, `127.0.0.0/8`, `::1`).
fn url_host_is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The registration body for a CA: its certificate's fingerprint and
/// metadata, never the key, plus the custody fields of the store the proxy
/// serves (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins).
pub fn registration_request(
    proxy_url: &str,
    metadata: &CaMetadata,
    custody: &RegistrationCustody,
) -> LlmProxyRegistrationRequest {
    let constraints = &metadata.name_constraints;
    LlmProxyRegistrationRequest {
        url: proxy_url.to_string(),
        sha256: metadata.sha256.clone(),
        not_after: metadata.not_after,
        rotated_at: metadata.rotated_at,
        name_constraints: LlmProxyNameConstraints {
            permitted_dns: constraints.permitted_dns.clone(),
            permitted_ip: constraints.permitted_ip.iter().map(ToString::to_string).collect(),
            excluded_dns: constraints.excluded_dns.clone(),
            excluded_ip: constraints.excluded_ip.iter().map(ToString::to_string).collect(),
        },
        vault_device: custody.vault_device.clone(),
        vault_fingerprint: custody.vault_fingerprint.clone(),
        held_accounts: custody.held_accounts.clone(),
        custodian: custody.custodian.clone(),
    }
}

/// The monotonic clock the verifier's cache reads. Injected so tests can
/// advance time instead of sleeping.
pub trait VerifierClock: Send + Sync {
    /// The current instant.
    fn now(&self) -> Instant;
}

/// The real monotonic clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl VerifierClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock that only moves when told to (tests).
#[derive(Debug)]
pub struct ManualClock {
    start: Instant,
    offset: Mutex<Duration>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            offset: Mutex::new(Duration::ZERO),
        }
    }
}

impl ManualClock {
    /// Move the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        let mut offset = self.offset.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *offset += by;
    }
}

impl VerifierClock for ManualClock {
    fn now(&self) -> Instant {
        self.start + *self.offset.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A cached positive answer.
#[derive(Debug, Clone)]
struct CachedAcceptance {
    identity: DeviceIdentity,
    /// End of the TTL on the verifier's clock.
    fresh_until: Instant,
    /// The token's own expiry, which also ends the cache entry.
    token_expires_at: Option<DateTime<Utc>>,
}

/// A [`DeviceTokenVerifier`] backed by the server's introspection route
/// (module documentation).
pub struct ServerIntrospectionVerifier {
    server: Arc<ServerClient>,
    ttl: Duration,
    clock: Arc<dyn VerifierClock>,
    /// Positive answers by token SHA-256.
    cache: Mutex<HashMap<String, CachedAcceptance>>,
    /// Introspection requests the server answered with a well-formed result.
    introspections: AtomicU64,
}

/// Upper bound on cached positive answers, so a stream of distinct valid
/// tokens cannot grow memory; the oldest-expiring entries go first.
const MAX_CACHE_ENTRIES: usize = 4096;

impl ServerIntrospectionVerifier {
    /// A verifier asking `server`, caching positive answers for `ttl`
    /// (zero disables the cache) on the real clock.
    pub fn new(server: Arc<ServerClient>, ttl: Duration) -> Self {
        Self::with_clock(server, ttl, Arc::new(SystemClock))
    }

    /// [`Self::new`] on an explicit clock.
    pub fn with_clock(
        server: Arc<ServerClient>,
        ttl: Duration,
        clock: Arc<dyn VerifierClock>,
    ) -> Self {
        Self {
            server,
            ttl,
            clock,
            cache: Mutex::new(HashMap::new()),
            introspections: AtomicU64::new(0),
        }
    }

    /// How many introspection requests reached the server and were answered
    /// (diagnostics and tests).
    pub fn introspections(&self) -> u64 {
        self.introspections.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, CachedAcceptance>> {
        self.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cached(&self, digest: &str) -> Option<DeviceIdentity> {
        let now = self.clock.now();
        let mut cache = self.lock();
        let entry = cache.get(digest)?;
        let fresh = now < entry.fresh_until
            && entry.token_expires_at.is_none_or(|expires_at| Utc::now() < expires_at);
        if fresh {
            Some(entry.identity.clone())
        } else {
            cache.remove(digest);
            None
        }
    }

    fn remember(&self, digest: String, entry: CachedAcceptance) {
        if self.ttl.is_zero() {
            return;
        }
        let mut cache = self.lock();
        if cache.len() >= MAX_CACHE_ENTRIES && !cache.contains_key(&digest) {
            let now = self.clock.now();
            cache.retain(|_, cached| cached.fresh_until > now);
            if cache.len() >= MAX_CACHE_ENTRIES {
                if let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, cached)| cached.fresh_until)
                    .map(|(key, _)| key.clone())
                {
                    cache.remove(&oldest);
                }
            }
        }
        cache.insert(digest, entry);
    }

    async fn ask(&self, token: &DeviceToken) -> Result<TokenVerdict, VerifierError> {
        let digest = token.sha256_hex();
        if let Some(identity) = self.cached(&digest) {
            return Ok(TokenVerdict::Accepted(identity));
        }
        let answer = self.server.introspect(token).await;
        if answer.is_ok() {
            self.introspections.fetch_add(1, Ordering::Relaxed);
        }
        let answer = answer?;
        if !answer.active {
            // Never cached; and any stale positive entry goes.
            self.lock().remove(&digest);
            let rejection = match answer.reason {
                Some(LlmProxyInactiveReason::Revoked) => TokenRejection::Revoked,
                Some(LlmProxyInactiveReason::Expired) => TokenRejection::Expired,
                Some(LlmProxyInactiveReason::Unknown) | None => TokenRejection::Unknown,
            };
            return Ok(TokenVerdict::Rejected(rejection));
        }
        let device_id =
            answer.device_id.filter(|device_id| !device_id.is_empty()).ok_or_else(|| {
                VerifierError::Unavailable(
                    "an active introspection answer names no device".to_string(),
                )
            })?;
        let identity = DeviceIdentity { device_id };
        self.remember(
            digest,
            CachedAcceptance {
                identity: identity.clone(),
                fresh_until: self.clock.now() + self.ttl,
                token_expires_at: answer.expires_at,
            },
        );
        Ok(TokenVerdict::Accepted(identity))
    }
}

impl DeviceTokenVerifier for ServerIntrospectionVerifier {
    fn verify<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        Box::pin(self.ask(token))
    }
}

/// Receives the CA the listener serves, at start and after every change.
pub trait CaChangeSink: Send + Sync {
    /// The listener now serves the CA described by `metadata`.
    fn ca_changed(&self, metadata: &CaMetadata);
}

/// What the next registration push reports: the CA the listener serves (none
/// before the listener reports it) and the custody fields of its store.
type PendingReport = (Option<CaMetadata>, RegistrationCustody);

/// Pushes the fingerprint report to the server whenever the CA or the
/// custody fields of the served store change, retrying (1 s doubling to
/// 60 s) until the server accepts the latest one. A newer report replaces a
/// pending push, so the server always converges on the CA the listener
/// serves and the logins this host holds.
pub struct RegistrationPusher {
    latest: tokio::sync::watch::Sender<PendingReport>,
    pushed: Arc<AtomicU64>,
}

impl RegistrationPusher {
    /// Start the pushing task (needs a Tokio runtime) for a proxy reachable
    /// at `proxy_url`, reporting `custody` until [`Self::custody_changed`]
    /// replaces it. Nothing is pushed before the first CA is reported.
    pub fn start(
        server: Arc<ServerClient>,
        proxy_url: String,
        custody: RegistrationCustody,
    ) -> Arc<Self> {
        let (latest, mut changes) = tokio::sync::watch::channel::<PendingReport>((None, custody));
        let pushed = Arc::new(AtomicU64::new(0));
        let counter = pushed.clone();
        tokio::spawn(async move {
            loop {
                if changes.changed().await.is_err() {
                    return;
                }
                let mut backoff = Duration::from_secs(1);
                loop {
                    let (Some(metadata), custody) = changes.borrow_and_update().clone() else {
                        break;
                    };
                    match server.push_registration(&proxy_url, &metadata, &custody).await {
                        Ok(_) => {
                            counter.fetch_add(1, Ordering::Relaxed);
                            tracing::info!(
                                ca_sha256 = %metadata.sha256,
                                rotated_at = %metadata.rotated_at.to_rfc3339(),
                                held_accounts = custody.held_accounts.len(),
                                "pushed the CA fingerprint report to the Agent Harbor server"
                            );
                            break;
                        }
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                retry_in_secs = backoff.as_secs(),
                                "cannot push the CA fingerprint report; devices will refuse a \
                                 CA the server does not vouch for until it succeeds"
                            );
                            // Wait out the backoff, or stop early when a newer
                            // report arrives (pushed on the next iteration).
                            let _ = tokio::time::timeout(backoff, changes.changed()).await;
                            backoff = (backoff * 2).min(Duration::from_secs(60));
                        }
                    }
                }
            }
        });
        Arc::new(Self { latest, pushed })
    }

    /// Successful pushes so far (diagnostics and tests).
    pub fn pushed(&self) -> u64 {
        self.pushed.load(Ordering::Relaxed)
    }

    /// The custody fields of the served store are now `custody`; pushes
    /// again only when they differ from the last ones reported.
    pub fn custody_changed(&self, custody: RegistrationCustody) {
        self.latest.send_if_modified(|(_, current)| {
            if *current == custody {
                return false;
            }
            *current = custody;
            true
        });
    }
}

impl CaChangeSink for RegistrationPusher {
    fn ca_changed(&self, metadata: &CaMetadata) {
        self.latest.send_modify(|(current, _)| *current = Some(metadata.clone()));
    }
}

/// The URL devices reach a listener at: `https://<name>:<port>`, IPv6
/// literals bracketed.
pub fn advertised_url(public_name: &super::ca::PublicName, port: u16) -> String {
    match public_name {
        super::ca::PublicName::Dns(name) => format!("https://{name}:{port}"),
        super::ca::PublicName::Ip(std::net::IpAddr::V4(ip)) => format!("https://{ip}:{port}"),
        super::ca::PublicName::Ip(std::net::IpAddr::V6(ip)) => format!("https://[{ip}]:{port}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Older-release compatibility (decisions Q75 and Q86): a server from
    /// before the registration's `custodian` field refuses it (its request
    /// denies unknown fields, axum answering `422`). The proxy reports again
    /// without it, so the CA fingerprint report, which devices verify the
    /// proxy against, still reaches that server.
    #[tokio::test]
    async fn an_older_server_refusing_the_custodian_health_still_gets_the_ca_report() {
        use axum::{Router, body::Bytes, extract::State, http::StatusCode, routing::put};
        /// The registration request as a server from before the field takes it.
        #[allow(dead_code)]
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OldRequest {
            url: String,
            sha256: String,
            not_after: DateTime<Utc>,
            rotated_at: DateTime<Utc>,
            name_constraints: serde_json::Value,
            #[serde(default)]
            vault_device: Option<String>,
            #[serde(default)]
            vault_fingerprint: Option<String>,
            #[serde(default)]
            held_accounts: Vec<serde_json::Value>,
        }
        type Seen = Arc<Mutex<Vec<serde_json::Value>>>;
        async fn register(State(seen): State<Seen>, body: Bytes) -> (StatusCode, String) {
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            seen.lock().unwrap_or_else(|p| p.into_inner()).push(value.clone());
            match serde_json::from_slice::<OldRequest>(&body) {
                Err(error) => (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!("Failed to deserialize the JSON body into the target type: {error}"),
                ),
                Ok(_) => {
                    let mut answer = value;
                    answer["updated_at"] = serde_json::json!(Utc::now());
                    (StatusCode::OK, answer.to_string())
                }
            }
        }
        let seen: Seen = Arc::default();
        let app = Router::new().route(REGISTRATION_PATH, put(register)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = ServerClient::new(
            &format!("http://{address}"),
            ServiceToken::new("ahps_test_compat_token").expect("token"),
            None,
            DEFAULT_SERVER_TIMEOUT,
        )
        .expect("client");
        let metadata = CaMetadata {
            sha256: "0".repeat(64),
            not_after: Utc::now(),
            rotated_at: Utc::now(),
            name_constraints: super::super::ca::NameConstraintSet {
                permitted_dns: vec!["chatgpt.com".into()],
                ..Default::default()
            },
        };
        let custody = RegistrationCustody {
            vault_device: Some("0a1b2c3d4e5f60718293a4b5c6d7e8f9".into()),
            vault_fingerprint: Some("1".repeat(64)),
            held_accounts: Vec::new(),
            custodian: Some(ah_rest_api_contract::LlmProxyCustodianHealth {
                limit_view: "missing".into(),
                limit_view_written_at: None,
                limit_view_note: None,
                custodian_sync: "never".into(),
                custodian_sync_succeeded_at: None,
            }),
        };
        let registered = client
            .push_registration("https://proxy.example.test:18443", &metadata, &custody)
            .await
            .expect("the CA report reaches the older server");
        assert_eq!(registered.sha256, "0".repeat(64));
        let seen = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[0].get("custodian").is_some());
        assert!(seen[1].get("custodian").is_none());
        assert_eq!(seen[1]["vault_device"], "0a1b2c3d4e5f60718293a4b5c6d7e8f9");
        task.abort();

        // A server that knows the field and refuses one of its values
        // (`400`, naming `custodian.…`) is not an older server: the refusal
        // is reported, and the registration is not sent again without it.
        async fn refuse_value(State(seen): State<Seen>, body: Bytes) -> (StatusCode, String) {
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            seen.lock().unwrap_or_else(|p| p.into_inner()).push(value);
            (
                StatusCode::BAD_REQUEST,
                "custodian.limit_view must be fresh, stale or missing".to_string(),
            )
        }
        let refused: Seen = Arc::default();
        let app = Router::new()
            .route(REGISTRATION_PATH, put(refuse_value))
            .with_state(refused.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = ServerClient::new(
            &format!("http://{address}"),
            ServiceToken::new("ahps_test_compat_token").expect("token"),
            None,
            DEFAULT_SERVER_TIMEOUT,
        )
        .expect("client");
        let error = client
            .push_registration("https://proxy.example.test:18443", &metadata, &custody)
            .await
            .expect_err("a refused value is an error");
        assert!(error.contains("HTTP 400"), "{error}");
        assert_eq!(
            refused.lock().unwrap_or_else(|p| p.into_inner()).len(),
            1,
            "sent once, never again without the field"
        );
        task.abort();
    }

    #[test]
    fn service_token_requires_prefix_and_redacts() {
        assert!(ServiceToken::new("ahpx_device").is_none());
        assert!(ServiceToken::new("ahps_").is_none());
        assert!(ServiceToken::new("ahps_a b").is_none());
        let token = ServiceToken::new("ahps_secretvalue").expect("token");
        assert!(!format!("{token:?}").contains("secretvalue"));
    }

    #[cfg(unix)]
    #[test]
    fn service_token_file_must_be_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("service-token");
        std::fs::write(&path, "ahps_secretvalue\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
        assert!(matches!(
            ServiceToken::read_file(&path),
            Err(ServiceTokenError::Permissions { mode: 0o640, .. })
        ));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(ServiceToken::read_file(&path).is_ok());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).expect("symlink");
        assert!(
            ServiceToken::read_file(&link).is_err(),
            "symlinks are refused"
        );
        std::fs::write(&path, "ahpx_not_a_service_token").expect("write");
        assert!(matches!(
            ServiceToken::read_file(&path),
            Err(ServiceTokenError::Malformed(_))
        ));
    }

    #[test]
    fn server_url_must_be_https_or_loopback_http() {
        let build = |url: &str| {
            ServerClient::new(
                url,
                ServiceToken::new("ahps_secretvalue").expect("token"),
                None,
                DEFAULT_SERVER_TIMEOUT,
            )
        };
        for accepted in [
            "https://server.example.com",
            "https://server.example.com:8443/base",
            "http://127.0.0.1:3001",
            "http://localhost:3001",
            "http://[::1]:3001",
        ] {
            assert!(build(accepted).is_ok(), "{accepted}");
        }
        for refused in [
            "http://server.example.com:3001",
            "http://192.0.2.10:3001",
            "http://localhost.example.com",
            "ftp://server.example.com",
            "server.example.com",
        ] {
            assert!(
                matches!(build(refused), Err(ServerClientError::InvalidUrl(_))),
                "{refused}"
            );
        }
    }

    #[test]
    fn advertised_url_brackets_ipv6() {
        use super::super::ca::PublicName;
        assert_eq!(
            advertised_url(&"proxy.example.com".parse::<PublicName>().unwrap(), 18443),
            "https://proxy.example.com:18443"
        );
        assert_eq!(
            advertised_url(&"2001:db8::1".parse::<PublicName>().unwrap(), 443),
            "https://[2001:db8::1]:443"
        );
    }

    #[test]
    fn manual_clock_advances_only_when_told() {
        let clock = ManualClock::default();
        let start = clock.now();
        assert_eq!(clock.now(), start);
        clock.advance(Duration::from_secs(5));
        assert_eq!(clock.now(), start + Duration::from_secs(5));
    }
}
