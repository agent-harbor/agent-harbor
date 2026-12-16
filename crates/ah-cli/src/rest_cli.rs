// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for CLI commands that are thin REST clients.

use ah_rest_client::{AuthConfig, AuthMethod, RestClient};
use anyhow::{Context, Result, bail};
use clap::Args;
use reqwest::{Method, StatusCode, header::CONTENT_TYPE};
use serde::{Serialize, de::DeserializeOwned};
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;
use tracing::warn;
use url::Url;

use crate::config::Config;

/// One readiness-probe request's default budget; [`DAEMON_PROBE_TIMEOUT_ENV`]
/// overrides it ([`local_daemon_probe_timeout`]). A daemon that misses it is
/// probed again until the discovery budget runs out
/// ([`ah_server::client::daemon_discovery_timeout`]).
const LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Sets the per-request budget of the local daemon's readiness probes
/// (`/api/v1/healthz`, `/api/v1/readyz`) in whole seconds.
pub(crate) const DAEMON_PROBE_TIMEOUT_ENV: &str = "AH_DAEMON_PROBE_TIMEOUT_SECS";

/// The longest [`DAEMON_PROBE_TIMEOUT_ENV`] accepts: one year, as for the
/// other timeout variables.
const MAX_DAEMON_PROBE_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// The per-request budget of the readiness probes:
/// [`DAEMON_PROBE_TIMEOUT_ENV`] when it is set, otherwise
/// [`LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT`] (5 s).
///
/// A recorded daemon answers `/healthz` in tens of seconds, so with a fixed
/// 5 s every attempt timed out and a client waited out the whole discovery
/// budget against a daemon that answered. The variable is read once per
/// process. A value that is set but unusable is an error: it is printed on
/// stderr and logged, and the default applies.
fn local_daemon_probe_timeout() -> Duration {
    static TIMEOUT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        match resolve_local_daemon_probe_timeout(|name| std::env::var(name).ok()) {
            Ok(timeout) => timeout,
            Err(invalid) => {
                tracing::error!(name = DAEMON_PROBE_TIMEOUT_ENV, "{invalid}");
                let _ = write_stderr_line(format!("ah: error: {invalid}"));
                LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT
            }
        }
    })
}

/// [`local_daemon_probe_timeout`] for an environment given as `lookup`
/// (which receives the variable name). Unset or blank is the 5 s default; a
/// set value must be a whole number of seconds from 1 to one year, the rules
/// of `AH_DB_ACQUIRE_TIMEOUT_SECS`. The error names the variable and the value.
fn resolve_local_daemon_probe_timeout(
    lookup: impl FnOnce(&str) -> Option<String>,
) -> std::result::Result<Duration, String> {
    let Some(raw) = lookup(DAEMON_PROBE_TIMEOUT_ENV).filter(|raw| !raw.trim().is_empty()) else {
        return Ok(LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT);
    };
    let invalid = |problem: &str| {
        format!(
            "{DAEMON_PROBE_TIMEOUT_ENV}={raw:?} is not a usable readiness probe timeout \
             ({problem}); using the default of {} s. Write a whole number of seconds from 1 \
             to {}",
            LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT.as_secs(),
            MAX_DAEMON_PROBE_TIMEOUT.as_secs()
        )
    };
    // Only ASCII digits: `u64::from_str` would also take a leading `+`.
    let digits = raw.trim();
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("it is not a whole number of seconds"));
    }
    let Ok(seconds) = digits.parse::<u64>() else {
        return Err(invalid("it is longer than one year"));
    };
    let timeout = Duration::from_secs(seconds);
    if timeout.is_zero() {
        return Err(invalid("zero would make every probe fail at once"));
    }
    if timeout > MAX_DAEMON_PROBE_TIMEOUT {
        return Err(invalid("it is longer than one year"));
    }
    Ok(timeout)
}
/// The pause between readiness-probe attempts.
const LOCAL_DAEMON_PROBE_RETRY_INTERVAL: Duration = Duration::from_millis(500);
const LOCAL_DAEMON_RESTART_GRACE: Duration = Duration::from_secs(5);
const LOCAL_DAEMON_RESTART_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy)]
enum LocalDaemonEnsureMode {
    Strict,
    Observer,
    /// [`Self::Strict`], spawning the daemon from this executable — and
    /// telling it to launch sessions with this executable — whatever `AH_BIN`
    /// says.
    ThisBuild,
}

impl LocalDaemonEnsureMode {
    fn payload_version_match(self) -> ah_server::client::PayloadVersionMatch {
        match self {
            Self::Strict | Self::ThisBuild => ah_server::client::PayloadVersionMatch::Exact,
            Self::Observer => ah_server::client::PayloadVersionMatch::AllowAny,
        }
    }

    /// Whether this command replaces a running daemon that answered its
    /// readiness probe with "not ready" (HTTP 503 from `/readyz`). Only a
    /// command about to create work does; a read-only observer reports it.
    fn replaces_unready_daemon(self) -> bool {
        matches!(self, Self::Strict | Self::ThisBuild)
    }
}

/// Common target/authentication flags for REST-backed CLI commands.
#[derive(Debug, Clone, Default, Args)]
pub struct RestTargetArgs {
    /// The server to talk to, as a `[servers.<name>]` catalog name or a raw
    /// http(s) URL. Resolved exactly as `ah login --server` resolves it, and
    /// authenticated with the session `ah login` stored for it (renewed when
    /// expired) or else the catalog entry's API key. Takes precedence over
    /// `--remote-server`.
    #[arg(long = "server", value_name = "NAME|URL")]
    pub server: Option<String>,

    /// Agent Harbor REST service, as a raw http(s) URL or a catalog name
    /// (resolved like `--server`).
    #[arg(long = "remote-server", value_name = "NAME|URL")]
    pub remote_server: Option<String>,

    /// API key for `Authorization: ApiKey ...`.
    #[arg(long = "api-key")]
    pub api_key: Option<String>,

    /// Bearer token for `Authorization: Bearer ...`.
    #[arg(long = "bearer-token")]
    pub bearer_token: Option<String>,

    /// Active team id for team-scoped requests (Org-Team OT2). Sent as the
    /// `X-AH-Team` header. Falls back to the `AH_TEAM` environment variable.
    #[arg(long = "team")]
    pub team: Option<String>,

    /// Direct REST API base URL (`--api-base-url` / `AH_API_BASE_URL`).
    ///
    /// When present, the CLI talks straight to this server and
    /// auto-daemonization is bypassed entirely (`specs/Remote-Mode.md` §4).
    /// This is NOT a per-subcommand clap flag: the canonical `--api-base-url`
    /// flag is declared globally on `ah` (see `Cli` in `lib.rs`) and re-exported
    /// as the `AH_API_BASE_URL` environment variable during startup. The
    /// resolver ([`resolve_target_endpoint`]) reads this field first and falls
    /// back to that environment variable, so tests can set it directly while the
    /// runtime populates it from the ambient environment. Marked `#[arg(skip)]`
    /// so clap treats it as a plain field rather than a duplicate argument.
    #[arg(skip)]
    pub api_base_url: Option<String>,
}

/// Where a REST-backed CLI command should send its requests.
///
/// This is the single decision point for the local-vs-remote routing that
/// `specs/Remote-Mode.md` §2 describes. Every REST client builder resolves one
/// of these before building an [`RestTarget`], and the daemon-spawning path is
/// reachable ONLY from [`TargetEndpoint::LocalDaemon`] — so selecting
/// [`TargetEndpoint::DirectRemote`] structurally guarantees the
/// auto-daemonization bypass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetEndpoint {
    /// Direct API Server Mode (`--api-base-url` / `AH_API_BASE_URL`): a thin
    /// REST client that talks straight to this base URL. Auto-daemonization is
    /// skipped entirely — no local daemon is discovered, spawned, or consulted.
    DirectRemote(String),
    /// An explicitly configured remote server (`--server`, `--remote-server`,
    /// `AH_REMOTE_SERVER`, `AH_REST_BASE_URL`, or a configured
    /// `remote-server`), as given: a URL or a `[servers.<name>]` catalog name.
    /// Used directly without spawning a local daemon.
    Configured(String),
    /// No explicit target was named: fall back to the local resident daemon,
    /// spawning or discovering it per the caller's daemon policy.
    LocalDaemon,
}

/// A request of [`RestTarget`] that was not sent, or not sent again, because
/// renewing its credential failed: before the request, for a credential known
/// to be expired, or after the server refused it with `401`. It reads as the
/// renewal's own sentence, as the plain message it replaced did; its type lets
/// a caller tell a refused credential from a connection that failed (whose
/// error carries the [`reqwest::Error`]), as `ah fleet balance`'s exit
/// statuses do (`specs/CLI/fleet.md`).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CredentialRenewalFailed(pub String);

impl CredentialRenewalFailed {
    fn error(error: &ah_rest_client::RestClientError) -> anyhow::Error {
        anyhow::Error::new(Self(describe_rest_client_error(error)))
    }
}

/// Resolved REST target with both the typed low-level client and raw helpers.
#[derive(Debug, Clone)]
pub struct RestTarget {
    client: RestClient,
    http: reqwest::Client,
    base_url: Url,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDocument {
    pub bytes: Vec<u8>,
    pub status: StatusCode,
    pub content_type: Option<String>,
}

impl RestTargetArgs {
    pub fn client(&self, config: &Config) -> Result<RestTarget> {
        RestTarget::from_args(self, config)
    }

    /// Resolve an explicit REST target, or fall back to an already-running
    /// local daemon without spawning one.
    pub fn client_or_local_daemon(&self, config: &Config) -> Result<RestTarget> {
        RestTarget::from_args_or_local_daemon(self, config)
    }

    /// Resolve an explicit REST target, or ensure the local daemon is running
    /// and use its advertised REST endpoint.
    pub async fn client_or_start_local_daemon(&self, config: &Config) -> Result<RestTarget> {
        RestTarget::from_args_or_start_local_daemon(self, config).await
    }

    /// [`Self::client_or_start_local_daemon`], starting the daemon (when it is
    /// not running, or is another version) from this executable rather than an
    /// ambient `AH_BIN`, which may name an older activated installation.
    pub async fn client_or_start_local_daemon_from_this_build(
        &self,
        config: &Config,
    ) -> Result<RestTarget> {
        RestTarget::from_args_or_start_local_daemon_with_mode(
            self,
            config,
            LocalDaemonEnsureMode::ThisBuild,
        )
        .await
    }

    /// Resolve an explicit REST target, or ensure the local daemon is available
    /// using observer-safe discovery.
    pub async fn client_or_observe_local_daemon(&self, config: &Config) -> Result<RestTarget> {
        RestTarget::from_args_or_start_local_daemon_with_mode(
            self,
            config,
            LocalDaemonEnsureMode::Observer,
        )
        .await
    }

    /// A client for a base URL this process already resolved (a session's
    /// advertised owner, this machine's daemon), with the flags' credential.
    pub fn client_for_base_url(&self, base_url: &str) -> Result<RestTarget> {
        validate_auth_args(self)?;
        RestTarget::from_base_url(base_url, resolve_auth(self))
    }

    /// A client for `server` — a `[servers.<name>]` catalog name or a raw
    /// http(s) URL — resolved and authenticated as `--server` is
    /// ([`crate::server_access`]). An explicit credential on these flags wins.
    pub fn client_for_server(&self, server: &str, config: &Config) -> Result<RestTarget> {
        RestTarget::for_server(self, config, server)
    }

    /// [`Self::client_for_server`] against an explicit lookup context, for a
    /// caller that holds no typed `Config` (`ah agent start`).
    pub fn client_for_server_in(
        &self,
        server: &str,
        ctx: &crate::server_access::ServerAccessContext,
    ) -> Result<RestTarget> {
        RestTarget::for_server_in(self, ctx, server)
    }

    pub fn has_configured_base_url(&self, config: &Config) -> bool {
        // A direct `--api-base-url` counts as an explicitly targeted server too,
        // so a direct-remote command never chases a session's advertised owner.
        !matches!(
            resolve_target_endpoint(self, config),
            TargetEndpoint::LocalDaemon
        )
    }
}

impl RestTarget {
    pub fn from_args(args: &RestTargetArgs, config: &Config) -> Result<Self> {
        Self::from_args_with_local(args, config, false)
    }

    pub fn from_args_or_local_daemon(args: &RestTargetArgs, config: &Config) -> Result<Self> {
        Self::from_args_with_local(args, config, true)
    }

    fn from_args_with_local(
        args: &RestTargetArgs,
        config: &Config,
        allow_local_daemon: bool,
    ) -> Result<Self> {
        validate_auth_args(args)?;
        match resolve_target_endpoint(args, config) {
            // Both the direct-remote bypass and a configured remote server use
            // the server directly, without ever touching the local daemon.
            TargetEndpoint::DirectRemote(server) | TargetEndpoint::Configured(server) => {
                Self::for_server(args, config, &server)
            }
            TargetEndpoint::LocalDaemon => {
                if !allow_local_daemon {
                    bail!(
                        "REST command requires --server, --api-base-url, --remote-server, AH_API_BASE_URL, AH_REMOTE_SERVER, AH_REST_BASE_URL, or configured remote-server"
                    );
                }
                let base_url = discover_local_daemon_rest_base_url()?;
                Self::from_base_url(&base_url, resolve_auth(args))
            }
        }
    }

    pub async fn from_args_or_start_local_daemon(
        args: &RestTargetArgs,
        config: &Config,
    ) -> Result<Self> {
        Self::from_args_or_start_local_daemon_with_mode(args, config, LocalDaemonEnsureMode::Strict)
            .await
    }

    async fn from_args_or_start_local_daemon_with_mode(
        args: &RestTargetArgs,
        config: &Config,
        mode: LocalDaemonEnsureMode,
    ) -> Result<Self> {
        validate_auth_args(args)?;

        // `DirectRemote` (--api-base-url / AH_API_BASE_URL) and a configured
        // remote server both use the server directly. Only `LocalDaemon`
        // reaches `ensure_local_daemon_rest_base_url`, which is the sole caller
        // of `ah_server::ensure_daemon_running` on this path — so the
        // direct-remote bypass is structural (Remote-Mode.md §4).
        match resolve_target_endpoint(args, config) {
            TargetEndpoint::DirectRemote(server) | TargetEndpoint::Configured(server) => {
                Self::for_server(args, config, &server)
            }
            TargetEndpoint::LocalDaemon => {
                let auth = resolve_auth(args);
                let base_url = ensure_local_daemon_rest_base_url(&auth, mode).await?;
                Self::from_base_url(&base_url, auth)
            }
        }
    }

    /// A target for a remote `server` (catalog name or URL): resolved and
    /// authenticated by [`crate::server_access::resolve_server_access`], unless
    /// the flags or their environment variables carry an explicit credential,
    /// which is the caller's and wins.
    fn for_server(args: &RestTargetArgs, config: &Config, server: &str) -> Result<Self> {
        let ctx = crate::server_access::ServerAccessContext::for_config(config);
        Self::for_server_in(args, &ctx, server)
    }

    /// [`Self::for_server`] against an explicit lookup context.
    fn for_server_in(
        args: &RestTargetArgs,
        ctx: &crate::server_access::ServerAccessContext,
        server: &str,
    ) -> Result<Self> {
        validate_auth_args(args)?;
        let access = crate::server_access::resolve_server_access(server, ctx)?;
        let template = resolve_auth(args);
        let client = if matches!(template.method, AuthMethod::None) {
            access.rest_client(template)?
        } else {
            validate_http_base_url(access.url.clone())?;
            RestClient::from_url(&access.url, template)
                .with_context(|| format!("invalid REST base URL: {}", access.url))?
        };
        Self::from_client(client)
    }

    /// This machine's daemon, whatever server the flags or the configuration
    /// name: for a command that answers from this machine before it asks a
    /// server (`ah session run`, whose local session is in no server's
    /// catalog). Observer-safe, as the attach's own daemon lookup is: a daemon
    /// of another version is used, not replaced. The caller decides whether
    /// asking is allowed at all; a direct `--api-base-url` never reaches here
    /// (`specs/Remote-Mode.md` §4).
    pub(crate) async fn this_machines_daemon() -> Result<Self> {
        let auth = resolve_auth(&RestTargetArgs::default());
        let base_url =
            ensure_local_daemon_rest_base_url(&auth, LocalDaemonEnsureMode::Observer).await?;
        Self::from_base_url(&base_url, auth)
    }

    pub(crate) fn from_base_url(base_url: &str, auth: AuthConfig) -> Result<Self> {
        let client = RestClient::from_url(base_url, auth)
            .with_context(|| format!("invalid REST base URL: {base_url}"))?;
        Self::from_client(client)
    }

    /// A target at `base_url` authenticated with an enrolled executor's
    /// recording-upload token (`Authorization: AhRecordingToken`), renewed
    /// through `renewal` when the hub refuses it
    /// (Self-Hosted-Fleet.md §3.5, "The executor's recording credential").
    pub(crate) fn with_recording_credential(
        base_url: &str,
        token: ah_rest_client::AuthMethod,
        renewal: std::sync::Arc<dyn ah_rest_client::CredentialRenewal>,
    ) -> Result<Self> {
        let auth = AuthConfig {
            method: token,
            ..AuthConfig::default()
        };
        let client = RestClient::from_url(base_url, auth)
            .with_context(|| format!("invalid REST base URL: {base_url}"))?
            .with_credential_renewal(renewal);
        Self::from_client(client)
    }

    fn from_client(client: RestClient) -> Result<Self> {
        let base_url = client.base_url().clone();
        let http = ah_rest_client::trust::client_builder(base_url.as_str())
            .no_proxy()
            .build()
            .context("failed to build REST HTTP client")?;

        Ok(Self {
            client,
            http,
            base_url,
        })
    }

    pub fn rest_client(&self) -> &RestClient {
        &self.client
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// The headers of the credential the client currently presents (renewed
    /// when it was a stored session that has been renewed).
    fn auth_headers(&self) -> Result<reqwest::header::HeaderMap> {
        self.client.effective_auth().headers().map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Send the request `build` produces with the current credential: renewed
    /// first when it is known to be expired, and once more after a `401` when
    /// the client can renew it (a stored session).
    async fn send_authorized<F>(&self, build: F) -> Result<reqwest::Response>
    where
        F: Fn(reqwest::header::HeaderMap) -> reqwest::RequestBuilder,
    {
        self.client
            .ensure_fresh_credential()
            .await
            .map_err(|e| CredentialRenewalFailed::error(&e))?;
        let response = build(self.auth_headers()?).send().await.context("REST request failed")?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let renewed = self
            .client
            .renew_after_unauthorized()
            .await
            .map_err(|e| CredentialRenewalFailed::error(&e))?;
        if !renewed {
            return Ok(response);
        }
        build(self.auth_headers()?).send().await.context("REST request failed")
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request_json(Method::GET, path, Option::<&()>::None).await
    }

    /// [`Self::get_json`], answering `None` when the server says the resource
    /// does not exist (HTTP 404) rather than failing.
    pub async fn get_json_optional<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let url = self.url(path)?;
        let response = self
            .send_authorized(|headers| self.http.get(url.clone()).headers(headers))
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        self.handle_json_response(response).await.map(Some)
    }

    pub async fn post_json<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.request_json(Method::POST, path, Some(body)).await
    }

    /// [`Self::post_json`] with `extra` headers beside the credential's: an
    /// approval front-end's decision proof (APR-AREQ12).
    pub async fn post_json_with_headers<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
        extra: reqwest::header::HeaderMap,
    ) -> Result<T> {
        let url = self.url(path)?;
        let body = serde_json::to_value(body).context("encode the request body")?;
        let response = self
            .send_authorized(|headers| {
                self.http.post(url.clone()).headers(headers).headers(extra.clone()).json(&body)
            })
            .await?;
        self.handle_json_response(response).await
    }

    pub async fn put_json<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.request_json(Method::PUT, path, Some(body)).await
    }

    pub async fn patch_json<T: DeserializeOwned, B: Serialize>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.request_json(Method::PATCH, path, Some(body)).await
    }

    pub async fn delete_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request_json(Method::DELETE, path, Option::<&()>::None).await
    }

    pub async fn post_empty(&self, path: &str) -> Result<serde_json::Value> {
        self.request_json(Method::POST, path, Some(&serde_json::json!({}))).await
    }

    pub async fn delete_empty_ok(&self, path: &str) -> Result<serde_json::Value> {
        self.request_json(Method::DELETE, path, Option::<&()>::None).await
    }

    /// `DELETE path` with `body` as its JSON body when there is one.
    pub async fn delete_with_body<B: Serialize>(
        &self,
        path: &str,
        body: Option<&B>,
    ) -> Result<serde_json::Value> {
        self.request_json(Method::DELETE, path, body).await
    }

    pub async fn put_bytes_json<T: DeserializeOwned>(
        &self,
        path: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<T> {
        let url = self.url(path)?;
        let response = self
            .send_authorized(|headers| {
                let mut req = self.http.put(url.clone()).headers(headers).body(bytes.clone());
                if let Some(content_type) = content_type {
                    req = req.header(CONTENT_TYPE, content_type);
                }
                req
            })
            .await?;
        self.handle_json_response(response).await
    }

    /// `POST path` with a raw body of `content_type` and the extra `headers`,
    /// decoding a JSON answer; for the binary recording upload
    /// (`recording/append`, `application/vnd.ah.ahr-frames`).
    pub async fn post_bytes_json<T: DeserializeOwned>(
        &self,
        path: &str,
        bytes: Vec<u8>,
        content_type: &str,
        headers: &[(&str, String)],
    ) -> Result<T> {
        let url = self.url(path)?;
        let response = self
            .send_authorized(|auth| {
                let mut request = self
                    .http
                    .post(url.clone())
                    .headers(auth)
                    .header(CONTENT_TYPE, content_type)
                    .body(bytes.clone());
                for (name, value) in headers {
                    request = request.header(*name, value.as_str());
                }
                request
            })
            .await?;
        self.handle_json_response(response).await
    }

    /// `GET path` returning the status and body whatever the status: the
    /// [`Self::send_json_status`] of a binary download. An `Err` means no
    /// HTTP answer was obtained.
    pub async fn get_raw_with_status(&self, path: &str) -> Result<RawDocument> {
        let url = self.url(path)?;
        let response = self
            .send_authorized(|headers| self.http.get(url.clone()).headers(headers))
            .await?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        let bytes = response.bytes().await.context("failed to read REST response")?.to_vec();
        Ok(RawDocument {
            bytes,
            status,
            content_type,
        })
    }

    pub async fn get_raw(&self, path: &str) -> Result<RawDocument> {
        let url = self.url(path)?;
        let response = self
            .send_authorized(|headers| self.http.get(url.clone()).headers(headers))
            .await?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            bail!("{}", describe_refusal(status, &text));
        }
        let bytes = response.bytes().await.context("failed to read REST response")?.to_vec();
        Ok(RawDocument {
            bytes,
            status,
            content_type,
        })
    }

    /// Send `method path` (with an optional JSON body) presenting the
    /// target's credential, and return the status and body text **whatever
    /// the status**. An `Err` means no HTTP answer was obtained (transport
    /// failure, or a stored session that could not be renewed). For callers
    /// that must tell refusals apart (`404` "not registered" from `403`
    /// "device revoked", say) instead of reading an error string.
    pub async fn send_json_status<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<(StatusCode, String)> {
        let (status, _, text) = self.send_json_typed(method, path, body).await?;
        Ok((status, text))
    }

    /// [`Self::send_json_status`], also returning the answer's
    /// `Content-Type` (when it has one), for callers that must tell a JSON
    /// answer from a page some other handler served at the same path.
    pub async fn send_json_typed<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<(StatusCode, Option<String>, String)> {
        let url = self.url(path)?;
        let body = body.map(serde_json::to_value).transpose().context("encode the request body")?;
        let response = self
            .send_authorized(|headers| {
                let mut request = self.http.request(method.clone(), url.clone()).headers(headers);
                if let Some(body) = body.as_ref() {
                    request = request.json(body);
                }
                request
            })
            .await?;
        let status = response.status();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(ToOwned::to_owned);
        let text = response.text().await.context("failed to read REST response")?;
        Ok((status, content_type, text))
    }

    async fn request_json<T: DeserializeOwned, B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<T> {
        let url = self.url(path)?;
        let body = body.map(serde_json::to_value).transpose().context("encode the request body")?;
        let response = self
            .send_authorized(|headers| {
                let mut request = self.http.request(method.clone(), url.clone()).headers(headers);
                if let Some(body) = body.as_ref() {
                    request = request.json(body);
                }
                request
            })
            .await?;
        self.handle_json_response(response).await
    }

    async fn handle_json_response<T: DeserializeOwned>(
        &self,
        response: reqwest::Response,
    ) -> Result<T> {
        let status = response.status();
        let text = response.text().await.context("failed to read REST response")?;
        if !status.is_success() {
            bail!("{}", describe_refusal(status, &text));
        }
        if text.trim().is_empty() {
            serde_json::from_value(serde_json::Value::Null)
                .context("REST response body was empty and could not be decoded")
        } else {
            serde_json::from_str(&text).with_context(|| {
                format!("failed to decode REST JSON response from {status}: {text}")
            })
        }
    }

    fn url(&self, path: &str) -> Result<Url> {
        if path.starts_with("http://") || path.starts_with("https://") {
            Url::parse(path).context("invalid absolute REST URL")
        } else {
            self.base_url.join(path).context("invalid REST path")
        }
    }
}

pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    write_stdout_line(&serde_json::to_string_pretty(value)?)
}

pub fn print_json_value(value: serde_json::Value) -> Result<()> {
    write_stdout_line(&serde_json::to_string_pretty(&value)?)
}

pub fn write_stdout(text: impl AsRef<str>) -> Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_ref().as_bytes()).context("failed to write stdout")
}

pub fn write_stdout_line(text: impl AsRef<str>) -> Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_ref().as_bytes()).context("failed to write stdout")?;
    stdout.write_all(b"\n").context("failed to write stdout")
}

/// The user-facing sentence for a REST client error.
///
/// A server refusal is rendered from its problem document (RFC 9457,
/// <https://www.rfc-editor.org/rfc/rfc9457>) as `<status>: <detail>`, followed
/// by one line per `errors` entry, sorted by key, instead of the `Debug` dump
/// of the whole structure. A placement refusal, for example, carries the
/// connected executors there (Self-Hosted-Fleet.md §3.4). Every other error
/// keeps its own `Display`.
#[must_use]
pub fn describe_rest_client_error(error: &ah_rest_client::RestClientError) -> String {
    let ah_rest_client::RestClientError::ServerError { status, details } = error else {
        return error.to_string();
    };
    let detail = if details.detail.trim().is_empty() {
        details.title.as_str()
    } else {
        details.detail.as_str()
    };
    let mut message = format!("{status}: {detail}");
    let mut keys: Vec<&String> = details.errors.keys().collect();
    keys.sort();
    for key in keys {
        for value in &details.errors[key] {
            message.push_str(&format!("\n  {key}: {value}"));
        }
    }
    message
}

/// The user-facing sentence for a refusal `status` whose body is `text`, for
/// the requests this module sends itself rather than through
/// [`RestClient`].
///
/// A body that is a problem document (RFC 9457,
/// <https://www.rfc-editor.org/rfc/rfc9457#section-3.1>) carrying only the
/// members [`ah_rest_api_contract::ProblemDetails`] models reads like a
/// [`ah_rest_client::RestClientError::ServerError`]: its title, detail,
/// status and field errors. Any other body, including a problem with
/// extension members the sentence would drop, is kept verbatim after the
/// status.
#[must_use]
pub fn describe_refusal(status: StatusCode, text: &str) -> String {
    const PROBLEM_MEMBERS: [&str; 6] = ["type", "title", "status", "detail", "errors", "instance"];
    let plain_problem = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .filter(|body| {
            body.as_object().is_some_and(|members| {
                members.keys().all(|key| PROBLEM_MEMBERS.contains(&key.as_str()))
            })
        })
        .and_then(|body| serde_json::from_value::<ah_rest_api_contract::ProblemDetails>(body).ok());
    match plain_problem {
        Some(problem) => problem.describe_with_status(Some(status.as_u16())),
        None if text.trim().is_empty() => format!("REST request failed with HTTP {status}"),
        None => format!("REST request failed with HTTP {status}: {text}"),
    }
}

/// Write one line of user-facing output (a warning, not a log record) to
/// stderr. Unlike `tracing`, it is shown whatever the log level.
pub fn write_stderr_line(text: impl AsRef<str>) -> Result<()> {
    let mut stderr = io::stderr().lock();
    stderr.write_all(text.as_ref().as_bytes()).context("failed to write stderr")?;
    stderr.write_all(b"\n").context("failed to write stderr")
}

pub fn encode_path_segment_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                encoded.push(*byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// Resolve the [`TargetEndpoint`] for a REST-backed command.
///
/// `--api-base-url` / `AH_API_BASE_URL` wins over every other target source and
/// selects [`TargetEndpoint::DirectRemote`], which is the ONLY value that
/// bypasses auto-daemonization (`specs/Remote-Mode.md` §4). A configured remote
/// server (flag/env/config) selects [`TargetEndpoint::Configured`]; otherwise
/// the command falls back to the local daemon.
pub fn resolve_target_endpoint(args: &RestTargetArgs, config: &Config) -> TargetEndpoint {
    if let Some(url) = direct_api_base_url_for(args) {
        return TargetEndpoint::DirectRemote(url);
    }
    if let Some(url) = configured_base_url(args, config) {
        return TargetEndpoint::Configured(url);
    }
    TargetEndpoint::LocalDaemon
}

/// The explicit Direct API base URL, if any: the `api_base_url` field (set
/// directly in tests, or programmatically) takes precedence over the
/// `AH_API_BASE_URL` environment variable that `ah` re-exports at startup from
/// the global `--api-base-url` flag.
///
/// Exposed so command handlers that route their own transport (e.g. the
/// terminal WebSocket in `ah session attach`) can honour the same precedence.
pub fn direct_api_base_url_for(args: &RestTargetArgs) -> Option<String> {
    args.api_base_url
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| env_nonempty("AH_API_BASE_URL"))
}

fn configured_base_url(args: &RestTargetArgs, config: &Config) -> Option<String> {
    args.server
        .clone()
        .or_else(|| args.remote_server.clone())
        .or_else(|| config.startup().remote_server.clone())
        .or_else(|| config.network().service_base_url.clone())
        .or_else(|| std::env::var("AH_REMOTE_SERVER").ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("AH_REST_BASE_URL").ok().filter(|s| !s.is_empty()))
}

fn validate_http_base_url(base: String) -> Result<String> {
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        bail!("the server URL '{base}' is not an http(s) URL");
    }

    Ok(base)
}

pub(crate) fn discover_local_daemon_rest_base_url() -> Result<String> {
    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    local_daemon_rest_base_url_from_pid_file(&pid_file_path)
}

/// Make sure this host's local daemon is up, starting it if it is not.
///
/// For a launcher that is about to write a `running` session row it does not
/// own through the daemon: the daemon's startup sweep marks every `running` row
/// it finds stopped, on the reasoning that a fresh daemon owns no live session.
/// A row written while no daemon was up is therefore swept the moment the
/// launch's own recorder autostarts one — which is how a detached empty start's
/// session read `stopped` seconds after it was printed, while its agent was
/// still running
/// (issue `2026-10-07-a-detached-empty-start-hands-back-an-id-no-agent-listens-on`, fixed in `842444bfe7`).
/// Starting the daemon first puts the sweep before the row instead of after it.
///
/// Strict version matching, because the caller is about to create a session.
pub(crate) async fn ensure_local_daemon_started() -> Result<()> {
    ensure_local_daemon_rest_base_url(&AuthConfig::default(), LocalDaemonEnsureMode::Strict)
        .await
        .map(|_| ())
}

async fn ensure_local_daemon_rest_base_url(
    auth: &AuthConfig,
    mode: LocalDaemonEnsureMode,
) -> Result<String> {
    let opts = local_daemon_ensure_options(mode)?;
    let stream = crate::daemon::launchd_start::ensure_daemon_running(opts)
        .await
        .context("ensuring local daemon REST endpoint is available")?;
    drop(stream);

    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    ready_local_daemon_base_url(
        &pid_file_path,
        auth,
        mode,
        ah_server::client::daemon_discovery_timeout(),
        || async move {
            let opts = local_daemon_ensure_options(mode)?;
            let stream = crate::daemon::launchd_start::ensure_daemon_running(opts)
                .await
                .context("ensuring restarted local daemon REST endpoint is available")?;
            drop(stream);
            Ok(())
        },
    )
    .await
}

/// What a client does about the local daemon whose readiness probe failed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UnhealthyLocalDaemonAction {
    /// Replace it; the reason is shown to the user.
    Replace { reason: String },
    /// Leave it running and fail, saying why.
    LeaveRunning { reason: String },
}

/// Decide what to do about the local daemon whose readiness probe failed with
/// `probe_error`; `daemon_running` says whether the process the PID file
/// records is still running ([`local_daemon_is_running`]).
///
/// A client replaces only a daemon proven dead or proven unable to serve, and
/// never one that is merely slow. A probe that timed out or could not connect
/// says nothing about a running daemon except that it did not answer within
/// [`LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT`]: on a loaded host, or under a
/// recorder or tracer, a healthy daemon misses that budget, and killing it
/// (SIGTERM, then SIGKILL) took down every session it served. So:
///
/// - the recorded process is gone: replace it, whatever the command (its PID
///   file is stale and nothing is killed);
/// - it is running and answered `/readyz` with HTTP 503 (its session schema is
///   not ready): a command about to create work replaces it; a read-only
///   observer such as `ah session list` reports it;
/// - it is running and did not answer, or answered anything else: leave it
///   running and report.
fn unhealthy_local_daemon_action(
    mode: LocalDaemonEnsureMode,
    daemon_running: bool,
    runs_this_binary: bool,
    probe_error: &anyhow::Error,
) -> UnhealthyLocalDaemonAction {
    if !daemon_running {
        return UnhealthyLocalDaemonAction::Replace {
            reason: "the daemon process the PID file records is not running".to_string(),
        };
    }
    if local_daemon_session_probe_failure_is_restartable(probe_error) && runs_this_binary {
        return UnhealthyLocalDaemonAction::LeaveRunning {
            reason: "it answered its readiness probe with HTTP 503 until the discovery budget \
                     ran out (its session database is busy, or its schema is not ready), and \
                     it runs this client's own binary, which no client stops"
                .to_string(),
        };
    }
    if local_daemon_session_probe_failure_is_restartable(probe_error) {
        let reason = "it answered its readiness probe with HTTP 503: its session database \
                      schema is not ready"
            .to_string();
        return if mode.replaces_unready_daemon() {
            UnhealthyLocalDaemonAction::Replace { reason }
        } else {
            UnhealthyLocalDaemonAction::LeaveRunning {
                reason: format!("{reason}, and a read-only command does not replace a daemon"),
            }
        };
    }
    UnhealthyLocalDaemonAction::LeaveRunning {
        reason: "it did not pass its readiness probe within the discovery budget, which a \
                 running daemon misses when it is slow (a loaded host, a recorder) as well as \
                 when it is wedged"
            .to_string(),
    }
}

/// The REST base URL of the local daemon recorded in `pid_file_path`, once it
/// passes its readiness probe.
///
/// A running daemon that does not answer yet (a loaded host, a recorder) is
/// probed again until `budget` (the discovery timeout in production) runs out.
/// The first miss is announced on stderr, so a long wait is not silent. A
/// daemon that is gone, or that answered "not ready" (HTTP 503), is decided at
/// once ([`unhealthy_local_daemon_action`]). `respawn` starts a replacement
/// after this has stopped the daemon it judged.
async fn ready_local_daemon_base_url<F, Fut>(
    pid_file_path: &Path,
    auth: &AuthConfig,
    mode: LocalDaemonEnsureMode,
    budget: Duration,
    respawn: F,
) -> Result<String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut base_url = local_daemon_rest_base_url_from_pid_file(pid_file_path)?;
    let started = Instant::now();
    let mut announced = false;
    let (first_error, recorded_pid, daemon_running) = loop {
        let recorded_pid = recorded_local_daemon_pid(pid_file_path);
        let error = match probe_local_daemon_ready(&base_url, auth).await {
            Ok(()) => return Ok(base_url),
            Err(error) => error,
        };
        record_last_local_daemon_probe_error(&error);
        let daemon_running = recorded_daemon_running(pid_file_path, recorded_pid);
        // A 503 ends the wait at once only when it would replace the daemon:
        // one of this client's own binary is never replaced, and its 503 (a
        // busy database answers so too) is waited out like a timeout.
        let replaceable_503 = local_daemon_session_probe_failure_is_restartable(&error)
            && mode.replaces_unready_daemon()
            && !local_daemon_runs_this_binary(pid_file_path, recorded_pid);
        if !daemon_running || replaceable_503 || started.elapsed() >= budget {
            break (error, recorded_pid, daemon_running);
        }
        if !announced {
            announced = true;
            let _ = write_stderr_line(format!(
                "ah: the {} recorded in {} has not answered yet ({error:#}); waiting up to {budget:?} \
                 (AH_DAEMON_DISCOVERY_TIMEOUT)",
                describe_local_daemon(recorded_pid),
                pid_file_path.display()
            ));
        }
        // A hot upgrade may have replaced the daemon (and its port) meanwhile.
        match next_local_daemon_base_url(pid_file_path, started, budget).await {
            Ok(url) => base_url = url,
            Err(lost) => break lost,
        }
    };
    let daemon = describe_local_daemon(recorded_pid);
    let runs_this_binary =
        daemon_running && local_daemon_runs_this_binary(pid_file_path, recorded_pid);
    match unhealthy_local_daemon_action(mode, daemon_running, runs_this_binary, &first_error) {
        UnhealthyLocalDaemonAction::Replace { reason } => {
            warn!(
                error = %first_error,
                pid_file = %pid_file_path.display(),
                reason,
                "local daemon REST health readiness probe failed; restarting local daemon once"
            );
            // Shown whatever the log level: replacing the daemon ends the
            // sessions it runs, so the user learns why it happened.
            let _ = write_stderr_line(format!(
                "ah: replacing the {daemon} recorded in {}: {reason}",
                pid_file_path.display()
            ));
            restart_local_daemon_from_pid_file(pid_file_path, recorded_pid)
                .await
                .context("restarting unhealthy local daemon")?;
            respawn().await?;

            let restarted_base_url = local_daemon_rest_base_url_from_pid_file(pid_file_path)?;
            probe_local_daemon_ready(&restarted_base_url, auth)
                .await
                .with_context(|| {
                    format!(
                        "local daemon REST remained unhealthy after restart; first failure: {first_error:#}"
                    )
                })?;
            Ok(restarted_base_url)
        }
        UnhealthyLocalDaemonAction::LeaveRunning { reason } => {
            let waited = started.elapsed();
            let stop = match recorded_pid {
                Some(pid) => format!("`kill {pid}`"),
                None => "stopping the process that holds its instance lock".to_string(),
            };
            Err(first_error).with_context(|| {
                format!(
                    "the {daemon} recorded in {} is running but not ready after {waited:.1?}: \
                     {reason}. `ah` left it running. Retry once it answers (raise \
                     AH_DAEMON_DISCOVERY_TIMEOUT to wait longer), see `ah daemon status`, or, if \
                     it is wedged, stop it with {stop}",
                    pid_file_path.display()
                )
            })
        }
    }
}

/// After a pause, the REST base URL the PID file advertises now, for the next
/// readiness-probe attempt.
///
/// During a hot upgrade there is always a window with no PID file: the
/// predecessor has removed its file, and the successor writes one only after
/// its database open and migration (minutes under a recorder), while one of
/// them holds the instance lock. That window is waited out until `budget`
/// (counted from `started`) runs out, the same way discovery waits for a lock
/// holder without a PID file. Any other failure to read a target ends the wait
/// with the error, the pid the PID file records (if any), and whether the
/// daemon is running.
async fn next_local_daemon_base_url(
    pid_file_path: &Path,
    started: Instant,
    budget: Duration,
) -> std::result::Result<String, (anyhow::Error, Option<u32>, bool)> {
    loop {
        tokio::time::sleep(LOCAL_DAEMON_PROBE_RETRY_INTERVAL).await;
        match local_daemon_rest_base_url_from_pid_file(pid_file_path) {
            Ok(url) => return Ok(url),
            Err(lost) => {
                let pid = recorded_local_daemon_pid(pid_file_path);
                let running = recorded_daemon_running(pid_file_path, pid);
                let upgrade_gap = pid.is_none() && running;
                if !upgrade_gap || started.elapsed() >= budget {
                    return Err((lost, pid, running));
                }
            }
        }
    }
}

/// The last readiness-probe failure of this process, for a launch whose wait
/// on the daemon ran out ([`last_local_daemon_probe_error`]).
static LAST_LOCAL_DAEMON_PROBE_ERROR: std::sync::Mutex<Option<String>> =
    std::sync::Mutex::new(None);

fn record_last_local_daemon_probe_error(error: &anyhow::Error) {
    if let Ok(mut last) = LAST_LOCAL_DAEMON_PROBE_ERROR.lock() {
        *last = Some(format!("{error:#}"));
    }
}

/// The last readiness probe of the local daemon that failed in this process,
/// if any did.
pub(crate) fn last_local_daemon_probe_error() -> Option<String> {
    LAST_LOCAL_DAEMON_PROBE_ERROR.lock().ok().and_then(|last| last.clone())
}

/// Whether daemon `pid` (recorded in `pid_file_path`) runs the executable
/// file this client runs: the same device and inode, read from
/// `/proc/<pid>/exe`, or from the PID file's `executable` when `/proc` refuses
/// it (a non-dumpable daemon). Unknown is "no".
fn local_daemon_runs_this_binary(pid_file_path: &Path, pid: Option<u32>) -> bool {
    use ah_server::pidfile::ExecutableIdentity;
    let (Some(pid), Some(own)) = (pid, ExecutableIdentity::of_current_process()) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    if let Ok(theirs) = ExecutableIdentity::of_path(Path::new(&format!("/proc/{pid}/exe"))) {
        return theirs == own;
    }
    crate::daemon::read_pid_file_opt(pid_file_path)
        .ok()
        .flatten()
        .is_some_and(|pid_file| pid_file.pid == pid && pid_file.executable == Some(own))
}

/// The pid the PID file records now, if it can be read.
pub(crate) fn recorded_local_daemon_pid(pid_file_path: &Path) -> Option<u32> {
    crate::daemon::read_pid_file_opt(pid_file_path)
        .ok()
        .flatten()
        .map(|pid_file| pid_file.pid)
}

fn describe_local_daemon(pid: Option<u32>) -> String {
    match pid {
        Some(pid) => format!("local daemon pid {pid}"),
        None => "local daemon".to_string(),
    }
}

/// Whether the daemon behind `pid_file_path` is running, given the pid its PID
/// file recorded (`None`: no readable PID file). Without a PID file a daemon
/// can still be running: one that holds the instance lock is starting, or is a
/// hot-upgrade successor that has not written its PID file yet.
fn recorded_daemon_running(pid_file_path: &Path, pid: Option<u32>) -> bool {
    match pid {
        Some(pid) => local_daemon_is_running(pid_file_path, pid),
        None => ah_server::pidfile::daemon_instance_running(pid_file_path),
    }
}

/// Whether the daemon recorded in `pid_file_path` as `pid` is still running:
/// it holds the instance lock (which also covers a daemon in another PID
/// namespace), or its pid is a live process that is not a zombie.
fn local_daemon_is_running(pid_file_path: &Path, pid: u32) -> bool {
    ah_server::pidfile::daemon_instance_running(pid_file_path)
        || local_daemon_process_is_running(pid)
}

async fn probe_local_daemon_ready(base_url: &str, auth: &AuthConfig) -> Result<()> {
    probe_local_daemon_ready_within(base_url, auth, local_daemon_probe_timeout()).await
}

/// [`probe_local_daemon_ready`] with each request bounded by `timeout`.
async fn probe_local_daemon_ready_within(
    base_url: &str,
    auth: &AuthConfig,
    timeout: Duration,
) -> Result<()> {
    let base =
        Url::parse(base_url).with_context(|| format!("invalid local daemon URL: {base_url}"))?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .context("building local daemon readiness HTTP client")?;

    probe_local_daemon_health_ready(&client, &base, auth).await?;
    probe_local_daemon_sessions_ready(&client, &base, auth).await
}

async fn probe_local_daemon_health_ready(
    client: &reqwest::Client,
    base: &Url,
    auth: &AuthConfig,
) -> Result<()> {
    let url = base
        .join("/api/v1/healthz")
        .context("building local daemon health readiness URL")?;
    let response = client
        .get(url.clone())
        .headers(auth.headers().map_err(|e| anyhow::anyhow!("{e}"))?)
        .send()
        .await
        .with_context(|| format!("probing local daemon health readiness at {url}"))?;
    let status = response.status();
    if status.is_success() || status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN
    {
        return Ok(());
    }

    let body = response.text().await.unwrap_or_default();
    bail!("local daemon health readiness probe failed with HTTP {status}: {body}");
}

async fn probe_local_daemon_sessions_ready(
    client: &reqwest::Client,
    base: &Url,
    auth: &AuthConfig,
) -> Result<()> {
    let url = base
        .join("/api/v1/readyz")
        .context("building local daemon session schema readiness URL")?;
    let response = client
        .get(url.clone())
        .headers(auth.headers().map_err(|e| anyhow::anyhow!("{e}"))?)
        .send()
        .await
        .with_context(|| format!("probing local daemon session schema readiness at {url}"))?;
    let status = response.status();
    if status.is_success() || status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN
    {
        return Ok(());
    }

    let body = response.text().await.unwrap_or_default();
    bail!("local daemon session schema readiness probe failed with HTTP {status}: {body}");
}

fn local_daemon_session_probe_failure_is_restartable(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    message.contains(
        "local daemon session schema readiness probe failed with HTTP 503 Service Unavailable",
    )
}

/// Stop the local daemon this client judged (`expected_pid`, the pid its PID
/// file recorded then; `None` when there was no PID file) and remove its
/// coordinates so a replacement can start.
///
/// The PID file is read again here, and when it now names another daemon
/// (another client replaced the judged one already, or a hot-upgrade successor
/// took over) that daemon is left alone and its coordinates are kept:
/// discovery finds it next. Without this, two clients replacing the same
/// unready daemon killed each other's healthy replacement.
async fn restart_local_daemon_from_pid_file(
    pid_file_path: &Path,
    expected_pid: Option<u32>,
) -> Result<()> {
    let pid_file = crate::daemon::read_pid_file_opt(pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?;

    if let Some(current) = pid_file.as_ref() {
        if Some(current.pid) != expected_pid {
            warn!(
                pid_file = %pid_file_path.display(),
                current_pid = current.pid,
                expected_pid = ?expected_pid,
                "the PID file now names a different daemon than the one judged unhealthy; leaving it running"
            );
            return Ok(());
        }
    }

    if let Some(pid_file) = pid_file {
        if ah_server::pidfile::daemon_is_running(pid_file_path, pid_file.pid) {
            if pid_file.pid == std::process::id() {
                bail!(
                    "refusing to restart local daemon recorded in {} because it points at the current process",
                    pid_file_path.display()
                );
            }
            terminate_local_daemon_process(pid_file.pid)
                .with_context(|| format!("sending SIGTERM to local daemon pid {}", pid_file.pid))?;
            wait_for_local_daemon_to_exit(pid_file.pid).await;
            // Deleting a still-running daemon's coordinates leaves it running,
            // unreachable, beside its replacement. "Running" here excludes a
            // zombie: it has exited and only awaits its parent's `wait`, and a
            // pid probe alone (`daemon_is_running`) cannot tell it from a live
            // daemon, so a stopped daemon whose parent had not reaped it yet
            // was refused as "did not exit" after the full grace period.
            if ah_server::pidfile::daemon_instance_running(pid_file_path)
                || local_daemon_process_is_running(pid_file.pid)
            {
                bail!(
                    "local daemon pid {} did not exit after SIGTERM; not starting a second daemon beside it",
                    pid_file.pid
                );
            }
        }
        let _ = tokio::fs::remove_file(&pid_file.control_sock).await;
    }

    let _ = tokio::fs::remove_file(pid_file_path).await;
    Ok(())
}

fn terminate_local_daemon_process(pid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::NotFound {
            return Ok(());
        }
        Err(err).context("kill(SIGTERM) failed")
    }

    #[cfg(windows)]
    {
        let status = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
            .context("launching taskkill")?;
        if status.success() {
            Ok(())
        } else {
            bail!("taskkill failed with status {status}");
        }
    }
}

async fn wait_for_local_daemon_to_exit(pid: u32) {
    let deadline = Instant::now() + LOCAL_DAEMON_RESTART_GRACE;
    while Instant::now() < deadline {
        if !local_daemon_process_is_running(pid) {
            return;
        }
        tokio::time::sleep(LOCAL_DAEMON_RESTART_POLL_INTERVAL).await;
    }
    warn!(
        pid,
        grace = ?LOCAL_DAEMON_RESTART_GRACE,
        "local daemon still appears alive after SIGTERM; sending SIGKILL before restart"
    );
    force_kill_local_daemon_process(pid);
}

/// Whether `pid` is a process that has not exited: alive to a pid probe and
/// not a zombie awaiting its parent's `wait` (Linux reads `/proc`, macOS asks
/// `proc_pidinfo`).
fn local_daemon_process_is_running(pid: u32) -> bool {
    if !crate::daemon::is_pid_alive(pid) {
        return false;
    }

    if ah_server::pidfile::is_zombie(pid) {
        return false;
    }

    #[cfg(target_os = "macos")]
    {
        if macos_process_is_zombie(pid) {
            return false;
        }
    }

    true
}

#[cfg(target_os = "macos")]
fn macos_process_is_zombie(pid: u32) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let expected = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            expected,
        )
    };
    if read != expected {
        return false;
    }

    let info = unsafe { info.assume_init() };
    info.pbi_status == libc::SZOMB
}

fn force_kill_local_daemon_process(pid: u32) {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::NotFound {
                warn!(pid, error = %err, "failed to SIGKILL stale local daemon process");
            }
        }
    }
    // The Windows equivalent would be TerminateProcess via OpenProcess; it is
    // not yet wired here. Consume the parameter so this compiles on non-unix.
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// The strict spawn-or-find recipe: a live daemon of another payload version
/// is replaced by one of this build. `ah login` does not use it: its
/// `ReconcileFleet` poke goes through [`observer_local_daemon_ensure_options`],
/// because replacing the daemon would end the sessions it runs.
///
/// Routed through the same builder every other on-demand client uses so a
/// daemon spawned by `ah login` is byte-identical to one spawned by
/// `ah session list` — a second spawn recipe would be a second daemon identity,
/// and the payload-version match would then churn the daemon on every
/// alternation between the two commands.
pub(crate) fn strict_local_daemon_ensure_options() -> Result<ah_server::client::EnsureDaemonOptions>
{
    local_daemon_ensure_options(LocalDaemonEnsureMode::Strict)
}

/// The same spawn recipe for a client that must never end the running daemon:
/// a live daemon of another payload version is used as it is, never replaced,
/// because replacing it would end the sessions it serves. Used by read-only
/// observers (`ah credentials status`, Account Limits AL4) and by the
/// `ReconcileFleet` poke of `ah login` and `ah server remote-tasks`, whose
/// reconcile any compatible daemon serves from the shared login store.
pub(crate) fn observer_local_daemon_ensure_options()
-> Result<ah_server::client::EnsureDaemonOptions> {
    local_daemon_ensure_options(LocalDaemonEnsureMode::Observer)
}

/// The per-user startup service's recipe (`ah server autostart`,
/// `crate::daemon::modes::daemon_autostart_spec`): the strict recipe's
/// executable, log file, sockets and environment, so the daemon it starts at
/// login has the same payload identity as one an `ah` command spawns, but
/// with the startup service's own argv ([`LocalDaemonStarter::StartupService`]).
pub(crate) fn startup_service_local_daemon_ensure_options()
-> Result<ah_server::client::EnsureDaemonOptions> {
    local_daemon_ensure_options_for(
        LocalDaemonEnsureMode::Strict,
        LocalDaemonStarter::StartupService,
    )
}

/// What starts the per-user daemon. The two argv differ only in the command
/// they run; the executable, log file, sockets and environment are the same,
/// so both start a daemon of the same payload identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalDaemonStarter {
    /// An `ah` command that found no daemon: the hidden
    /// `ah daemon serve --daemon-child` (`specs/Auto-Daemonization.md`
    /// AD-AREQ7). `--daemon-child` marks it as Agent Harbor's own spawn, so
    /// the daemon's log carries no deprecation banner.
    OnDemand,
    /// The per-user startup service: `ah server start --no-access-point-loop`
    /// (`specs/Auto-Daemonization.md` § Toggling afterwards), to which the
    /// registration appends `--at-startup`, a flag only `ah server start`
    /// accepts. AD-AREQ7 leaves it on that command until `ah daemon start`
    /// replaces it.
    StartupService,
}

fn local_daemon_ensure_options(
    mode: LocalDaemonEnsureMode,
) -> Result<ah_server::client::EnsureDaemonOptions> {
    local_daemon_ensure_options_for(mode, LocalDaemonStarter::OnDemand)
}

fn local_daemon_ensure_options_for(
    mode: LocalDaemonEnsureMode,
    starter: LocalDaemonStarter,
) -> Result<ah_server::client::EnsureDaemonOptions> {
    let this_build = matches!(mode, LocalDaemonEnsureMode::ThisBuild);
    // The same rule the daemon identifies itself by
    // (`crate::daemon::identity_executable`), so the two identities agree.
    let executable = if this_build {
        std::env::current_exe()
    } else {
        crate::daemon::identity_executable()
    }
    .context("locating current executable for daemon spawn")?;
    let log_file = ah_logging::daemon_log_path();
    if let Some(parent) = log_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let pid_file_path = crate::daemon::resolve_active_pid_file_path();
    let control_sock_path = local_daemon_control_socket_path(
        &pid_file_path,
        crate::daemon::resolve_control_socket_path(None),
    );

    let mut spawn_env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    // The daemon launches its sessions with `AH_BIN`, and identifies itself by
    // it (`crate::daemon::identity_executable`): always the executable it is
    // spawned from, whatever this process inherited (an empty value included,
    // which its session launchers would read as a path).
    set_spawn_env_override(&mut spawn_env, "AH_BIN", executable.as_os_str());
    Ok(local_daemon_ensure_options_with(
        executable,
        log_file,
        pid_file_path,
        control_sock_path,
        spawn_env,
        mode.payload_version_match(),
        starter,
    ))
}

fn local_daemon_control_socket_path(pid_file_path: &Path, fallback: PathBuf) -> PathBuf {
    match crate::daemon::read_pid_file_opt(pid_file_path) {
        Ok(Some(pid_file)) if crate::daemon::is_pid_alive(pid_file.pid) => pid_file.control_sock,
        _ => fallback,
    }
}

fn local_daemon_acp_socket_path(control_sock_path: &Path) -> PathBuf {
    control_sock_path.with_file_name("acp.sock")
}

fn local_daemon_ensure_options_with(
    executable: PathBuf,
    log_file: PathBuf,
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    spawn_env: Vec<(OsString, OsString)>,
    version_match: ah_server::client::PayloadVersionMatch,
    starter: LocalDaemonStarter,
) -> ah_server::client::EnsureDaemonOptions {
    let payload_version = crate::daemon::payload_version_for_executable(&executable);
    let mut spawn_env = spawn_env;
    set_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_PAYLOAD_VERSION",
        OsStr::new(&payload_version),
    );
    // The ACP socket is spelled out because the default lands under the
    // profile's cache directory, where a temp-rooted profile overruns
    // `sun_path`.
    let acp_sock = local_daemon_acp_socket_path(&control_sock_path).into_os_string();
    let mut spawn_args: Vec<OsString> = vec![
        executable.into_os_string(),
        "--log-file".into(),
        log_file.into_os_string(),
    ];
    match starter {
        LocalDaemonStarter::OnDemand => spawn_args.extend([
            "daemon".into(),
            "serve".into(),
            "--daemon-child".into(),
            "--acp-sock".into(),
            acp_sock,
        ]),
        LocalDaemonStarter::StartupService => spawn_args.extend([
            "server".into(),
            "start".into(),
            "--acp-uds".into(),
            acp_sock,
            "--no-access-point-loop".into(),
        ]),
    }

    ah_server::client::EnsureDaemonOptions {
        pid_file_path,
        control_sock_path,
        spawn_args,
        spawn_env,
        expected_version: Some(payload_version),
        version_match,
        overall_timeout: ah_server::client::daemon_discovery_timeout(),
        launchd_registration: None,
    }
}

fn set_spawn_env_override(env: &mut Vec<(OsString, OsString)>, key: &str, value: &OsStr) {
    env.retain(|(existing, _)| existing != OsStr::new(key));
    env.push((OsString::from(key), value.to_os_string()));
}

/// Read a daemon pid file and turn it into the REST base URL it advertises.
///
/// `pub(crate)` for `crate::session_fork`, which captures the pid file's *path*
/// while it still has the coordinates and reads its *contents* later, once the
/// daemon is up. See [`crate::session_fork::ForkServer`].
pub(crate) fn local_daemon_rest_base_url_from_pid_file(pid_file_path: &Path) -> Result<String> {
    let Some(pid_file) = crate::daemon::read_pid_file_opt(pid_file_path)? else {
        bail!(
            "no REST target configured and no running local daemon found; \
             expected PID file at {}. Start a daemon-producing command such as \
             `ah webui` or an `ah <agent>` launcher first, or pass --remote-server.",
            pid_file_path.display()
        );
    };

    if !crate::daemon::is_pid_alive(pid_file.pid) {
        bail!(
            "no REST target configured and local daemon PID file {} points to non-running pid {}; \
             this command observes running daemons but does not start one",
            pid_file_path.display(),
            pid_file.pid
        );
    }

    let Some(rest) = pid_file.rest else {
        bail!(
            "no REST target configured and local daemon PID file {} does not advertise a REST endpoint; \
             was the daemon started with --no-rest?",
            pid_file_path.display()
        );
    };

    crate::daemon::local_rest_base_url_from_pid_endpoint(pid_file_path, &rest)
}

fn validate_auth_args(args: &RestTargetArgs) -> Result<()> {
    if args.api_key.is_some() && args.bearer_token.is_some() {
        bail!("cannot specify both --api-key and --bearer-token");
    }
    Ok(())
}

/// Every environment variable [`resolve_auth`] reads a REST credential from,
/// in its precedence order: `AH_API_KEY` (ApiKey), `AH_JWT` and `AH_BEARER`
/// (Bearer), `AH_REST_TOKEN` (ApiKey), `AH_REST_BEARER` (Bearer).
///
/// A command that hands its credential to a child `ah` (`ah exec`'s workflow
/// scripts) clears all of them before setting one, so the child presents
/// exactly that credential and not an inherited one of higher precedence.
pub(crate) const REST_CREDENTIAL_ENV_VARS: [&str; 5] = [
    "AH_API_KEY",
    "AH_JWT",
    "AH_BEARER",
    "AH_REST_TOKEN",
    "AH_REST_BEARER",
];

/// Resolve the credential a REST call should present.
///
/// `pub(crate)` so the task surface can use it: `launch_task_via_rest` built
/// its client with `AuthConfig::default()`, i.e. no credential at all, which
/// silently ignored `--api-key`, `--bearer-token` and the `AH_API_KEY`
/// fallback. A server that requires authentication — which every non-loopback
/// server does — then refused the task with "Missing or invalid Authorization
/// header", and no flag the user could pass would have helped.
pub(crate) fn resolve_auth(args: &RestTargetArgs) -> AuthConfig {
    resolve_auth_with(args, env_nonempty)
}

/// [`resolve_auth`] reading the environment through `env` (a variable's
/// non-empty value, or `None`), so a caller can tell what a child process
/// given some environment would present.
pub(crate) fn resolve_auth_with(
    args: &RestTargetArgs,
    env: impl Fn(&str) -> Option<String>,
) -> AuthConfig {
    let [
        api_key_var,
        jwt_var,
        bearer_var,
        rest_token_var,
        rest_bearer_var,
    ] = REST_CREDENTIAL_ENV_VARS;
    let method = if let Some(key) = args.api_key.clone().or_else(|| env(api_key_var)) {
        AuthMethod::api_key(key)
    } else if let Some(token) =
        args.bearer_token.clone().or_else(|| env(jwt_var)).or_else(|| env(bearer_var))
    {
        AuthMethod::bearer(token)
    } else if let Some(key) = env(rest_token_var) {
        AuthMethod::api_key(key)
    } else if let Some(token) = env(rest_bearer_var) {
        AuthMethod::bearer(token)
    } else {
        AuthMethod::None
    };
    let cfg = AuthConfig {
        method,
        ..AuthConfig::default()
    };
    // Org-Team OT2: the active-team default — `--team` flag or `AH_TEAM` env.
    // Sent as `X-AH-Team`; the server re-verifies it against live membership.
    match args.team.clone().or_else(|| env("AH_TEAM")) {
        Some(team) => cfg.with_team_id(team),
        None => cfg,
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A problem document renders as its detail plus its `errors`, sorted;
    /// any other error keeps its own message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_describe_rest_client_error_renders_problem_documents() {
        let error = ah_rest_client::RestClientError::ServerError {
            status: StatusCode::CONFLICT,
            details: Box::new(ah_rest_api_contract::ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "No Matching Executor".to_string(),
                status: Some(409),
                detail: "Cannot place this session.".to_string(),
                errors: std::collections::HashMap::from([
                    ("unmet".to_string(), vec!["os.windows: missing".to_string()]),
                    (
                        "connectedExecutors".to_string(),
                        vec!["a [os.linux]".to_string(), "b [os.linux]".to_string()],
                    ),
                ]),
            }),
        };
        assert_eq!(
            describe_rest_client_error(&error),
            "409 Conflict: Cannot place this session.\n  connectedExecutors: a [os.linux]\n  \
             connectedExecutors: b [os.linux]\n  unmet: os.windows: missing"
        );
        let other = ah_rest_client::RestClientError::Timeout;
        assert_eq!(describe_rest_client_error(&other), other.to_string());
    }

    /// A refusal whose body is a plain problem document reads as the
    /// problem's own words, like a [`ah_rest_client::RestClientError`] does;
    /// any other body (not a problem, or a problem with extension members
    /// the sentence would drop) is kept verbatim.
    #[test]
    #[serial_test::parallel(env)]
    fn test_describe_refusal_renders_a_problem_and_keeps_other_bodies() {
        let problem = r#"{"type":"https://docs.example.com/errors/not-found","title":"Session Not Found","status":404,"detail":"Session with ID 'nope' not found"}"#;
        assert_eq!(
            describe_refusal(StatusCode::NOT_FOUND, problem),
            "Session Not Found: Session with ID 'nope' not found (HTTP 404)"
        );

        let not_a_problem = r#"{"error":"stale recording generation","recording_generation":3}"#;
        assert_eq!(
            describe_refusal(StatusCode::CONFLICT, not_a_problem),
            format!("REST request failed with HTTP 409 Conflict: {not_a_problem}")
        );

        let extended = r#"{"type":"about:blank","title":"Conflict","status":409,"detail":"busy","executor":"byo-1"}"#;
        assert_eq!(
            describe_refusal(StatusCode::CONFLICT, extended),
            format!("REST request failed with HTTP 409 Conflict: {extended}")
        );

        assert_eq!(
            describe_refusal(StatusCode::BAD_GATEWAY, ""),
            "REST request failed with HTTP 502 Bad Gateway"
        );
    }

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-cli-rest-readiness-test-logs");
            std::fs::create_dir_all(&dir).expect("create REST readiness test log directory");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create REST readiness test log");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write REST readiness test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    fn empty_config() -> Config {
        serde_json::from_value(serde_json::json!({})).expect("empty CLI config should deserialize")
    }

    async fn spawn_readiness_probe_server(
        health_status: axum::http::StatusCode,
        readiness_status: axum::http::StatusCode,
        readiness_body: serde_json::Value,
    ) -> String {
        let app = axum::Router::new()
            .route(
                "/api/v1/healthz",
                axum::routing::get(move || async move {
                    (
                        health_status,
                        axum::Json(serde_json::json!({ "status": "ok" })),
                    )
                }),
            )
            .route(
                "/api/v1/readyz",
                axum::routing::get(move || async move {
                    (readiness_status, axum::Json(readiness_body))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind health probe test server");
        let addr = listener.local_addr().expect("probe server local_addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_daemon_health_probe_accepts_auth_denial_as_reachable() {
        let base_url = spawn_readiness_probe_server(
            axum::http::StatusCode::UNAUTHORIZED,
            axum::http::StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": "unauthorized" }),
        )
        .await;

        probe_local_daemon_ready(&base_url, &AuthConfig::default())
            .await
            .expect("401 means the local daemon is reachable and schema probe is auth-gated");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_daemon_health_probe_reports_server_error() {
        let base_url = spawn_readiness_probe_server(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            axum::http::StatusCode::OK,
            serde_json::json!({ "items": [], "total": 0 }),
        )
        .await;

        let err = probe_local_daemon_ready(&base_url, &AuthConfig::default())
            .await
            .expect_err("500 must mark the local daemon unhealthy");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("HTTP 500"),
            "probe failure should include the server status: {msg}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_daemon_session_probe_reports_schema_bootstrap_error() {
        let base_url = spawn_readiness_probe_server(
            axum::http::StatusCode::OK,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({
                "title": "Internal Server Error",
                "detail": "Database error: no such table: sessions"
            }),
        )
        .await;

        let err = probe_local_daemon_ready(&base_url, &AuthConfig::default())
            .await
            .expect_err("session schema failure must mark the local daemon unhealthy");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("no such table: sessions"),
            "probe failure should include the schema error: {msg}"
        );
        assert!(local_daemon_session_probe_failure_is_restartable(&err));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_daemon_session_probe_treats_any_schema_readiness_failure_as_restartable() {
        let mut log = TestLog::new("schema-probe-restarts-for-stale-column");
        let base_url = spawn_readiness_probe_server(
            axum::http::StatusCode::OK,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({
                "title": "Service Unavailable",
                "detail": "Database session schema is not ready: no such column: tenant_id"
            }),
        )
        .await;
        log.record(format!("probing stale-column fixture at {base_url}"));

        let error = probe_local_daemon_ready(&base_url, &AuthConfig::default())
            .await
            .expect_err("stale list column must mark the local daemon unhealthy");
        assert!(
            local_daemon_session_probe_failure_is_restartable(&error),
            "all 503 responses from the schema-specific readiness endpoint must trigger one restart: {error:#}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn local_daemon_schema_probe_does_not_wait_for_session_listing() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut log = TestLog::new("schema-probe-does-not-call-session-list");
        let list_requests = std::sync::Arc::new(AtomicUsize::new(0));
        let observed_list_requests = std::sync::Arc::clone(&list_requests);
        let app = axum::Router::new()
            .route("/api/v1/healthz", axum::routing::get(|| async { "ok" }))
            .route("/api/v1/readyz", axum::routing::get(|| async { "ready" }))
            .route(
                "/api/v1/sessions",
                axum::routing::get(move || {
                    let list_requests = std::sync::Arc::clone(&list_requests);
                    async move {
                        list_requests.fetch_add(1, Ordering::SeqCst);
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            "session list must not be used for readiness",
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind readiness isolation test server");
        let addr = listener.local_addr().expect("readiness server local_addr");
        log.record(format!("readiness fixture listening at http://{addr}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        probe_local_daemon_ready(&format!("http://{addr}"), &AuthConfig::default())
            .await
            .expect("health and schema readiness should pass without calling session listing");
        assert_eq!(
            observed_list_requests.load(Ordering::SeqCst),
            0,
            "daemon readiness must not call the ordinary session list endpoint"
        );
        log.record("schema readiness completed with zero session-list requests");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_probe_schema_bootstrap_failure_is_restartable() {
        let err = anyhow::anyhow!(
            "local daemon session schema readiness probe failed with HTTP 503 Service Unavailable: \
             {{\"detail\":\"Database error: no such table: sessions\"}}"
        );

        assert!(local_daemon_session_probe_failure_is_restartable(&err));
    }

    // Assertions on POSIX `/tmp/...` and `/opt/...` shapes with forward-slash
    // separators only hold on unix hosts; on Windows,
    // `PathBuf::with_file_name` inside `local_daemon_acp_socket_path` emits
    // `/tmp\acp.sock` (Windows separator) so the arg-vector comparison
    // fails on separator alone. The daemon UDS path being tested here is
    // itself unix-only, so keep this test unix-scoped.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn session_local_daemon_auto_start_uses_unified_server_recipe() {
        let opts = local_daemon_ensure_options_with(
            PathBuf::from("/opt/agent-harbor/bin/ah"),
            PathBuf::from("/tmp/ah-daemon.log"),
            PathBuf::from("/tmp/server.pid"),
            PathBuf::from("/tmp/control.sock"),
            vec![(OsString::from("AH_TEST_ENV"), OsString::from("1"))],
            LocalDaemonEnsureMode::Strict.payload_version_match(),
            LocalDaemonStarter::OnDemand,
        );

        let expected_args: Vec<OsString> = [
            "/opt/agent-harbor/bin/ah",
            "--log-file",
            "/tmp/ah-daemon.log",
            "daemon",
            "serve",
            "--daemon-child",
            "--acp-sock",
            "/tmp/acp.sock",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();

        assert_eq!(opts.pid_file_path, PathBuf::from("/tmp/server.pid"));
        assert_eq!(opts.control_sock_path, PathBuf::from("/tmp/control.sock"));
        assert_eq!(opts.spawn_args, expected_args);
        assert_eq!(
            opts.overall_timeout,
            ah_server::client::daemon_discovery_timeout()
        );
        assert!(opts.expected_version.is_some());
        assert!(opts.spawn_env.contains(&(OsString::from("AH_TEST_ENV"), OsString::from("1"))));
        assert!(opts.spawn_env.iter().any(|(key, value)| {
            key == OsStr::new("AH_DAEMON_PAYLOAD_VERSION")
                && value == OsStr::new(opts.expected_version.as_deref().unwrap())
        }));
        assert_eq!(
            opts.version_match,
            ah_server::client::PayloadVersionMatch::Exact
        );
    }

    /// The startup service starts the same daemon as the on-demand spawn
    /// (same executable, log file, sockets and payload identity) with
    /// `ah server start --no-access-point-loop`, the command whose
    /// `--at-startup` its registration appends: `ah daemon serve` has no such
    /// flag (`specs/Auto-Daemonization.md` AD-AREQ7, "Not covered").
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_startup_service_keeps_server_start_with_the_same_daemon_identity() {
        let options = |starter| {
            local_daemon_ensure_options_with(
                PathBuf::from("/opt/agent-harbor/bin/ah"),
                PathBuf::from("/tmp/ah-daemon.log"),
                PathBuf::from("/tmp/server.pid"),
                PathBuf::from("/tmp/control.sock"),
                vec![],
                LocalDaemonEnsureMode::Strict.payload_version_match(),
                starter,
            )
        };
        let service = options(LocalDaemonStarter::StartupService);
        let on_demand = options(LocalDaemonStarter::OnDemand);

        let expected_args: Vec<OsString> = [
            "/opt/agent-harbor/bin/ah",
            "--log-file",
            "/tmp/ah-daemon.log",
            "server",
            "start",
            "--acp-uds",
            "/tmp/acp.sock",
            "--no-access-point-loop",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(service.spawn_args, expected_args);
        assert_eq!(service.expected_version, on_demand.expected_version);
        assert_eq!(service.spawn_env, on_demand.spawn_env);
        assert_eq!(service.pid_file_path, on_demand.pid_file_path);
        assert_eq!(service.control_sock_path, on_demand.control_sock_path);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn observer_local_daemon_discovery_reuses_any_reachable_payload() {
        let opts = local_daemon_ensure_options_with(
            PathBuf::from("/opt/agent-harbor/bin/ah"),
            PathBuf::from("/tmp/ah-daemon.log"),
            PathBuf::from("/tmp/server.pid"),
            PathBuf::from("/tmp/control.sock"),
            vec![],
            LocalDaemonEnsureMode::Observer.payload_version_match(),
            LocalDaemonStarter::OnDemand,
        );

        assert_eq!(
            opts.version_match,
            ah_server::client::PayloadVersionMatch::AllowAny
        );
        assert!(
            !LocalDaemonEnsureMode::Observer.replaces_unready_daemon(),
            "a read-only observer reports a running daemon that is not ready; it never replaces it"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_local_daemon_uses_live_pid_file_control_socket() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("daemon.pid");
        let recorded_control_sock = dir.path().join("recorded.sock");
        let fallback_control_sock = dir.path().join("fallback.sock");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: recorded_control_sock.clone(),
                ..Default::default()
            },
        )
        .expect("write pid file");

        assert_eq!(
            local_daemon_control_socket_path(&pid_file, fallback_control_sock),
            recorded_control_sock
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn local_daemon_discovery_rejects_rest_host_authority_confusion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("daemon.pid");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: dir.path().join("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1@192.0.2.10".to_string(),
                    port: 8080,
                }),
                ..Default::default()
            },
        )
        .expect("write pid file");

        let err = local_daemon_rest_base_url_from_pid_file(&pid_file)
            .expect_err("userinfo-style host confusion must be rejected");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("expected an IP address"),
            "error should explain invalid PID-file REST host: {msg}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn local_daemon_discovery_rejects_non_local_rest_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("daemon.pid");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: dir.path().join("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "169.254.169.254".to_string(),
                    port: 80,
                }),
                ..Default::default()
            },
        )
        .expect("write pid file");

        let err = local_daemon_rest_base_url_from_pid_file(&pid_file)
            .expect_err("PID-file local discovery must not target non-local hosts");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("non-local REST host"),
            "error should explain non-local PID-file REST host: {msg}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn local_daemon_discovery_formats_loopback_ipv6_rest_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("daemon.pid");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: dir.path().join("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "::1".to_string(),
                    port: 4317,
                }),
                ..Default::default()
            },
        )
        .expect("write pid file");

        let url = local_daemon_rest_base_url_from_pid_file(&pid_file)
            .expect("loopback IPv6 endpoint should be accepted");
        assert_eq!(url, "http://[::1]:4317");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_auto_start_respects_explicit_remote_target() {
        let args = RestTargetArgs {
            remote_server: Some("http://127.0.0.1:9".to_string()),
            ..RestTargetArgs::default()
        };

        let target = args
            .client_or_start_local_daemon(&empty_config())
            .await
            .expect("explicit remote should build a REST target without local daemon discovery");

        assert_eq!(
            target.rest_client().base_url().as_str(),
            "http://127.0.0.1:9/"
        );
    }

    // ---------------------------------------------------------------------
    // Remote Mode M1: Direct API Base URL (`--api-base-url` daemon bypass).
    // See specs/Remote-Mode.md §4 and
    // milestones/Remote-Mode/milestones/001-m1-direct-api-base-url.milestones.org.
    // ---------------------------------------------------------------------

    /// Serializes the tests that mutate process-global environment variables
    /// (`AH_API_BASE_URL`, `AH_DAEMON_PID_FILE`), so cargo's default parallel
    /// test execution cannot cross-contaminate them.
    ///
    /// This is an async-aware `tokio::sync::Mutex` (not `std::sync::Mutex`)
    /// precisely because the bypass test must keep the guard held across `.await`
    /// points to serialize env access for the whole test body; a std guard held
    /// across an await trips `clippy::await_holding_lock`.
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// An in-process REST stub that records GET `/api/v1/sessions` hits and
    /// returns an empty session list, used to prove requests land on the direct
    /// base URL. Returns the stub's `http://127.0.0.1:<port>` base URL.
    async fn spawn_sessions_probe_server(
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> String {
        use std::sync::atomic::Ordering;
        let app = axum::Router::new().route(
            "/api/v1/sessions",
            axum::routing::get(move || {
                let hits = std::sync::Arc::clone(&hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "items": [], "total": 0 }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind sessions probe stub");
        let addr = listener.local_addr().expect("sessions stub local_addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    /// `ah --api-base-url http://127.0.0.1:<port> list` must NOT spawn a local
    /// daemon and must send its HTTP requests straight to that server.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_api_base_url_flag_bypasses_autodaemonization() {
        let _env = crate::test_env::EnvSnapshot::take();
        use std::sync::atomic::{AtomicUsize, Ordering};

        let _guard = ENV_LOCK.lock().await;

        // Point the daemon PID file at a path that does not exist. Only the
        // local-daemon path consults (and its spawn writes) this file; asserting
        // it stays absent after the command proves auto-daemonization never ran.
        let pid_dir = tempfile::tempdir().expect("tempdir");
        let pid_file = pid_dir.path().join("daemon.pid");
        // SAFETY: env access is serialized by `ENV_LOCK`; startup-style single
        // mutation with no concurrent readers under the lock.
        unsafe {
            std::env::set_var("AH_DAEMON_PID_FILE", &pid_file);
            std::env::remove_var("AH_API_BASE_URL");
        }

        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let base_url = spawn_sessions_probe_server(std::sync::Arc::clone(&hits)).await;

        let args = RestTargetArgs {
            api_base_url: Some(base_url.clone()),
            ..RestTargetArgs::default()
        };

        // The routing decision is DirectRemote — the only endpoint variant that
        // bypasses the daemon.
        assert_eq!(
            resolve_target_endpoint(&args, &empty_config()),
            TargetEndpoint::DirectRemote(base_url.clone()),
        );

        // `ah session list` builds its client through observe-local-daemon,
        // which normally ensures/auto-daemonizes. With --api-base-url it must
        // build a direct client instead of ever calling ensure_daemon_running.
        let target = args
            .client_or_observe_local_daemon(&empty_config())
            .await
            .expect("direct --api-base-url must build a REST client without any daemon");

        // The client targets the direct server: same host:port as the stub.
        let expected = Url::parse(&base_url).expect("valid base url");
        assert_eq!(target.base_url().host_str(), expected.host_str());
        assert_eq!(target.base_url().port(), expected.port());

        // A real HTTP request lands on that server.
        let _: serde_json::Value =
            target.get_json("/api/v1/sessions").await.expect("GET /api/v1/sessions");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "the request must be sent directly to the --api-base-url server"
        );

        // No daemon PID file was created → no local daemon was spawned.
        assert!(
            !pid_file.exists(),
            "auto-daemonization must be bypassed; no daemon PID file may be written"
        );

        // SAFETY: still under `ENV_LOCK`.
        unsafe {
            std::env::remove_var("AH_DAEMON_PID_FILE");
        }
    }

    /// `AH_API_BASE_URL=http://127.0.0.1:<port>` selects direct-remote execution
    /// when the `--api-base-url` flag is omitted.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_api_base_url_env_var_honored() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = ENV_LOCK.lock().await;

        let url = "http://127.0.0.1:9999".to_string();
        // SAFETY: env access is serialized by `ENV_LOCK`.
        unsafe {
            std::env::set_var("AH_API_BASE_URL", &url);
        }

        // Flag omitted: `api_base_url` field is None, so only the environment
        // variable can select the direct-remote endpoint.
        let args = RestTargetArgs::default();
        let endpoint = resolve_target_endpoint(&args, &empty_config());

        // SAFETY: still under `ENV_LOCK`.
        unsafe {
            std::env::remove_var("AH_API_BASE_URL");
        }

        assert_eq!(endpoint, TargetEndpoint::DirectRemote(url));
    }

    /// `ah --api-base-url http://... session attach` connects its terminal
    /// WebSocket directly to the named remote server (no local daemon), and the
    /// direct base URL outranks `--server` / `--remote-server`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_api_base_url_session_attach_connects_remotely() {
        use tokio::net::TcpListener;

        // A stand-in remote terminal WebSocket server: it accepts the upgrade
        // and briefly holds the socket open. A successful client handshake is
        // proof the terminal WebSocket reached this server directly.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws server");
        let addr = listener.local_addr().expect("ws server local_addr");
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                if tokio_tungstenite::accept_async(stream).await.is_ok() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        });

        let base_url = format!("http://{addr}");
        // --api-base-url must outrank a differing --remote-server when the
        // attach origin is chosen (mirrors handle_session_attach precedence).
        let rest = RestTargetArgs {
            api_base_url: Some(base_url.clone()),
            remote_server: Some("http://192.0.2.1:1".to_string()),
            ..RestTargetArgs::default()
        };
        let server = direct_api_base_url_for(&rest)
            .or_else(|| rest.remote_server.clone())
            .expect("api-base-url must win over remote-server");
        assert_eq!(server, base_url, "--api-base-url must be the attach origin");

        let stream = crate::session_attach::connect(crate::session_attach::AttachRequest {
            server,
            session_id: "sess-remote".to_string(),
            read_only: false,
            backlog: None,
            cols: 80,
            rows: 24,
            client: None,
        })
        .await
        .expect("terminal WebSocket must connect directly to the --api-base-url server");
        drop(stream);
    }

    /// A unique log file for one test (AGENTS.md § Test writing guidelines).
    fn unhealthy_daemon_test_log(test_name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-rest-cli-{test_name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, format!("starting {test_name}\n")).expect("write test log");
        path
    }

    fn append_test_log(path: &Path, line: &str) {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open test log");
        writeln!(file, "{line}").expect("append test log");
    }

    fn timed_out_probe_error() -> anyhow::Error {
        anyhow::anyhow!("operation timed out")
            .context("probing local daemon health readiness at http://127.0.0.1:1/api/v1/healthz")
    }

    fn unready_schema_probe_error() -> anyhow::Error {
        anyhow::anyhow!(
            "local daemon session schema readiness probe failed with HTTP 503 Service Unavailable: \
             Database session schema is not ready"
        )
    }

    const ALL_LOCAL_DAEMON_MODES: [LocalDaemonEnsureMode; 3] = [
        LocalDaemonEnsureMode::Strict,
        LocalDaemonEnsureMode::Observer,
        LocalDaemonEnsureMode::ThisBuild,
    ];

    /// A daemon that is running but slow to answer (a loaded host, a daemon
    /// recorded under a tracer) is not a broken one: no command replaces it
    /// because its probe timed out or its connection failed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_running_daemon_that_answers_slowly_is_never_replaced() {
        let log =
            unhealthy_daemon_test_log("a_running_daemon_that_answers_slowly_is_never_replaced");
        for mode in ALL_LOCAL_DAEMON_MODES {
            append_test_log(&log, &format!("mode={mode:?}"));
            let action = unhealthy_local_daemon_action(mode, true, false, &timed_out_probe_error());
            assert!(
                matches!(action, UnhealthyLocalDaemonAction::LeaveRunning { .. }),
                "{mode:?} must leave a slow running daemon alone, got {action:?}"
            );
        }
    }

    /// A daemon that answered that it cannot serve sessions (HTTP 503 from
    /// `/readyz`) is replaced only by a command about to create work, never by
    /// a read-only observer such as `ah session list`.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_launcher_replaces_a_running_daemon_that_reports_itself_unready() {
        let log = unhealthy_daemon_test_log(
            "only_a_launcher_replaces_a_running_daemon_that_reports_itself_unready",
        );
        append_test_log(&log, "deciding for Strict, ThisBuild and Observer");
        for mode in [
            LocalDaemonEnsureMode::Strict,
            LocalDaemonEnsureMode::ThisBuild,
        ] {
            let action =
                unhealthy_local_daemon_action(mode, true, false, &unready_schema_probe_error());
            match action {
                UnhealthyLocalDaemonAction::Replace { reason } => assert!(
                    reason.contains("HTTP 503"),
                    "the reason shown to the user names the daemon's answer: {reason}"
                ),
                other => panic!("{mode:?} should replace an unready daemon, got {other:?}"),
            }
        }
        let action = unhealthy_local_daemon_action(
            LocalDaemonEnsureMode::Observer,
            true,
            false,
            &unready_schema_probe_error(),
        );
        assert!(
            matches!(action, UnhealthyLocalDaemonAction::LeaveRunning { .. }),
            "an observer must not replace a running daemon, got {action:?}"
        );
        for mode in ALL_LOCAL_DAEMON_MODES {
            let action =
                unhealthy_local_daemon_action(mode, true, true, &unready_schema_probe_error());
            assert!(
                matches!(action, UnhealthyLocalDaemonAction::LeaveRunning { .. }),
                "{mode:?} must never replace a running daemon of its own binary, got {action:?}"
            );
        }
    }

    /// A daemon whose process is gone is replaced by every command: its PID
    /// file is stale, and nothing is killed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_daemon_that_is_not_running_is_replaced() {
        let log = unhealthy_daemon_test_log("a_daemon_that_is_not_running_is_replaced");
        for mode in ALL_LOCAL_DAEMON_MODES {
            append_test_log(&log, &format!("mode={mode:?}"));
            match unhealthy_local_daemon_action(mode, false, false, &timed_out_probe_error()) {
                UnhealthyLocalDaemonAction::Replace { reason } => assert!(
                    reason.contains("not running"),
                    "the reason shown to the user says the daemon is gone: {reason}"
                ),
                other => panic!("{mode:?} should replace a dead daemon, got {other:?}"),
            }
        }
    }

    /// Regression: `ah session list` (and every other local-daemon client)
    /// sent SIGTERM and then SIGKILL to a live daemon whose health probe did
    /// not answer within 5 s, so a daemon that was merely slow was killed by
    /// its own client. A running daemon whose REST endpoint accepts and never
    /// answers must be left running, the replacement must not be started, and
    /// the error must name the daemon and say it was left running.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_live_daemon_that_does_not_answer_its_probe_is_left_running() {
        let log = unhealthy_daemon_test_log(
            "a_live_daemon_that_does_not_answer_its_probe_is_left_running",
        );
        let dir = tempfile::tempdir().expect("tempdir");

        // A REST endpoint that accepts connections and never answers them.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind silent REST port");
        let port = listener.local_addr().expect("silent REST port").port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });

        for mode in [
            LocalDaemonEnsureMode::Observer,
            LocalDaemonEnsureMode::Strict,
        ] {
            // The "daemon": a live process the PID file names.
            let mut daemon = std::process::Command::new("sleep")
                .arg("600")
                .spawn()
                .expect("spawn stand-in daemon process");
            let pid_file = dir.path().join(format!("{mode:?}-server.pid"));
            crate::daemon::write_pid_file_atomic(
                &pid_file,
                &crate::daemon::DaemonPidFile {
                    pid: daemon.id(),
                    version: "test".to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    control_sock: dir.path().join("control.sock"),
                    rest: Some(crate::daemon::RestEndpoint {
                        host: "127.0.0.1".to_string(),
                        port,
                    }),
                    ..Default::default()
                },
            )
            .expect("write PID file");

            let respawned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let result = ready_local_daemon_base_url(
                &pid_file,
                &AuthConfig::default(),
                mode,
                Duration::from_secs(1),
                {
                    let respawned = respawned.clone();
                    || async move {
                        respawned.store(true, std::sync::atomic::Ordering::SeqCst);
                        bail!("the test does not start a replacement daemon")
                    }
                },
            )
            .await;

            let still_running = daemon.try_wait().expect("poll stand-in daemon").is_none();
            let error = result.as_ref().err().map(|error| format!("{error:#}"));
            append_test_log(
                &log,
                &format!(
                    "mode={mode:?} still_running={still_running} respawned={} error={error:?}",
                    respawned.load(std::sync::atomic::Ordering::SeqCst)
                ),
            );
            let _ = daemon.kill();
            let _ = daemon.wait();

            assert!(
                still_running,
                "{mode:?}: the client killed a live daemon that was only slow (log: {})",
                log.display()
            );
            assert!(
                !respawned.load(std::sync::atomic::Ordering::SeqCst),
                "{mode:?}: no replacement daemon may be started beside a live one (log: {})",
                log.display()
            );
            let error = error.expect("an unanswered probe is still an error");
            assert!(
                error.contains(&format!("pid {}", daemon.id()))
                    && error.contains("left it running"),
                "{mode:?}: the error names the daemon and says it was left running: {error} (log: {})",
                log.display()
            );
            assert!(
                pid_file.exists(),
                "{mode:?}: the live daemon's PID file is kept"
            );
        }
    }

    /// A minimal HTTP/1.1 responder standing in for the daemon's REST port.
    /// `respond(path)` gives the status line to answer with, or `None` to
    /// close the connection without answering.
    #[cfg(unix)]
    fn spawn_probe_server(respond: impl Fn(&str) -> Option<&'static str> + Send + 'static) -> u16 {
        use std::io::Read as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe server");
        let port = listener.local_addr().expect("probe server address").port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => request.extend_from_slice(&chunk[..read]),
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let path = request.split_whitespace().nth(1).unwrap_or("").to_string();
                if let Some(status) = respond(&path) {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                         Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    );
                }
            }
        });
        port
    }

    #[cfg(unix)]
    fn write_test_daemon_pid_file(path: &Path, pid: u32, rest_port: u16) {
        crate::daemon::write_pid_file_atomic(
            path,
            &crate::daemon::DaemonPidFile {
                pid,
                version: "test".to_string(),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock: path.with_extension("sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: rest_port,
                }),
                ..Default::default()
            },
        )
        .expect("write PID file");
    }

    #[cfg(unix)]
    fn spawn_stand_in_daemon() -> std::process::Child {
        std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .expect("spawn stand-in daemon process")
    }

    /// S3 regression: the readiness probe was one 5 s attempt whatever
    /// `AH_DAEMON_DISCOVERY_TIMEOUT` said, so under a recorder every REST
    /// command failed against a daemon that discovery had just found. A daemon
    /// that starts answering within the discovery budget is used.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_slow_daemon_is_waited_for_within_the_discovery_budget() {
        let log =
            unhealthy_daemon_test_log("a_slow_daemon_is_waited_for_within_the_discovery_budget");
        let dir = tempfile::tempdir().expect("tempdir");
        let started = std::time::Instant::now();
        // Closes every connection unanswered for its first 3 s, then is ready.
        let port = spawn_probe_server(move |_path| {
            (started.elapsed() >= Duration::from_secs(3)).then_some("200 OK")
        });
        let mut daemon = spawn_stand_in_daemon();
        let pid_file = dir.path().join("server.pid");
        write_test_daemon_pid_file(&pid_file, daemon.id(), port);

        let result = ready_local_daemon_base_url(
            &pid_file,
            &AuthConfig::default(),
            LocalDaemonEnsureMode::Observer,
            Duration::from_secs(60),
            || async { bail!("the test does not start a replacement daemon") },
        )
        .await;
        let still_running = daemon.try_wait().expect("poll stand-in daemon").is_none();
        append_test_log(
            &log,
            &format!(
                "result={:?} still_running={still_running} after {:?}",
                result.as_ref().map_err(|error| format!("{error:#}")),
                started.elapsed()
            ),
        );
        let _ = daemon.kill();
        let _ = daemon.wait();

        assert_eq!(
            result.as_ref().map_err(|error| format!("{error:#}")),
            Ok(&format!("http://127.0.0.1:{port}")),
            "a daemon that answers within the budget is used (log: {})",
            log.display()
        );
        assert!(
            still_running,
            "the slow daemon is never killed (log: {})",
            log.display()
        );
    }

    /// The probe-and-replace path end to end: a running daemon answers
    /// `/readyz` with HTTP 503, a launcher replaces it, the replacement is
    /// started, and its URL is returned.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_launcher_replaces_a_daemon_that_reports_itself_unready() {
        let log =
            unhealthy_daemon_test_log("a_launcher_replaces_a_daemon_that_reports_itself_unready");
        let dir = tempfile::tempdir().expect("tempdir");
        let unready_port = spawn_probe_server(|path| {
            Some(if path.ends_with("/readyz") {
                "503 Service Unavailable"
            } else {
                "200 OK"
            })
        });
        let ready_port = spawn_probe_server(|_path| Some("200 OK"));
        let mut daemon = spawn_stand_in_daemon();
        let pid_file = dir.path().join("server.pid");
        write_test_daemon_pid_file(&pid_file, daemon.id(), unready_port);

        let respawned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = ready_local_daemon_base_url(
            &pid_file,
            &AuthConfig::default(),
            LocalDaemonEnsureMode::Strict,
            Duration::from_secs(60),
            {
                let respawned = respawned.clone();
                let pid_file = pid_file.clone();
                move || async move {
                    respawned.store(true, std::sync::atomic::Ordering::SeqCst);
                    // The replacement: this (live) process, answering ready.
                    write_test_daemon_pid_file(&pid_file, std::process::id(), ready_port);
                    Ok(())
                }
            },
        )
        .await;
        let exited = daemon.try_wait().expect("poll stand-in daemon").is_some();
        append_test_log(
            &log,
            &format!(
                "result={:?} exited={exited}",
                result.as_ref().map_err(|error| format!("{error:#}"))
            ),
        );
        let _ = daemon.kill();
        let _ = daemon.wait();

        assert!(
            exited,
            "the unready daemon was stopped (log: {})",
            log.display()
        );
        assert!(
            respawned.load(std::sync::atomic::Ordering::SeqCst),
            "a replacement was started (log: {})",
            log.display()
        );
        assert_eq!(
            result.as_ref().map_err(|error| format!("{error:#}")),
            Ok(&format!("http://127.0.0.1:{ready_port}")),
            "(log: {})",
            log.display()
        );
    }

    /// Regression (recorded-daemon runs, 2026-11-26): `/readyz` answers 503
    /// whenever its query of the session database fails, which a daemon whose
    /// database is busy (write-locked by its own startup passes, or a pool
    /// waiting under a recorder) does as well as one whose schema is missing.
    /// `ah session start` then sent SIGTERM and SIGKILL to a live daemon of
    /// its own build. A running daemon that runs this client's own binary is
    /// never stopped by a client: it is probed until the discovery budget
    /// runs out and the client fails, naming its pid.
    ///
    /// The stand-in daemon is this test process: it is live and runs the
    /// client's binary.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_launcher_never_replaces_a_running_daemon_of_its_own_binary_that_answers_503() {
        let log = unhealthy_daemon_test_log(
            "a_launcher_never_replaces_a_running_daemon_of_its_own_binary_that_answers_503",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let readyz_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let port = spawn_probe_server({
            let readyz_hits = readyz_hits.clone();
            move |path| {
                Some(if path.ends_with("/readyz") {
                    readyz_hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    "503 Service Unavailable"
                } else {
                    "200 OK"
                })
            }
        });
        let own_pid = std::process::id();
        let pid_file = dir.path().join("server.pid");
        write_test_daemon_pid_file(&pid_file, own_pid, port);

        let budget = Duration::from_secs(2);
        let started = std::time::Instant::now();
        let respawned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = ready_local_daemon_base_url(
            &pid_file,
            &AuthConfig::default(),
            LocalDaemonEnsureMode::Strict,
            budget,
            {
                let respawned = respawned.clone();
                || async move {
                    respawned.store(true, std::sync::atomic::Ordering::SeqCst);
                    bail!("the test does not start a replacement daemon")
                }
            },
        )
        .await;
        let waited = started.elapsed();
        let error = result.as_ref().err().map(|error| format!("{error:#}"));
        let hits = readyz_hits.load(std::sync::atomic::Ordering::SeqCst);
        append_test_log(
            &log,
            &format!(
                "waited={waited:?} readyz_hits={hits} respawned={} error={error:?}",
                respawned.load(std::sync::atomic::Ordering::SeqCst)
            ),
        );

        assert!(
            !respawned.load(std::sync::atomic::Ordering::SeqCst),
            "no replacement may be started for a live daemon of this binary (log: {})",
            log.display()
        );
        let error = error.expect("a daemon that never gets ready is still an error");
        assert!(
            error.contains(&format!("pid {own_pid}")) && error.contains("left it running"),
            "the error names the daemon and says it was left running: {error} (log: {})",
            log.display()
        );
        assert!(
            waited >= budget && hits >= 2,
            "a 503 from a daemon of this binary is probed again until the budget runs out: \
             waited {waited:?}, {hits} probe(s) (log: {})",
            log.display()
        );
        assert!(pid_file.exists(), "the live daemon's PID file is kept");
    }

    /// `AH_DAEMON_PROBE_TIMEOUT_SECS` takes a whole number of seconds from 1
    /// to one year (as `AH_DB_ACQUIRE_TIMEOUT_SECS` does); unset or blank keeps
    /// the 5 s default, and an unusable value is an error naming the variable.
    #[test]
    #[serial_test::parallel(env)]
    fn the_probe_timeout_override_takes_whole_seconds_up_to_a_year() {
        let resolve = |value: Option<&str>| {
            resolve_local_daemon_probe_timeout(|name| {
                assert_eq!(name, DAEMON_PROBE_TIMEOUT_ENV);
                value.map(str::to_string)
            })
        };
        assert_eq!(resolve(None), Ok(LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT));
        assert_eq!(resolve(Some("  ")), Ok(LOCAL_DAEMON_HEALTH_PROBE_TIMEOUT));
        assert_eq!(resolve(Some("120")), Ok(Duration::from_secs(120)));
        assert_eq!(resolve(Some(" 1 ")), Ok(Duration::from_secs(1)));
        assert_eq!(
            resolve(Some("31536000")),
            Ok(Duration::from_secs(365 * 24 * 60 * 60))
        );
        for unusable in [
            "0",
            "2h",
            "1.5",
            "+5",
            "-1",
            "31536001",
            "99999999999999999999999",
        ] {
            match resolve(Some(unusable)) {
                Err(message) => assert!(
                    message.contains(DAEMON_PROBE_TIMEOUT_ENV) && message.contains(unusable.trim()),
                    "{unusable:?}: the error names the variable and the value: {message}"
                ),
                Ok(timeout) => panic!("{unusable:?} must be refused, got {timeout:?}"),
            }
        }
    }

    /// A recorded daemon answers `/healthz` in tens of seconds. With the
    /// per-request budget fixed at 5 s every probe timed out, and
    /// `ah session list` gave up after the whole discovery budget although the
    /// daemon answered. The budget given is the one each probe request uses.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn each_readiness_probe_request_waits_as_long_as_the_probe_timeout_says() {
        use std::io::Read as _;
        let log = unhealthy_daemon_test_log(
            "each_readiness_probe_request_waits_as_long_as_the_probe_timeout_says",
        );
        // Answers every request after 6 s, longer than the 5 s default.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind slow probe server");
        let port = listener.local_addr().expect("slow probe server address").port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    std::thread::sleep(Duration::from_secs(6));
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    );
                });
            }
        });
        let started = std::time::Instant::now();
        let result = probe_local_daemon_ready_within(
            &format!("http://127.0.0.1:{port}"),
            &AuthConfig::default(),
            Duration::from_secs(20),
        )
        .await;
        append_test_log(
            &log,
            &format!(
                "result={:?} after {:?}",
                result.as_ref().map_err(|error| format!("{error:#}")),
                started.elapsed()
            ),
        );
        assert!(
            result.is_ok(),
            "a daemon that answers within the probe timeout passes: {:?} (log: {})",
            result.map_err(|error| format!("{error:#}")),
            log.display()
        );
    }

    /// S2 regression: the restart re-read the PID file and killed whatever
    /// daemon it named by then, so a client that judged pid A could kill a
    /// healthy daemon B that another client (or a hot upgrade) had just
    /// started. It must stop only the daemon it judged.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn the_restart_stops_only_the_daemon_that_was_judged() {
        let log = unhealthy_daemon_test_log("the_restart_stops_only_the_daemon_that_was_judged");
        let dir = tempfile::tempdir().expect("tempdir");
        let mut newer_daemon = spawn_stand_in_daemon();
        let pid_file = dir.path().join("server.pid");
        write_test_daemon_pid_file(&pid_file, newer_daemon.id(), 1);
        let judged_pid = newer_daemon.id().wrapping_add(100_000);

        for expected in [Some(judged_pid), None] {
            let result = restart_local_daemon_from_pid_file(&pid_file, expected).await;
            let still_running = newer_daemon.try_wait().expect("poll daemon").is_none();
            append_test_log(
                &log,
                &format!(
                    "expected={expected:?} result={:?} still_running={still_running} pid_file_kept={}",
                    result.as_ref().map_err(|error| format!("{error:#}")),
                    pid_file.exists()
                ),
            );
            if !still_running {
                let _ = newer_daemon.wait();
            }
            assert!(
                still_running,
                "expected={expected:?}: a daemon the client did not judge was killed (log: {})",
                log.display()
            );
            assert!(
                pid_file.exists(),
                "expected={expected:?}: its PID file is kept (log: {})",
                log.display()
            );
        }
        let _ = newer_daemon.kill();
        let _ = newer_daemon.wait();
    }

    /// S2: with no PID file (a hot upgrade between the predecessor removing
    /// its file and the successor writing one), a daemon that holds the
    /// instance lock is running, not gone.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_daemon_holding_the_instance_lock_without_a_pid_file_is_running() {
        let log = unhealthy_daemon_test_log(
            "a_daemon_holding_the_instance_lock_without_a_pid_file_is_running",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("server.pid");
        assert!(
            !recorded_daemon_running(&pid_file, None),
            "no lock, no PID file: gone"
        );
        let lock = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("take the instance lock")
        .expect("no other holder");
        let running = recorded_daemon_running(&pid_file, None);
        append_test_log(&log, &format!("lock held, no PID file: running={running}"));
        drop(lock);
        assert!(
            running,
            "the instance-lock holder is a running daemon (log: {})",
            log.display()
        );
    }

    /// R2-S1 regression: during a hot upgrade there is always a window with no
    /// PID file (the predecessor removed its file; the successor writes one
    /// only after its database open and migration, minutes under a recorder),
    /// while a daemon holds the instance lock. The readiness wait must sit out
    /// that window within its budget and use the successor at its new port,
    /// not give up claiming the budget ran out.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_hot_upgrade_gap_is_waited_out_and_the_successor_used() {
        let log =
            unhealthy_daemon_test_log("a_hot_upgrade_gap_is_waited_out_and_the_successor_used");
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("server.pid");
        // The upgrading daemons hold the instance lock throughout.
        let lock = ah_server::pidfile::acquire_instance_lock(
            &pid_file,
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .await
        .expect("take the instance lock")
        .expect("no other holder");

        // The predecessor: draining, it no longer answers.
        let predecessor_port = spawn_probe_server(|_path| None);
        let mut predecessor = spawn_stand_in_daemon();
        write_test_daemon_pid_file(&pid_file, predecessor.id(), predecessor_port);
        // The successor, at another port, answers once it is up.
        let successor_port = spawn_probe_server(|_path| Some("200 OK"));
        let mut successor = spawn_stand_in_daemon();

        let upgrade = tokio::spawn({
            let pid_file = pid_file.clone();
            let successor_pid = successor.id();
            async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                std::fs::remove_file(&pid_file).expect("the predecessor removes its PID file");
                // The gap: lock held, no PID file.
                tokio::time::sleep(Duration::from_secs(3)).await;
                write_test_daemon_pid_file(&pid_file, successor_pid, successor_port);
            }
        });

        let result = ready_local_daemon_base_url(
            &pid_file,
            &AuthConfig::default(),
            LocalDaemonEnsureMode::Observer,
            Duration::from_secs(60),
            || async { bail!("the test does not start a replacement daemon") },
        )
        .await;
        upgrade.await.expect("upgrade task");
        let both_running = predecessor.try_wait().expect("poll predecessor").is_none()
            && successor.try_wait().expect("poll successor").is_none();
        append_test_log(
            &log,
            &format!(
                "result={:?} both_running={both_running}",
                result.as_ref().map_err(|error| format!("{error:#}"))
            ),
        );
        for child in [&mut predecessor, &mut successor] {
            let _ = child.kill();
            let _ = child.wait();
        }
        drop(lock);

        assert_eq!(
            result.as_ref().map_err(|error| format!("{error:#}")),
            Ok(&format!("http://127.0.0.1:{successor_port}")),
            "the wait follows the upgrade to the successor (log: {})",
            log.display()
        );
        assert!(both_running, "nothing is killed (log: {})", log.display());
    }
}
