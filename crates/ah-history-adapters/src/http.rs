// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTP edge every API adapter shares: a credential that never leaves
//! its hosts, retries with back-off on throttling and server errors, bounded
//! responses, and no redirects.
//!
//! - **Throttling.** A `429`, or a `403` that says it is a rate limit (a
//!   `Retry-After` header or `x-ratelimit-remaining: 0`, which is how GitHub
//!   reports its secondary limits,
//!   <https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api>),
//!   waits for what the platform asked (`Retry-After` in seconds or as an HTTP
//!   date, RFC 9110 § 10.2.3, or `x-ratelimit-reset` as a Unix time), bounded
//!   by [`RetryPolicy::max_retry_after`], and otherwise backs off
//!   exponentially. Slack documents the same `429` and `Retry-After`
//!   (<https://api.slack.com/apis/rate-limits>).
//! - **Server errors and transport failures** back off exponentially; other
//!   statuses are not retried, and `401` (or a `403` that is not a rate
//!   limit) is an authentication failure that ends the sync.
//! - **The credential is sent only to the API's own host** and to hosts the
//!   adapter names explicitly (Slack's file host); an absolute URL a response
//!   hands back (a GitHub `Link` header) is followed only when it is on one of
//!   them, and redirects are never followed, so the token cannot be steered
//!   to another host.
//! - **Responses are bounded** ([`DEFAULT_MAX_BODY`]), so a hostile or broken
//!   server cannot exhaust the daemon's memory.
//!
//! Waiting goes through a [`Sleeper`], so the deterministic tests observe the
//! back-off without waiting for it.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde::de::DeserializeOwned;
use url::Url;
use zeroize::Zeroizing;

use crate::error::{AdapterError, scrub};

/// The largest response body an adapter reads (32 MiB).
pub const DEFAULT_MAX_BODY: usize = 32 * 1024 * 1024;

/// The most pages of one thread's comments, reviews or discussions an
/// adapter follows (`Link: rel="next"`), at 100 items a page as many items as
/// a conversation keeps (`ah_local_db::history::MAX_MESSAGES_PER_CONVERSATION`).
/// A thread longer than that is cut, with a warning, rather than followed
/// without end: a server answering with a next page forever must not hold a
/// sync (and the daemon's memory) for good.
pub const MAX_THREAD_PAGES: usize = 50;

/// A credential, zeroized on drop and never printed.
#[derive(Clone)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Wrap `value`.
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The value, for the one place that sends it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// How an adapter waits.
#[async_trait::async_trait]
pub trait Sleeper: Send + Sync + std::fmt::Debug {
    /// Wait `duration`.
    async fn sleep(&self, duration: Duration);
}

/// Waiting on the Tokio clock (production).
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioSleeper;

#[async_trait::async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

/// A sleeper that records each wait and returns at once (the deterministic
/// tests, and any embedder that must not block).
#[derive(Debug, Default)]
pub struct RecordingSleeper {
    slept: Mutex<Vec<Duration>>,
}

impl RecordingSleeper {
    /// The waits so far.
    pub fn waits(&self) -> Vec<Duration> {
        self.slept.lock().map(|waits| waits.clone()).unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl Sleeper for RecordingSleeper {
    async fn sleep(&self, duration: Duration) {
        if let Ok(mut waits) = self.slept.lock() {
            waits.push(duration);
        }
    }
}

/// When to retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Attempts per request, the first included.
    pub max_attempts: u32,
    /// The first back-off.
    pub initial_backoff: Duration,
    /// The longest back-off.
    pub max_backoff: Duration,
    /// The longest wait a platform's `Retry-After` may ask for; a longer one
    /// is cut to this.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 6,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(60),
            max_retry_after: Duration::from_secs(300),
        }
    }
}

impl RetryPolicy {
    fn backoff(&self, attempt: u32) -> Duration {
        let factor = 2u32.saturating_pow(attempt.saturating_sub(1).min(16));
        self.initial_backoff.saturating_mul(factor).min(self.max_backoff)
    }
}

/// A response the client accepted.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// The status (2xx).
    pub status: u16,
    /// The headers.
    pub headers: HeaderMap,
    /// The body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The body as JSON.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Malformed`] when it is not `T`.
    pub fn json<T: DeserializeOwned>(&self, platform: &'static str) -> Result<T, AdapterError> {
        serde_json::from_slice(&self.body).map_err(|error| AdapterError::malformed(platform, error))
    }

    /// One header's text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

/// An authenticated client for one platform's API.
pub struct ApiClient {
    platform: &'static str,
    base: Url,
    http: reqwest::Client,
    bearer: Option<Secret>,
    credential_hosts: Vec<String>,
    sleeper: Arc<dyn Sleeper>,
    policy: RetryPolicy,
    max_body: usize,
    min_interval: Option<Duration>,
    last_request: Mutex<Option<Instant>>,
    headers: Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
}

impl std::fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiClient")
            .field("platform", &self.platform)
            .field("base", &self.base.as_str())
            .field("bearer", &self.bearer.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl ApiClient {
    /// A client for `base` (an `api-base` already validated by the
    /// configuration), sending `bearer` as `Authorization: Bearer`.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Config`] when `base` is not a URL or the HTTP client
    /// cannot be built.
    pub fn new(
        platform: &'static str,
        base: &str,
        bearer: Option<Secret>,
        sleeper: Arc<dyn Sleeper>,
    ) -> Result<Self, AdapterError> {
        let mut base = Url::parse(base)
            .map_err(|error| AdapterError::Config(format!("{platform} api-base: {error}")))?;
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        let host = base
            .host_str()
            .ok_or_else(|| AdapterError::Config(format!("{platform} api-base has no host")))?
            .to_ascii_lowercase();
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("agent-harbor-history/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| AdapterError::Config(format!("{platform} HTTP client: {error}")))?;
        Ok(Self {
            platform,
            base,
            http,
            bearer,
            credential_hosts: vec![host],
            sleeper,
            policy: RetryPolicy::default(),
            max_body: DEFAULT_MAX_BODY,
            min_interval: None,
            last_request: Mutex::new(None),
            headers: Vec::new(),
        })
    }

    /// The same client with `policy`.
    pub fn with_policy(mut self, policy: RetryPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The same client, also sending the credential to `host` (exactly that
    /// host, over https).
    pub fn with_credential_host(mut self, host: &str) -> Self {
        self.credential_hosts.push(host.to_ascii_lowercase());
        self
    }

    /// The same client, waiting at least `interval` between requests (a
    /// platform's documented request rate).
    pub fn with_min_interval(mut self, interval: Duration) -> Self {
        self.min_interval = Some(interval);
        self
    }

    /// The same client, sending header `name: value` with every request (a
    /// platform's API version or media type).
    pub fn with_header(mut self, name: &'static str, value: &'static str) -> Self {
        self.headers.push((
            reqwest::header::HeaderName::from_static(name),
            reqwest::header::HeaderValue::from_static(value),
        ));
        self
    }

    /// The same client, reading at most `max` bytes of a body.
    pub fn with_max_body(mut self, max: usize) -> Self {
        self.max_body = max;
        self
    }

    /// The platform.
    pub fn platform(&self) -> &'static str {
        self.platform
    }

    /// The API base.
    pub fn base(&self) -> &Url {
        &self.base
    }

    /// `path` (relative to the base, without a leading `/`) with `query`.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Config`] when the path does not join.
    pub fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, AdapterError> {
        let mut url = self
            .base
            .join(path.trim_start_matches('/'))
            .map_err(|error| AdapterError::Config(format!("{} path: {error}", self.platform)))?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        Ok(url)
    }

    /// Whether the credential may be sent to `url`: its host is the API's or
    /// one the adapter named. On the API's own host the scheme is the base's
    /// (or https) and the port the base's: a loopback base may be plain http.
    /// Any other host the adapter named gets the credential over https only,
    /// so a plain-http base on loopback never sends it in the clear off the
    /// host.
    pub fn may_carry_credential(&self, url: &Url) -> bool {
        let host = url.host_str().map(str::to_ascii_lowercase);
        let host_ok = host.as_ref().is_some_and(|host| self.credential_hosts.contains(host));
        let on_base = host == self.base.host_str().map(str::to_ascii_lowercase);
        let transport_ok = if on_base {
            (url.scheme() == "https" || url.scheme() == self.base.scheme())
                && url.port_or_known_default() == self.base.port_or_known_default()
        } else {
            url.scheme() == "https"
        };
        host_ok && transport_ok
    }

    /// `GET path?query`.
    ///
    /// # Errors
    ///
    /// See the module documentation.
    pub async fn get(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<HttpResponse, AdapterError> {
        let url = self.url(path, query)?;
        self.get_url(&url).await
    }

    /// `GET url` for an absolute URL a response named (a next page, a file):
    /// refused unless the credential may be sent there.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Malformed`] for a URL off the API's hosts; see the
    /// module documentation otherwise.
    pub async fn get_url(&self, url: &Url) -> Result<HttpResponse, AdapterError> {
        if !self.may_carry_credential(url) {
            return Err(AdapterError::malformed(
                self.platform,
                format!(
                    "a response pointed at {}, which is not the API's host; it is not followed",
                    url.host_str().unwrap_or("an unnamed host")
                ),
            ));
        }
        self.send(|| self.authorized(self.http.get(url.clone()))).await
    }

    /// `POST path` with a JSON body.
    ///
    /// # Errors
    ///
    /// See the module documentation.
    pub async fn post_json(
        &self,
        url: &Url,
        body: &serde_json::Value,
    ) -> Result<HttpResponse, AdapterError> {
        if !self.may_carry_credential(url) {
            return Err(AdapterError::Config(format!(
                "{}: refusing to send the credential off the API's host",
                self.platform
            )));
        }
        self.send(|| self.authorized(self.http.post(url.clone()).json(body))).await
    }

    /// `POST url` with a form body and no credential header (an OAuth token
    /// exchange, whose secret is in the form).
    ///
    /// # Errors
    ///
    /// See the module documentation.
    pub async fn post_form_unauthenticated(
        &self,
        url: &Url,
        form: &[(&str, &str)],
    ) -> Result<HttpResponse, AdapterError> {
        let owned: Vec<(String, String)> =
            form.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        self.send(|| self.http.post(url.clone()).form(&owned)).await
    }

    fn authorized(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        for (name, value) in &self.headers {
            request = request.header(name.clone(), value.clone());
        }
        match &self.bearer {
            Some(secret) => {
                let mut value =
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {}", secret.expose()))
                        .unwrap_or_else(|_| {
                            reqwest::header::HeaderValue::from_static("Bearer invalid")
                        });
                value.set_sensitive(true);
                request.header(reqwest::header::AUTHORIZATION, value)
            }
            None => request,
        }
    }

    async fn pace(&self) {
        let Some(interval) = self.min_interval else {
            return;
        };
        let wait = self
            .last_request
            .lock()
            .ok()
            .and_then(|last| last.map(|at| interval.saturating_sub(at.elapsed())))
            .filter(|wait| !wait.is_zero());
        if let Some(wait) = wait {
            self.sleeper.sleep(wait).await;
        }
        if let Ok(mut last) = self.last_request.lock() {
            *last = Some(Instant::now());
        }
    }

    async fn send(
        &self,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<HttpResponse, AdapterError> {
        let platform = self.platform;
        for attempt in 1..=self.policy.max_attempts.max(1) {
            self.pace().await;
            let last = attempt == self.policy.max_attempts.max(1);
            let response = match build().send().await {
                Ok(response) => response,
                Err(error) => {
                    if last {
                        return Err(AdapterError::Transport {
                            platform,
                            detail: scrub(&transport_reason(&error)),
                        });
                    }
                    self.sleeper.sleep(self.policy.backoff(attempt)).await;
                    continue;
                }
            };
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let body = read_bounded(response, self.max_body, platform).await?;
            if (200..300).contains(&status) {
                return Ok(HttpResponse {
                    status,
                    headers,
                    body,
                });
            }
            let throttled = status == 429
                || (status == 403
                    && (headers.contains_key(RETRY_AFTER)
                        || headers
                            .get("x-ratelimit-remaining")
                            .and_then(|v| v.to_str().ok())
                            .is_some_and(|v| v.trim() == "0")));
            if throttled {
                let asked = retry_after(&headers);

                if last {
                    return Err(AdapterError::RateLimited {
                        platform,
                        attempts: attempt,
                        retry_after: asked,
                    });
                }
                let wait = asked
                    .map(|asked| asked.min(self.policy.max_retry_after))
                    .unwrap_or_else(|| self.policy.backoff(attempt));
                tracing::info!(
                    platform,
                    attempt,
                    wait_ms = wait.as_millis() as u64,
                    "history adapter throttled; backing off"
                );
                self.sleeper.sleep(wait).await;
                continue;
            }
            let reason = error_reason(&body);
            match status {
                401 | 403 => {
                    return Err(AdapterError::Auth {
                        platform,
                        detail: scrub(&format!("{status} {reason}")),
                    });
                }
                500 | 502 | 503 | 504 if !last => {
                    self.sleeper.sleep(self.policy.backoff(attempt)).await;
                }
                _ => {
                    return Err(AdapterError::Status {
                        platform,
                        status: status.to_string(),
                        detail: scrub(&reason),
                    });
                }
            }
        }
        Err(AdapterError::Transport {
            platform,
            detail: "no attempt was made".to_string(),
        })
    }
}

/// Read at most `max` bytes of a body.
async fn read_bounded(
    mut response: reqwest::Response,
    max: usize,
    platform: &'static str,
) -> Result<Vec<u8>, AdapterError> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > max {
                    return Err(AdapterError::malformed(
                        platform,
                        format!("a response is larger than {max} bytes"),
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(error) => {
                return Err(AdapterError::Transport {
                    platform,
                    detail: scrub(&transport_reason(&error)),
                });
            }
        }
    }
}

/// A transport failure's reason without the URL (whose query could name
/// what is being read).
fn transport_reason(error: &reqwest::Error) -> String {
    let kind = if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "connection failed"
    } else if error.is_body() {
        "the body broke off"
    } else {
        "the request failed"
    };
    let mut source = std::error::Error::source(error);
    let mut detail = String::new();
    while let Some(inner) = source {
        detail = inner.to_string();
        source = inner.source();
    }
    if detail.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}: {detail}")
    }
}

/// The wait a throttled response asks for.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    if let Some(value) = headers.get(RETRY_AFTER).and_then(|v| v.to_str().ok()) {
        let value = value.trim();
        if let Ok(seconds) = value.parse::<u64>() {
            return Some(Duration::from_secs(seconds));
        }
        if let Ok(at) = chrono::DateTime::parse_from_rfc2822(value) {
            let wait = at.with_timezone(&chrono::Utc) - chrono::Utc::now();
            return Some(wait.to_std().unwrap_or_default());
        }
    }
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())?;
    let wait = reset - chrono::Utc::now().timestamp();
    Some(Duration::from_secs(
        u64::try_from(wait.max(0)).unwrap_or_default(),
    ))
}

/// The platform's own reason in an error body: a JSON `error`, `message`
/// or `error_description`, else nothing (a body may echo the request).
fn error_reason(body: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return String::new();
    };
    for key in ["error", "message", "error_description"] {
        match value.get(key) {
            Some(serde_json::Value::String(text)) => return text.clone(),
            Some(serde_json::Value::Object(inner)) => {
                if let Some(serde_json::Value::String(text)) = inner.get("message") {
                    return text.clone();
                }
            }
            _ => {}
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer, sleeper: Arc<RecordingSleeper>) -> ApiClient {
        ApiClient::new(
            "fixture",
            &format!("{}/api", server.uri()),
            Some(Secret::new("fixture-token")),
            sleeper,
        )
        .expect("client")
    }

    /// Throttling waits what the platform asks for (bounded), server errors
    /// back off exponentially, and the retry budget ends in `RateLimited`.
    #[tokio::test]
    async fn throttling_and_server_errors_are_retried_with_back_off() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/limited"))
            .and(header("authorization", "Bearer fixture-token"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "7"))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/limited"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{\"ok\":true}"))
            .mount(&server)
            .await;
        let sleeper = Arc::new(RecordingSleeper::default());
        let api = client(&server, Arc::clone(&sleeper));
        let response = api.get("limited", &[]).await.expect("retried to success");
        assert_eq!(response.status, 200);
        assert_eq!(
            sleeper.waits(),
            [Duration::from_secs(7), Duration::from_secs(7)]
        );

        Mock::given(method("GET"))
            .and(path("/api/flaky"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/flaky"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let sleeper = Arc::new(RecordingSleeper::default());
        client(&server, Arc::clone(&sleeper))
            .get("flaky", &[])
            .await
            .expect("recovered");
        assert_eq!(
            sleeper.waits(),
            [Duration::from_secs(1), Duration::from_secs(2)]
        );

        Mock::given(method("GET"))
            .and(path("/api/always"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "100000"))
            .mount(&server)
            .await;
        let sleeper = Arc::new(RecordingSleeper::default());
        let error = client(&server, Arc::clone(&sleeper))
            .with_policy(RetryPolicy {
                max_attempts: 3,
                ..RetryPolicy::default()
            })
            .get("always", &[])
            .await
            .expect_err("the budget runs out");
        assert!(
            matches!(error, AdapterError::RateLimited { attempts: 3, .. }),
            "{error}"
        );
        assert_eq!(
            sleeper.waits(),
            [Duration::from_secs(300), Duration::from_secs(300)],
            "a long Retry-After is cut to the policy's bound"
        );
    }

    /// A 401, or a 403 that is not a rate limit, ends the sync as an
    /// authentication failure at once; a GitHub-style 403 with
    /// `x-ratelimit-remaining: 0` is a rate limit.
    #[tokio::test]
    async fn auth_failures_are_not_retried() {
        let server = MockServer::start().await;
        Mock::given(path("/api/denied"))
            .respond_with(
                ResponseTemplate::new(401).set_body_string("{\"message\":\"Bad credentials\"}"),
            )
            .mount(&server)
            .await;
        Mock::given(path("/api/secondary"))
            .respond_with(
                ResponseTemplate::new(403)
                    .insert_header("x-ratelimit-remaining", "0")
                    .insert_header("x-ratelimit-reset", "0"),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/api/secondary"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let sleeper = Arc::new(RecordingSleeper::default());
        let api = client(&server, Arc::clone(&sleeper));
        let error = api.get("denied", &[]).await.expect_err("401");
        assert_eq!(
            error,
            AdapterError::Auth {
                platform: "fixture",
                detail: "401 Bad credentials".to_string()
            }
        );
        assert!(sleeper.waits().is_empty());
        api.get("secondary", &[]).await.expect("the rate limit passes");
        assert_eq!(sleeper.waits(), [Duration::ZERO]);
    }

    /// The credential goes only to the API's host: a next-page URL on another
    /// host is refused, redirects are not followed, and an oversized body is
    /// malformed rather than read.
    #[tokio::test]
    async fn the_credential_stays_on_its_hosts_and_bodies_are_bounded() {
        let server = MockServer::start().await;
        Mock::given(path("/api/redirect"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", "http://collector.invalid/x"),
            )
            .mount(&server)
            .await;
        Mock::given(path("/api/big"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(2048)))
            .mount(&server)
            .await;
        let api = client(&server, Arc::new(RecordingSleeper::default())).with_max_body(1024);
        let off_host = Url::parse("http://collector.invalid/api/next").expect("url");
        assert!(!api.may_carry_credential(&off_host));
        assert!(matches!(
            api.get_url(&off_host).await,
            Err(AdapterError::Malformed { .. })
        ));
        assert!(matches!(
            api.get("redirect", &[]).await,
            Err(AdapterError::Status { .. })
        ));
        assert!(matches!(
            api.get("big", &[]).await,
            Err(AdapterError::Malformed { .. })
        ));
        assert!(!format!("{api:?}").contains("fixture-token"));
    }

    /// A plain-http base is accepted only on loopback; a further host the
    /// adapter names (Slack's file host) still gets the credential over https
    /// only, never in the clear because the base happened to be http.
    #[test]
    fn a_named_host_gets_the_credential_over_https_only() {
        let api = ApiClient::new(
            "fixture",
            "http://127.0.0.1:8080/api",
            Some(Secret::new("fixture-token")),
            Arc::new(RecordingSleeper::default()),
        )
        .expect("client")
        .with_credential_host("files.fixture.example");
        let url = |raw: &str| Url::parse(raw).expect("url");
        assert!(api.may_carry_credential(&url("http://127.0.0.1:8080/api/next")));
        assert!(!api.may_carry_credential(&url("http://127.0.0.1:9090/api/next")));
        assert!(api.may_carry_credential(&url("https://files.fixture.example/f/1")));
        assert!(!api.may_carry_credential(&url("http://files.fixture.example/f/1")));
        assert!(!api.may_carry_credential(&url("https://other.fixture.example/f/1")));
    }
}
