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
//!   anything but a well-formed introspection result, the token's **last
//!   good answer** (the latest positive answer, kept past its TTL) answers
//!   instead, for as long as the server does not answer, unless the expiry
//!   the server gave has passed (then the token is expired); a token with
//!   no last good answer gets [`VerifierError::Unavailable`], which the
//!   listener turns into a `503` refusal. Only the server's answer of
//!   inactive (revoked, expired, unknown) ends a token (decision Q117,
//!   `specs/LLM-Request-Capture.md` § Remote proxy service, "Hub outages").
//!   With [`ServerIntrospectionVerifier::with_answers_file`] the last good
//!   answers survive a restart (`super::token_answers`).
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
    VerifierStatus,
};
use super::custody::RegistrationCustody;
use super::state::{CaMetadata, OwnerOnlyReadError, read_owner_only};
use super::token_answers::{AnswersFile, StoredAnswer};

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
        let body = response.bytes().await.map_err(|error| {
            VerifierError::Unavailable(format!("introspection answer: {error}"))
        })?;
        parse_introspection(&body).map_err(|error| {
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
                // One post is one write transaction on the hub: it gets its
                // own limit, longer than the client's (AL17 sink (c), "Posts").
                .timeout(crate::remote::limit_outbox::POST_TIMEOUT)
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

/// The hub's stored limit history, for the unspent-limits-loss counters
/// (milestone LSM2, `specs/Loss-Metrics.md` LOSS-INV2): `GET
/// /api/v1/account-limits/{account_id}/history` with the service token. The
/// server admits a service token on that route only when it carries the
/// `account-limits:read` scope (`ah servers proxy service-token mint --scope
/// account-limits:read`; `specs/Loss-Metrics.md` § Design, "Hub history
/// read", milestone LSM2b). Without the scope the server answers `403` and the
/// error names the scope to add; a token it does not know, or one revoked or
/// expired, is `401` and the error says so. Either way the read fails and
/// `super::loss_metrics` skips the window and logs it. A `404` whose detail is
/// [`ACCOUNT_LIMITS_NO_SUCH_ACCOUNT`](ah_rest_api_contract::ACCOUNT_LIMITS_NO_SUCH_ACCOUNT)
/// is an answer: the hub knows no reading of the account, so its history is
/// empty. Any other `404` means the server does not serve the route, a failure.
/// (An account the hub knows, with no row of this window, is a `200` with no
/// rows.)
impl ah_credentials::unspent_loss::LimitHistorySource for ServerClient {
    fn history<'a>(
        &'a self,
        account_id: &'a str,
        window_kind: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<ah_rest_api_contract::AccountLimitHistory>> {
        use anyhow::Context as _;
        Box::pin(async move {
            let mut url = self.url("/api/v1/account-limits/");
            url.path_segments_mut()
                .map_err(|()| anyhow::anyhow!("the server URL cannot carry a path"))?
                // One segment: `claude:work` is not a path of two.
                .pop_if_empty()
                .push(account_id)
                .push("history");
            url.query_pairs_mut().append_pair("window_kind", window_kind).append_pair(
                "limit",
                &ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_MAX_LIMIT.to_string(),
            );
            let response = self
                .http
                .get(url)
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                .send()
                .await
                // reqwest's error text names the URL, never a header or body.
                .context("read the limit history from the Agent Harbor server")?;
            let status = response.status();
            match status.as_u16() {
                // The token is valid but lacks the read scope: name it, as an
                // addition to the scopes the token already has.
                403 => anyhow::bail!(
                    "the Agent Harbor server answered HTTP {status} to the limit history read; \
                     mint this proxy a service token with its current scopes plus --scope \
                     account-limits:read"
                ),
                // Not a scope question: the server does not know the token, or
                // it was revoked or expired.
                401 => anyhow::bail!(
                    "the Agent Harbor server answered HTTP {status} to the limit history read; \
                     this proxy's service token is not active (revoked, expired or unknown)"
                ),
                _ => {}
            }
            if status == reqwest::StatusCode::NOT_FOUND {
                let problem: serde_json::Value = response.json().await.unwrap_or_default();
                let detail = problem.get("detail").and_then(serde_json::Value::as_str);
                if detail == Some(ah_rest_api_contract::ACCOUNT_LIMITS_NO_SUCH_ACCOUNT) {
                    return Ok(ah_rest_api_contract::AccountLimitHistory {
                        now_ms: chrono::Utc::now().timestamp_millis(),
                        account_id: account_id.to_string(),
                        window_kind: window_kind.to_string(),
                        scope: String::new(),
                        limit: ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_MAX_LIMIT,
                        truncated: false,
                        rows: Vec::new(),
                        view: None,
                    });
                }
                anyhow::bail!(
                    "the Agent Harbor server answered HTTP {status} to the limit history read; it \
                     does not serve the limit history"
                );
            }
            if !status.is_success() {
                anyhow::bail!(
                    "the Agent Harbor server answered HTTP {status} to the limit history read"
                );
            }
            response.json().await.context("the limit history answer is malformed")
        })
    }
}

/// The remote proxy's usage records (`specs/LLM-Request-Capture.md` LRC-AREQ1):
/// `POST /api/v1/llm-proxy/usage` with the service token, which the server
/// takes only with the `llm-usage:write` scope; it forwards each record on
/// the session's event stream.
impl super::usage_feed::UsagePoster for ServerClient {
    /// The answer's status and, when it is not `2xx`, the problem body's
    /// summary (read up to [`USAGE_PROBLEM_BODY_MAX`]), which the feed acts
    /// on (a malformed item's code) and logs.
    fn post<'a>(
        &'a self,
        batch: &'a ah_rest_api_contract::LlmProxyUsageBatch,
    ) -> BoxFuture<'a, anyhow::Result<super::usage_feed::PostAnswer>> {
        use anyhow::Context as _;
        Box::pin(async move {
            let mut response = self
                .http
                .post(self.url(ah_rest_api_contract::LLM_PROXY_USAGE_PATH))
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                .json(batch)
                .send()
                .await
                // reqwest's error text names the URL, never a header or body.
                .context("post usage records to the Agent Harbor server")?;
            let status = response.status().as_u16();
            if response.status().is_success() {
                return Ok(status.into());
            }
            // The status is the answer; a body that cannot be read only
            // leaves the answer without its summary.
            let mut body = Vec::new();
            while body.len() < USAGE_PROBLEM_BODY_MAX {
                match response.chunk().await {
                    Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                    Ok(None) | Err(_) => break,
                }
            }
            body.truncate(USAGE_PROBLEM_BODY_MAX);
            Ok(super::usage_feed::PostAnswer {
                status,
                problem: super::usage_feed::ProblemSummary::from_body(&body),
            })
        })
    }
}

/// The most of a refused usage post's problem body read: the hub's problem
/// bodies are a few hundred bytes, and a larger one is cut, so its summary
/// is lost, never the post's status.
const USAGE_PROBLEM_BODY_MAX: usize = 8 * 1024;

/// The remote proxy's context-breakdown asks (`specs/LLM-Request-Capture.md`
/// LRC-AREQ4): the proxy long-polls `GET /api/v1/llm-proxy/context-requests`
/// with its service token and answers each ask on `POST
/// /api/v1/llm-proxy/context-requests/{id}`; the server takes both only with
/// the `llm-usage:write` scope, and answers `404`/`405` when it predates the
/// route.
impl crate::context_breakdown::hub::ContextAskSource for ServerClient {
    fn poll(
        &self,
        wait_secs: u64,
    ) -> BoxFuture<'_, anyhow::Result<crate::context_breakdown::hub::PollOutcome>> {
        use crate::context_breakdown::hub::PollOutcome;
        use anyhow::Context as _;
        Box::pin(async move {
            let mut url = self.url(ah_rest_api_contract::LLM_PROXY_CONTEXT_REQUESTS_PATH);
            url.query_pairs_mut().append_pair("wait", &wait_secs.to_string());
            let response = self
                .http
                .get(url)
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                // The server holds the request for `wait_secs`: the client's own
                // timeout must outlast it.
                .timeout(Duration::from_secs(wait_secs.saturating_add(15)))
                .send()
                .await
                .context("poll the Agent Harbor server for context breakdown asks")?;
            let status = response.status();
            match status.as_u16() {
                200 => {
                    let asks = response
                        .json::<ah_rest_api_contract::LlmProxyContextRequests>()
                        .await
                        .context("the context breakdown asks are malformed")?;
                    Ok(PollOutcome::Requests(asks.requests))
                }
                401 | 403 => Ok(PollOutcome::Refused(status.as_u16())),
                404 | 405 => Ok(PollOutcome::Unsupported(status.as_u16())),
                other => {
                    anyhow::bail!("the server answered HTTP {other} to a context breakdown poll")
                }
            }
        })
    }

    fn answer<'a>(
        &'a self,
        id: &'a str,
        answer: &'a ah_rest_api_contract::LlmProxyContextAnswer,
    ) -> BoxFuture<'a, anyhow::Result<u16>> {
        use anyhow::Context as _;
        Box::pin(async move {
            let response = self
                .http
                .post(self.url(&ah_rest_api_contract::llm_proxy_context_answer_path(id)))
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                .json(answer)
                .send()
                .await
                .context("post a context breakdown answer to the Agent Harbor server")?;
            Ok(response.status().as_u16())
        })
    }
}

/// The operator's account switches (`specs/Remote-LLM-Proxy-Account-
/// Selection.md` § Operator-initiated switch): the proxy long-polls `GET
/// /api/v1/llm-proxy/switch-requests` with its service token and answers each
/// switch on `POST /api/v1/llm-proxy/switch-requests/{id}`; the server takes
/// both only with the `llm-usage:write` scope, and answers `404`/`405` when
/// it predates the route.
impl super::switch_asks::SwitchAskSource for ServerClient {
    fn poll(
        &self,
        wait_secs: u64,
    ) -> BoxFuture<'_, anyhow::Result<super::switch_asks::PollOutcome>> {
        use super::switch_asks::PollOutcome;
        use anyhow::Context as _;
        Box::pin(async move {
            let mut url = self.url(ah_rest_api_contract::LLM_PROXY_SWITCH_REQUESTS_PATH);
            url.query_pairs_mut().append_pair("wait", &wait_secs.to_string());
            let response = self
                .http
                .get(url)
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                // The server holds the request for `wait_secs`: the client's own
                // timeout must outlast it.
                .timeout(Duration::from_secs(wait_secs.saturating_add(15)))
                .send()
                .await
                .context("poll the Agent Harbor server for account switches")?;
            let status = response.status();
            match status.as_u16() {
                200 => {
                    let asks = response
                        .json::<ah_rest_api_contract::LlmProxySwitchRequests>()
                        .await
                        .context("the account switches are malformed")?;
                    Ok(PollOutcome::Requests(asks.requests))
                }
                401 | 403 => Ok(PollOutcome::Refused(status.as_u16())),
                404 | 405 => Ok(PollOutcome::Unsupported(status.as_u16())),
                other => {
                    anyhow::bail!("the server answered HTTP {other} to an account switch poll")
                }
            }
        })
    }

    fn answer<'a>(
        &'a self,
        id: &'a str,
        answer: &'a ah_rest_api_contract::LlmProxySwitchAnswer,
    ) -> BoxFuture<'a, anyhow::Result<u16>> {
        use anyhow::Context as _;
        Box::pin(async move {
            let response = self
                .http
                .post(self.url(&ah_rest_api_contract::llm_proxy_switch_answer_path(id)))
                .header(reqwest::header::AUTHORIZATION, self.service_token.bearer())
                .json(answer)
                .send()
                .await
                .context("post an account switch answer to the Agent Harbor server")?;
            Ok(response.status().as_u16())
        })
    }
}

/// Parse an introspection answer. A JSON object whose `active` is `false`
/// is the server's answer that the token is not active whatever its other
/// fields hold: a `reason` this proxy does not know (a newer server) is
/// [`LlmProxyInactiveReason::Unknown`]. Decision Q117 makes the difference
/// matter: only an ask with no introspection result falls back to the
/// token's last good answer, so an inactive answer read as malformed would
/// keep a revoked token working. Anything else must be a well-formed
/// [`LlmProxyIntrospectionResponse`].
fn parse_introspection(body: &[u8]) -> Result<LlmProxyIntrospectionResponse, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(body)?;
    if value.get("active") == Some(&serde_json::Value::Bool(false)) {
        let reason = value
            .get("reason")
            .cloned()
            .and_then(|reason| serde_json::from_value(reason).ok())
            .unwrap_or(LlmProxyInactiveReason::Unknown);
        return Ok(LlmProxyIntrospectionResponse::inactive(reason));
    }
    serde_json::from_value(value)
}

/// The rejection an inactive answer's reason stands for.
fn rejection_of(reason: Option<LlmProxyInactiveReason>) -> TokenRejection {
    match reason {
        Some(LlmProxyInactiveReason::Revoked) => TokenRejection::Revoked,
        Some(LlmProxyInactiveReason::Expired) => TokenRejection::Expired,
        Some(LlmProxyInactiveReason::Unknown) | None => TokenRejection::Unknown,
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

/// A token's latest positive answer: fresh until `fresh_until` (the
/// positive cache), and its last good answer after that (decision Q117).
#[derive(Debug, Clone)]
struct Acceptance {
    identity: DeviceIdentity,
    /// End of the TTL on the verifier's clock.
    fresh_until: Instant,
    /// The token's own expiry, which also ends the cache entry and, once
    /// passed, the last good answer.
    token_expires_at: Option<DateTime<Utc>>,
    /// When the server last gave an answer with these values.
    accepted_at: DateTime<Utc>,
}

impl Acceptance {
    fn stored(&self, digest: &str) -> StoredAnswer {
        StoredAnswer {
            token_sha256: digest.to_string(),
            device_id: self.identity.device_id.clone(),
            expires_at: self.token_expires_at,
            accepted_at: self.accepted_at,
        }
    }

    fn expired_at(&self, now: DateTime<Utc>) -> bool {
        self.token_expires_at.is_some_and(|expires_at| expires_at <= now)
    }
}

/// The current outage, if the server's last ask went unanswered.
#[derive(Debug, Default)]
struct Outage {
    /// When the first unanswered introspection of this outage was sent.
    since: Option<DateTime<Utc>>,
    /// Whether this outage's first stale answer was logged.
    warned: bool,
}

/// The introspections in flight for one token (see
/// [`ServerIntrospectionVerifier::apply`]).
#[derive(Debug, Default)]
struct InFlight {
    /// How many asks about the token are in flight.
    asks: usize,
    /// The number of the newest ask whose answer was applied while any of
    /// them were in flight, and that answer (`None`: active).
    applied: Option<(u64, Option<TokenRejection>)>,
}

/// The most introspections of unrecognized tokens in flight at once. A
/// token is unrecognized when the verifier holds no answer that accepted it
/// (fresh or last good) and no open connection holds it: a mistyped token, a
/// token minted moments ago, or a client trying tokens. The server is asked
/// about each one, but only this many at a time and at most
/// [`UNRECOGNIZED_INTROSPECTION_BURST`] in a burst, so clients presenting
/// tokens the proxy has never seen cannot make it flood the server for every
/// device. Past either bound the ask is not sent and the token is refused
/// `503` (`remote_proxy_token_verifier_unavailable`), to be asked about again
/// on its next use; a recognized token is never held back by them.
pub const MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT: usize = 16;

/// The burst of introspections of unrecognized tokens the verifier sends
/// before [`UNRECOGNIZED_INTROSPECTIONS_PER_SECOND`] paces them.
pub const UNRECOGNIZED_INTROSPECTION_BURST: u32 = 32;

/// The sustained rate of introspections of unrecognized tokens.
pub const UNRECOGNIZED_INTROSPECTIONS_PER_SECOND: u32 = 16;

/// The pacing of introspections of unrecognized tokens: a token bucket of
/// [`UNRECOGNIZED_INTROSPECTION_BURST`] asks refilled at
/// [`UNRECOGNIZED_INTROSPECTIONS_PER_SECOND`], on the verifier's clock.
#[derive(Debug)]
struct UnrecognizedAskBudget {
    available: f64,
    refilled_at: Instant,
}

impl UnrecognizedAskBudget {
    fn new(now: Instant) -> Self {
        Self {
            available: f64::from(UNRECOGNIZED_INTROSPECTION_BURST),
            refilled_at: now,
        }
    }

    /// Take one ask, if the budget has one at `now`.
    fn try_take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.refilled_at).as_secs_f64();
        self.available = (self.available
            + elapsed * f64::from(UNRECOGNIZED_INTROSPECTIONS_PER_SECOND))
        .min(f64::from(UNRECOGNIZED_INTROSPECTION_BURST));
        self.refilled_at = now;
        if self.available >= 1.0 {
            self.available -= 1.0;
            true
        } else {
            false
        }
    }
}

/// How long additions to the answers file are batched (decision Q117,
/// "When it is written").
pub const ANSWERS_WRITE_DELAY: Duration = Duration::from_secs(5);

/// A [`DeviceTokenVerifier`] backed by the server's introspection route
/// (module documentation).
pub struct ServerIntrospectionVerifier {
    server: Arc<ServerClient>,
    ttl: Duration,
    clock: Arc<dyn VerifierClock>,
    /// Latest positive answers by token SHA-256 (fresh and last good).
    answers: Arc<Mutex<HashMap<String, Acceptance>>>,
    /// Tokens open connections hold, with how many hold each: never
    /// evicted from `answers`.
    held: Mutex<HashMap<String, usize>>,
    /// Introspection requests the server answered with a well-formed result.
    introspections: AtomicU64,
    /// Answers given from a last good answer.
    stale_acceptances: AtomicU64,
    outage: Mutex<Outage>,
    /// Numbers every introspection sent, so that of two answers about one
    /// token only the newer ask's is applied ([`Self::apply`]).
    asks_sent: AtomicU64,
    /// Tokens with an introspection in flight.
    in_flight: Mutex<HashMap<String, InFlight>>,
    /// The answers file, when the last good answers are kept across
    /// restarts.
    file: Option<Arc<AnswersFileWriter>>,
    /// The slots of introspections of unrecognized tokens in flight
    /// ([`MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT`]).
    unrecognized_in_flight: Arc<tokio::sync::Semaphore>,
    /// Their pacing ([`UNRECOGNIZED_INTROSPECTION_BURST`]).
    unrecognized_budget: Mutex<UnrecognizedAskBudget>,
}

/// Writes the answers file: additions batched over [`ANSWERS_WRITE_DELAY`],
/// removals at once, one write at a time, each from the answers as they are
/// when it runs.
struct AnswersFileWriter {
    file: AnswersFile,
    /// Whether a batched write is scheduled.
    scheduled: std::sync::atomic::AtomicBool,
    /// Serialises writes, so an older snapshot never lands after a newer one.
    writing: tokio::sync::Mutex<()>,
}

impl AnswersFileWriter {
    async fn write_now(&self, answers: &Mutex<HashMap<String, Acceptance>>) {
        let _writing = self.writing.lock().await;
        let snapshot: Vec<StoredAnswer> = {
            let now = Utc::now();
            let answers = answers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            answers
                .iter()
                .filter(|(_, answer)| !answer.expired_at(now))
                .map(|(digest, answer)| answer.stored(digest))
                .collect()
        };
        let file = self.file.clone();
        let written = tokio::task::spawn_blocking(move || file.write(&snapshot))
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result);
        if let Err(error) = written {
            tracing::warn!(
                path = %self.file.path().display(),
                %error,
                "cannot write the device token answers file; trying again at the next change"
            );
        }
    }

    /// Schedule a batched write, unless one is already scheduled.
    fn schedule(self: &Arc<Self>, answers: &Arc<Mutex<HashMap<String, Acceptance>>>) {
        if self.scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let (writer, answers) = (self.clone(), answers.clone());
        tokio::spawn(async move {
            tokio::time::sleep(ANSWERS_WRITE_DELAY).await;
            writer.scheduled.store(false, Ordering::Release);
            writer.write_now(&answers).await;
        });
    }
}

/// Upper bound on held answers, so a stream of distinct valid tokens cannot
/// grow memory or the answers file; the oldest answers go first, never one
/// an open connection holds.
const MAX_CACHE_ENTRIES: usize = 4096;

impl ServerIntrospectionVerifier {
    /// A verifier asking `server`, caching positive answers for `ttl`
    /// (zero disables the cache, not the last good answers) on the real
    /// clock.
    pub fn new(server: Arc<ServerClient>, ttl: Duration) -> Self {
        Self::with_clock(server, ttl, Arc::new(SystemClock))
    }

    /// [`Self::new`] on an explicit clock.
    pub fn with_clock(
        server: Arc<ServerClient>,
        ttl: Duration,
        clock: Arc<dyn VerifierClock>,
    ) -> Self {
        let now = clock.now();
        Self {
            server,
            ttl,
            clock,
            unrecognized_in_flight: Arc::new(tokio::sync::Semaphore::new(
                MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT,
            )),
            unrecognized_budget: Mutex::new(UnrecognizedAskBudget::new(now)),
            answers: Arc::default(),
            held: Mutex::default(),
            introspections: AtomicU64::new(0),
            stale_acceptances: AtomicU64::new(0),
            outage: Mutex::default(),
            asks_sent: AtomicU64::new(0),
            in_flight: Mutex::default(),
            file: None,
        }
    }

    /// Keep the last good answers in `file` across restarts: load the
    /// usable ones now (as last good answers, not fresh ones) and write
    /// every later change (decision Q117, "Kept across restarts").
    pub fn with_answers_file(mut self, file: AnswersFile) -> Self {
        let now = self.clock.now();
        let loaded = file.load(Utc::now(), MAX_CACHE_ENTRIES);
        {
            let mut answers = self.lock();
            for answer in loaded {
                answers.insert(
                    answer.token_sha256,
                    Acceptance {
                        identity: DeviceIdentity {
                            device_id: answer.device_id,
                        },
                        // Not fresh: the server is asked at the first use.
                        fresh_until: now,
                        token_expires_at: answer.expires_at,
                        accepted_at: answer.accepted_at,
                    },
                );
            }
        }
        self.file = Some(Arc::new(AnswersFileWriter {
            file,
            scheduled: std::sync::atomic::AtomicBool::new(false),
            writing: tokio::sync::Mutex::new(()),
        }));
        self
    }

    /// How many introspection requests reached the server and were answered
    /// (diagnostics and tests).
    pub fn introspections(&self) -> u64 {
        self.introspections.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Acceptance>> {
        self.answers.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.held.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The fresh (within its TTL and its expiry) positive answer.
    fn cached(&self, digest: &str) -> Option<DeviceIdentity> {
        let now = self.clock.now();
        let answers = self.lock();
        let entry = answers.get(digest)?;
        (now < entry.fresh_until && !entry.expired_at(Utc::now())).then(|| entry.identity.clone())
    }

    /// Record a positive answer. Returns whether the stored values (device
    /// id, expiry) are new or changed, so the file needs writing.
    fn remember(&self, digest: String, entry: Acceptance) -> bool {
        let held = self.held().clone();
        let mut answers = self.lock();
        if let Some(existing) = answers.get_mut(&digest) {
            let changed = existing.identity != entry.identity
                || existing.token_expires_at != entry.token_expires_at;
            *existing = entry;
            return changed;
        }
        if answers.len() >= MAX_CACHE_ENTRIES {
            let now = Utc::now();
            answers.retain(|digest, answer| held.contains_key(digest) || !answer.expired_at(now));
        }
        if answers.len() >= MAX_CACHE_ENTRIES {
            let oldest = answers
                .iter()
                .filter(|(digest, _)| !held.contains_key(*digest))
                .min_by_key(|(_, answer)| answer.accepted_at)
                .map(|(digest, _)| digest.clone());
            match oldest {
                Some(oldest) => {
                    answers.remove(&oldest);
                }
                // Every held answer is kept; nothing new until one is
                // released ("Bounds").
                None => return false,
            }
        }
        answers.insert(digest, entry);
        true
    }

    /// Write the file at once after a removal, before the refusal is
    /// answered. The write runs as its own task, so it completes even when
    /// the ask waiting for it is cancelled (its connection went away):
    /// otherwise a restart could load the removed answer again.
    async fn write_removal(&self) {
        if let Some(file) = &self.file {
            let (file, answers) = (file.clone(), self.answers.clone());
            let written = tokio::spawn(async move { file.write_now(&answers).await }).await;
            if let Err(error) = written {
                tracing::warn!(%error, "the device token answers file write did not finish");
            }
        }
    }

    fn in_flight(&self) -> std::sync::MutexGuard<'_, HashMap<String, InFlight>> {
        self.in_flight.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Number a new ask about `digest` and count it in flight until the
    /// returned guard drops.
    fn begin_ask<'a>(&'a self, digest: &'a str) -> (u64, AskInFlight<'a>) {
        let ask = self.asks_sent.fetch_add(1, Ordering::Relaxed) + 1;
        self.in_flight().entry(digest.to_string()).or_default().asks += 1;
        (
            ask,
            AskInFlight {
                verifier: self,
                digest,
            },
        )
    }

    /// Apply the server's answer to ask number `ask` about `digest` to its
    /// last good answer, and return the verdict.
    ///
    /// Two asks about one token can be answered out of order: an ask sent
    /// before a revocation can be answered `active` after a later ask was
    /// answered `revoked`. Only an answer newer than every answer already
    /// applied changes the last good answer, so a late `active` never brings
    /// back a token the server answered revoked (in memory, where a later
    /// outage would accept it, or in the file a later start loads); and a
    /// late answer yields to a newer rejection, so the request it admits is
    /// refused as the newer answer says. Returns the verdict and whether the
    /// last good answer was removed (the file is written at once) or added or
    /// changed (the file is written within [`ANSWERS_WRITE_DELAY`]).
    fn apply(
        &self,
        digest: &str,
        ask: u64,
        answer: IntrospectionAnswer,
    ) -> (TokenVerdict, FileChange) {
        let mut in_flight = self.in_flight();
        let entry = in_flight.entry(digest.to_string()).or_default();
        if let Some((newer, rejection)) = entry.applied.filter(|(applied, _)| *applied > ask) {
            tracing::debug!(
                ask,
                newer,
                "an introspection answer arrived after a newer one for the same token; not applied"
            );
            let verdict = match (rejection, answer) {
                (Some(rejection), _) => TokenVerdict::Rejected(rejection),
                (None, IntrospectionAnswer::Active(identity, _)) => {
                    TokenVerdict::Accepted(identity)
                }
                (None, IntrospectionAnswer::Inactive(rejection)) => {
                    TokenVerdict::Rejected(rejection)
                }
            };
            return (verdict, FileChange::None);
        }
        match answer {
            IntrospectionAnswer::Inactive(rejection) => {
                entry.applied = Some((ask, Some(rejection)));
                // Never cached; the last good answer goes, in the file too.
                let removed = self.lock().remove(digest).is_some();
                let change = if removed {
                    FileChange::Now
                } else {
                    FileChange::None
                };
                (TokenVerdict::Rejected(rejection), change)
            }
            IntrospectionAnswer::Active(identity, token_expires_at) => {
                entry.applied = Some((ask, None));
                let changed = self.remember(
                    digest.to_string(),
                    Acceptance {
                        identity: identity.clone(),
                        fresh_until: self.clock.now() + self.ttl,
                        token_expires_at,
                        accepted_at: Utc::now(),
                    },
                );
                let change = if changed {
                    FileChange::Later
                } else {
                    FileChange::None
                };
                (TokenVerdict::Accepted(identity), change)
            }
        }
    }

    fn schedule_write(&self) {
        if let Some(file) = &self.file {
            file.schedule(&self.answers);
        }
    }

    /// The server gave a well-formed answer: an outage, if any, is over.
    /// The recovery is logged when the outage's warning was.
    fn server_answered(&self) {
        let mut outage = self.outage.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        outage.since = None;
        if std::mem::take(&mut outage.warned) {
            tracing::info!(
                "the Agent Harbor server answers device token introspection again; tokens are \
                 verified by its answers"
            );
        }
    }

    /// The server did not answer an introspection sent at `sent_at`.
    fn server_unanswered(&self, sent_at: DateTime<Utc>) {
        let mut outage = self.outage.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        outage.since.get_or_insert(sent_at);
    }

    /// Answer from the last good answer of `digest`, if one is held.
    async fn last_good(&self, digest: &str) -> Option<TokenVerdict> {
        let entry = self.lock().get(digest).cloned()?;
        if entry.expired_at(Utc::now()) {
            // The expiry the server gave is its own answer. The entry stays
            // in memory, so every later ask the server does not answer is
            // refused as expired too; it is never written to the file again
            // and is dropped first when the bound is reached.
            return Some(TokenVerdict::Rejected(TokenRejection::Expired));
        }
        self.stale_acceptances.fetch_add(1, Ordering::Relaxed);
        let mut outage = self.outage.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !std::mem::replace(&mut outage.warned, true) {
            tracing::warn!(
                "the Agent Harbor server does not answer device token introspection; accepting \
                 tokens on their last good answer until it does (decision Q117)"
            );
        }
        Some(TokenVerdict::Accepted(entry.identity))
    }

    /// One introspection, as a verdict or as "no answer".
    async fn introspect(&self, token: &DeviceToken) -> Result<IntrospectionAnswer, VerifierError> {
        let answer = self.server.introspect(token).await?;
        self.introspections.fetch_add(1, Ordering::Relaxed);
        if !answer.active {
            return Ok(IntrospectionAnswer::Inactive(rejection_of(answer.reason)));
        }
        let device_id =
            answer.device_id.filter(|device_id| !device_id.is_empty()).ok_or_else(|| {
                VerifierError::Unavailable(
                    "an active introspection answer names no device".to_string(),
                )
            })?;
        Ok(IntrospectionAnswer::Active(
            DeviceIdentity { device_id },
            answer.expires_at,
        ))
    }

    /// Whether the verifier knows `digest`: it holds an answer that accepted
    /// it (fresh or last good), or an open connection holds it.
    fn recognized(&self, digest: &str) -> bool {
        // One lock at a time: `remember` takes them in the other order.
        let answered = self.lock().contains_key(digest);
        answered || self.held().contains_key(digest)
    }

    /// A slot to ask the server about the unrecognized token `digest`, or
    /// the refusal when the bounds of unrecognized asks are reached
    /// ([`MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT`]). A recognized token
    /// needs no slot (`Ok(None)`).
    fn unrecognized_ask_slot(
        &self,
        digest: &str,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, VerifierError> {
        if self.recognized(digest) {
            return Ok(None);
        }
        let refused = || {
            VerifierError::Unavailable(
                "too many introspections of unrecognized device tokens; asked again on the \
                 token's next use"
                    .to_string(),
            )
        };
        let slot = Arc::clone(&self.unrecognized_in_flight)
            .try_acquire_owned()
            .map_err(|_| refused())?;
        let paced = self
            .unrecognized_budget
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .try_take(self.clock.now());
        if !paced {
            return Err(refused());
        }
        Ok(Some(slot))
    }

    /// Verify `token`: from the positive cache when `use_cache` and the
    /// token's answer there is fresh, otherwise by asking the server.
    async fn ask(
        &self,
        token: &DeviceToken,
        use_cache: bool,
    ) -> Result<TokenVerdict, VerifierError> {
        let digest = token.sha256_hex();
        if let Some(identity) = use_cache.then(|| self.cached(&digest)).flatten() {
            return Ok(TokenVerdict::Accepted(identity));
        }
        let _unrecognized_slot = self.unrecognized_ask_slot(&digest)?;
        let (ask, _in_flight) = self.begin_ask(&digest);
        let sent_at = Utc::now();
        match self.introspect(token).await {
            Ok(answer) => {
                self.server_answered();
                let (verdict, change) = self.apply(&digest, ask, answer);
                match change {
                    FileChange::Now => self.write_removal().await,
                    FileChange::Later => self.schedule_write(),
                    FileChange::None => {}
                }
                Ok(verdict)
            }
            Err(error) => {
                self.server_unanswered(sent_at);
                match self.last_good(&digest).await {
                    Some(verdict) => Ok(verdict),
                    None => Err(error),
                }
            }
        }
    }
}

/// A well-formed introspection result.
enum IntrospectionAnswer {
    Active(DeviceIdentity, Option<DateTime<Utc>>),
    Inactive(TokenRejection),
}

/// What an applied answer needs written to the answers file.
enum FileChange {
    /// Nothing changed that the file holds.
    None,
    /// A last good answer was removed: written before the refusal.
    Now,
    /// One was added or changed: written within [`ANSWERS_WRITE_DELAY`].
    Later,
}

/// An ask about one token in flight; uncounted when dropped, also when the
/// ask is cancelled (its connection went away).
struct AskInFlight<'a> {
    verifier: &'a ServerIntrospectionVerifier,
    digest: &'a str,
}

impl Drop for AskInFlight<'_> {
    fn drop(&mut self) {
        let mut in_flight = self.verifier.in_flight();
        if let Some(entry) = in_flight.get_mut(self.digest) {
            entry.asks = entry.asks.saturating_sub(1);
            if entry.asks == 0 {
                in_flight.remove(self.digest);
            }
        }
    }
}

impl DeviceTokenVerifier for ServerIntrospectionVerifier {
    fn verify<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        Box::pin(self.ask(token, true))
    }

    /// Asks the server past the positive cache; its answer replaces the
    /// cached one, and a rejection removes it ([`Self::apply`]).
    fn verify_fresh<'a>(
        &'a self,
        token: &'a DeviceToken,
    ) -> BoxFuture<'a, Result<TokenVerdict, VerifierError>> {
        Box::pin(self.ask(token, false))
    }

    fn hold(&self, digest: &str) {
        *self.held().entry(digest.to_string()).or_insert(0) += 1;
    }

    fn release(&self, digest: &str) {
        let mut held = self.held();
        if let Some(count) = held.get_mut(digest) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                held.remove(digest);
            }
        }
    }

    fn status(&self) -> Option<VerifierStatus> {
        let outage = self.outage.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Utc::now();
        Some(VerifierStatus {
            last_good_tokens: self.lock().values().filter(|answer| !answer.expired_at(now)).count(),
            stale_acceptances: self.stale_acceptances.load(Ordering::Relaxed),
            unanswered_since: outage.since,
        })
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

    /// Decision Q117, "What ends a token": the hub's answer of revoked ends
    /// a token's last good answer, and an older introspection whose
    /// `active` answer lands after it (sent before the revocation, answered
    /// late) must not bring it back, neither in memory, where a later outage
    /// would accept the token on it, nor in the answers file a later start
    /// loads. Mock justification: a scripted introspection route is the only
    /// way to order two answers for one token deterministically; the real
    /// server's revocation is covered in `tests/server_introspection_verifier.rs`.
    #[tokio::test]
    async fn a_late_active_answer_never_revives_a_token_the_server_answered_revoked() {
        use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
        #[derive(Clone)]
        struct Script {
            asks: Arc<AtomicU64>,
            gate: Arc<tokio::sync::Notify>,
        }
        async fn introspect(State(script): State<Script>) -> (StatusCode, Json<serde_json::Value>) {
            let active = serde_json::json!({
                "active": true,
                "device_id": "0123456789abcdef0123456789abcdef",
            });
            match script.asks.fetch_add(1, Ordering::SeqCst) {
                0 => (StatusCode::OK, Json(active)),
                // Sent before the revocation, answered after it.
                1 => {
                    script.gate.notified().await;
                    (StatusCode::OK, Json(active))
                }
                2 => (
                    StatusCode::OK,
                    Json(serde_json::json!({"active": false, "reason": "revoked"})),
                ),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "down"})),
                ),
            }
        }
        let script = Script {
            asks: Arc::default(),
            gate: Arc::default(),
        };
        let app = Router::new()
            .route(INTROSPECT_PATH, post(introspect))
            .with_state(script.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = ServerClient::without_connection_reuse(
            &format!("http://{address}"),
            ServiceToken::new("ahps_test_late_answer_token").expect("token"),
            None,
            DEFAULT_SERVER_TIMEOUT,
        )
        .expect("client");
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AnswersFile::in_state_dir(dir.path());
        let verifier = Arc::new(
            ServerIntrospectionVerifier::new(Arc::new(client), Duration::ZERO)
                .with_answers_file(file.clone()),
        );
        let token = DeviceToken::new("ahpx_test_late_answer_device_token");
        let accepted = |verdict: &Result<TokenVerdict, VerifierError>| {
            matches!(verdict, Ok(TokenVerdict::Accepted(_)))
        };

        assert!(accepted(&verifier.verify(&token).await), "first answer");
        let late = tokio::spawn({
            let (verifier, token) = (verifier.clone(), token.clone());
            async move { verifier.verify(&token).await }
        });
        while script.asks.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            matches!(
                verifier.verify(&token).await,
                Ok(TokenVerdict::Rejected(TokenRejection::Revoked))
            ),
            "the server answered revoked"
        );
        script.gate.notify_one();
        let _ = late.await.expect("late ask");
        assert_eq!(
            verifier.status().expect("status").last_good_tokens,
            0,
            "the late answer did not bring the last good answer back"
        );
        // The server stops answering: the revoked token has nothing to fall
        // back to.
        let verdict = verifier.verify(&token).await;
        assert!(
            matches!(verdict, Err(VerifierError::Unavailable(_))),
            "a revoked token is not accepted in a later outage: {verdict:?}"
        );
        // Past the batching delay, nothing wrote the digest back.
        tokio::time::sleep(ANSWERS_WRITE_DELAY + Duration::from_millis(500)).await;
        assert!(
            file.load(Utc::now(), MAX_CACHE_ENTRIES).is_empty(),
            "the revoked digest is not in the answers file"
        );
        task.abort();
    }

    /// A scripted introspection route: tokens starting `ahpx_valid` are
    /// active unless `revoked` is set, tokens starting `ahpx_stall` wait for
    /// `release`, and every other token is unknown. It counts the asks that
    /// reach it and the most it held at once. Mock justification: only a
    /// scripted route can revoke a token between two asks and stall asks
    /// deterministically; the real server's introspection is covered in
    /// `tests/server_introspection_verifier.rs`.
    #[derive(Clone, Default)]
    struct ScriptedHub {
        asks: Arc<AtomicU64>,
        stalled: Arc<AtomicU64>,
        most_stalled: Arc<AtomicU64>,
        revoked: Arc<std::sync::atomic::AtomicBool>,
        release: Arc<tokio::sync::Notify>,
    }

    impl ScriptedHub {
        async fn start(&self) -> (ServerClient, tokio::task::JoinHandle<()>) {
            use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
            async fn introspect(
                State(hub): State<ScriptedHub>,
                Json(request): Json<serde_json::Value>,
            ) -> (StatusCode, Json<serde_json::Value>) {
                hub.asks.fetch_add(1, Ordering::SeqCst);
                let token = request["token"].as_str().unwrap_or_default().to_string();
                if token.starts_with("ahpx_stall") {
                    let now = hub.stalled.fetch_add(1, Ordering::SeqCst) + 1;
                    hub.most_stalled.fetch_max(now, Ordering::SeqCst);
                    let released = hub.release.notified();
                    released.await;
                    hub.stalled.fetch_sub(1, Ordering::SeqCst);
                }
                let answer =
                    if token.starts_with("ahpx_valid") && !hub.revoked.load(Ordering::SeqCst) {
                        serde_json::json!({
                            "active": true,
                            "device_id": "0123456789abcdef0123456789abcdef",
                        })
                    } else if token.starts_with("ahpx_valid") {
                        serde_json::json!({"active": false, "reason": "revoked"})
                    } else {
                        serde_json::json!({"active": false, "reason": "unknown"})
                    };
                (StatusCode::OK, Json(answer))
            }
            let app =
                Router::new().route(INTROSPECT_PATH, post(introspect)).with_state(self.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let address = listener.local_addr().expect("address");
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            let client = ServerClient::without_connection_reuse(
                &format!("http://{address}"),
                ServiceToken::new("ahps_test_scripted_hub_token").expect("token"),
                None,
                DEFAULT_SERVER_TIMEOUT,
            )
            .expect("client");
            (client, task)
        }

        fn asks(&self) -> u64 {
            self.asks.load(Ordering::SeqCst)
        }
    }

    /// Revalidating an open connection asks the server past the positive
    /// cache: a token revoked while its acceptance is cached is rejected at
    /// once, and the rejection drops the cached acceptance, so the ordinary
    /// (cached) path refuses it too. Ordinary verification keeps answering
    /// from the cache while it is fresh (the negative control).
    #[tokio::test]
    async fn revalidation_asks_past_the_positive_cache_and_drops_a_revoked_token() {
        let hub = ScriptedHub::default();
        let (client, task) = hub.start().await;
        // A cache far longer than the test: only a fresh ask can see the
        // revocation.
        let verifier =
            ServerIntrospectionVerifier::new(Arc::new(client), Duration::from_secs(3600));
        let token = DeviceToken::new("ahpx_valid_revalidated_device_token");

        let first = verifier.verify(&token).await;
        assert!(matches!(first, Ok(TokenVerdict::Accepted(_))), "{first:?}");
        assert_eq!(hub.asks(), 1, "the first use asks the server");
        let fresh = verifier.verify_fresh(&token).await;
        assert!(matches!(fresh, Ok(TokenVerdict::Accepted(_))), "{fresh:?}");
        assert_eq!(
            hub.asks(),
            2,
            "a fresh verification asks the server despite the cache"
        );

        hub.revoked.store(true, Ordering::SeqCst);
        // Negative control: ordinary verification answers from the cache.
        let cached = verifier.verify(&token).await;
        assert!(
            matches!(cached, Ok(TokenVerdict::Accepted(_))),
            "{cached:?}"
        );
        assert_eq!(hub.asks(), 2, "a cached acceptance does not ask the server");

        let revalidated = verifier.verify_fresh(&token).await;
        assert!(
            matches!(
                revalidated,
                Ok(TokenVerdict::Rejected(TokenRejection::Revoked))
            ),
            "revalidation sees the revocation: {revalidated:?}"
        );
        assert_eq!(hub.asks(), 3);
        let after = verifier.verify(&token).await;
        assert!(
            matches!(after, Ok(TokenVerdict::Rejected(TokenRejection::Revoked))),
            "the revoked token's cached acceptance is gone: {after:?}"
        );
        assert_eq!(
            hub.asks(),
            4,
            "with no cached acceptance the server is asked"
        );
        task.abort();
    }

    /// Unrecognized tokens reach the server only in a bounded burst on a
    /// stopped clock, and the budget refills with time, so a token minted
    /// meanwhile is not shut out. A token the verifier accepted before is
    /// asked about whatever the flood (the negative control).
    #[tokio::test]
    async fn introspections_of_unrecognized_tokens_are_paced() {
        let hub = ScriptedHub::default();
        let (client, task) = hub.start().await;
        let clock = Arc::new(ManualClock::default());
        let verifier = ServerIntrospectionVerifier::with_clock(
            Arc::new(client),
            Duration::ZERO,
            clock.clone(),
        );
        let known = DeviceToken::new("ahpx_valid_known_device_token");
        assert!(matches!(
            verifier.verify(&known).await,
            Ok(TokenVerdict::Accepted(_))
        ));
        let asks_before = hub.asks();

        let flood = 4 * u64::from(UNRECOGNIZED_INTROSPECTION_BURST);
        let mut unknown = 0;
        let mut refused = 0;
        for index in 0..flood {
            let token = DeviceToken::new(format!("ahpx_unknown_flood_token_{index}"));
            match verifier.verify(&token).await {
                Ok(TokenVerdict::Rejected(TokenRejection::Unknown)) => unknown += 1,
                Err(VerifierError::Unavailable(_)) => refused += 1,
                other => panic!("unexpected verdict {other:?}"),
            }
        }
        let flood_asks = hub.asks() - asks_before;
        // Anti-vacuity: the server did answer some of them unknown.
        assert!(unknown > 0, "no unrecognized token reached the server");
        assert!(
            flood_asks < u64::from(UNRECOGNIZED_INTROSPECTION_BURST),
            "{flood} unrecognized tokens made {flood_asks} introspections"
        );
        assert_eq!(unknown + refused, flood);

        // The recognized token is still asked about (the cache is off).
        let asks = hub.asks();
        assert!(matches!(
            verifier.verify(&known).await,
            Ok(TokenVerdict::Accepted(_))
        ));
        assert_eq!(
            hub.asks(),
            asks + 1,
            "a recognized token is never held back"
        );

        // A second later the budget has refilled: a new token gets through.
        clock.advance(Duration::from_secs(1));
        let minted = DeviceToken::new("ahpx_valid_minted_after_the_flood");
        let verdict = verifier.verify(&minted).await;
        assert!(
            matches!(verdict, Ok(TokenVerdict::Accepted(_))),
            "{verdict:?}"
        );
        task.abort();
    }

    /// While the server is slow, only a bounded number of introspections of
    /// unrecognized tokens wait on it; the rest are refused at once instead
    /// of piling onto the server.
    #[tokio::test]
    async fn introspections_of_unrecognized_tokens_in_flight_are_bounded() {
        let hub = ScriptedHub::default();
        let (client, task) = hub.start().await;
        let verifier = Arc::new(ServerIntrospectionVerifier::new(
            Arc::new(client),
            Duration::ZERO,
        ));
        let attempts = 2 * MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT;
        assert!(attempts <= UNRECOGNIZED_INTROSPECTION_BURST as usize);
        let asks: Vec<_> = (0..attempts)
            .map(|index| {
                let verifier = verifier.clone();
                tokio::spawn(async move {
                    let token = DeviceToken::new(format!("ahpx_stall_token_{index}"));
                    verifier.verify(&token).await
                })
            })
            .collect();
        // Wait until the asks that were let through have reached the hub.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while hub.stalled.load(Ordering::SeqCst) < MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT as u64
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let most = hub.most_stalled.load(Ordering::SeqCst);
        // Anti-vacuity: the hub did stall asks.
        assert!(most > 0, "no ask reached the hub");
        assert!(
            most <= MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT as u64,
            "{most} introspections of unrecognized tokens were in flight at once"
        );
        hub.release.notify_waiters();
        let mut refused = 0;
        for ask in asks {
            if let Err(VerifierError::Unavailable(_)) = ask.await.expect("join") {
                refused += 1;
            }
        }
        assert!(refused >= attempts - MAX_UNRECOGNIZED_INTROSPECTIONS_IN_FLIGHT);
        task.abort();
    }

    /// An introspection result whose `active` is `false` is the server's
    /// answer even when its `reason` is one this proxy does not know (a
    /// newer server) or a field is malformed: it ends the token, and is
    /// never mistaken for an unanswered ask that falls back to the last
    /// good answer (decision Q117, "What ends a token").
    #[test]
    fn an_inactive_answer_is_an_answer_whatever_its_other_fields() {
        for (body, expected) in [
            (
                r#"{"active": false, "reason": "suspended"}"#,
                TokenRejection::Unknown,
            ),
            (r#"{"active": false}"#, TokenRejection::Unknown),
            (
                r#"{"active": false, "reason": "revoked", "expires_at": 7}"#,
                TokenRejection::Revoked,
            ),
            (
                r#"{"active": false, "reason": "expired"}"#,
                TokenRejection::Expired,
            ),
        ] {
            assert!(
                matches!(
                    parse_introspection(body.as_bytes()),
                    Ok(LlmProxyIntrospectionResponse { active: false, reason: Some(reason), .. })
                        if rejection_of(Some(reason)) == expected
                ),
                "{body}"
            );
        }
        for body in [
            r#"{"active": "false"}"#,
            r#"{"reason": "revoked"}"#,
            r#"[]"#,
            "not json",
            r#"{"active": true, "expires_at": "not a time"}"#,
        ] {
            assert!(parse_introspection(body.as_bytes()).is_err(), "{body}");
        }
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
