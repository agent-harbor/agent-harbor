// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device side of the remote LLM proxy: [`RemoteProxyClient`]
//! (`specs/Remote-LLM-Proxy.md` § "Certificate distribution" and § "Client
//! side"; milestone M4 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`,
//! decisions Q4, Q5, Q13, Q14, Q15).
//!
//! Before a launch in remote mode ([`ah_config_types::llm_proxy::LlmProxyMode::Remote`]),
//! the client obtains everything the launch needs and **fails closed** on
//! every doubt, with a typed [`RemoteProxyClientError`]; there is never a
//! fallback to direct provider access.
//!
//! 1. **The fingerprint report.** `GET /api/v1/llm-proxy/registration` on the
//!    Agent Harbor server, over the device's authenticated server session
//!    (resolved by [`crate::server_access`], like every REST-backed command).
//!    The report is the trust anchor; a configured `ca-sha256` pin must agree
//!    with it (Q14) and can never replace it.
//! 2. **The verified CA certificate.** When the cached certificate's own
//!    SHA-256 (recomputed from the cached bytes, never read from metadata)
//!    equals the report, it is used without contacting the proxy. Otherwise
//!    the client fetches `GET /.well-known/agent-harbor/proxy-ca.pem` from the
//!    proxy with a dedicated HTTP client that carries **no** credential of any
//!    kind, checks the served certificate's fingerprint against the report,
//!    requires it to be name-constrained
//!    ([`llm_api_proxy::remote::ca::require_name_constrained`]), and only then
//!    writes it to the cache. A failed verification never touches the cache.
//!    The cache is invalidated by a fingerprint change, not by timestamps: a
//!    rotation always changes the fingerprint (new key), and a timestamp can
//!    neither prove nor disprove which certificate the bytes are.
//!
//!    The fetch's TLS session to the proxy listener is not authenticated (the
//!    device has no verified CA yet, and after a rotation its cached one no
//!    longer matches the listener); the fetched bytes are authenticated by the
//!    fingerprint the server vouches for, and nothing secret crosses that
//!    connection.
//! 3. **The device proxy token.** Issued once by the server
//!    (`POST /api/v1/llm-proxy/device-tokens`) and cached in an owner-only
//!    (`0600`) file; reused until it expires. When the proxy refuses the cached
//!    token (revoked server-side), the client issues exactly one new token and
//!    retries once. A revoked *device* cannot be issued a token (Q13) and the
//!    launch fails.
//! 4. **The capture session.** `POST /.well-known/agent-harbor/capture-sessions`
//!    with `Proxy-Authorization: Bearer <token>`, over TLS that trusts **only**
//!    the verified CA (Q15). Its id is what the launch records.
//!
//! The token is never logged, printed or put in an error; [`DeviceProxyToken`]
//! redacts it in `Debug`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::llm_proxy::{RemoteLlmProxy, parse_ca_sha256};
use ah_rest_api_contract::{IssueDeviceTokenRequest, IssuedLlmProxyToken, LlmProxyRegistration};
use anyhow::Context as _;
use chrono::{DateTime, Utc};
use llm_api_proxy::remote::ca::{self, CaError, PublicName};
use llm_api_proxy::remote::server::WELL_KNOWN_CA_PEM;
use llm_api_proxy::remote::{CaptureSessionIssued, WELL_KNOWN_CAPTURE_SESSIONS};
use reqwest::{Method, StatusCode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::rest_cli::RestTarget;

/// The server's remote-proxy API prefix (`specs/REST-Service/API.md`).
const API: &str = "/api/v1/llm-proxy";

/// File name of the verified CA certificate in a server's cache directory.
pub const CA_CACHE_FILE: &str = "proxy-ca.pem";

/// File name of the device token cache in a server's cache directory.
pub const TOKEN_CACHE_FILE: &str = "device-token.json";

/// Largest CA certificate response accepted from a proxy. A CA certificate is
/// a few kilobytes; anything far larger is not one.
const MAX_CA_PEM_BYTES: usize = 64 * 1024;

/// Largest capture-session response accepted from a proxy.
const MAX_CAPTURE_RESPONSE_BYTES: usize = 64 * 1024;

/// A cached token this close to its expiry is replaced before use, so it does
/// not expire between this check and the agent's first request.
const TOKEN_EXPIRY_MARGIN: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

/// Per-request timeout towards the proxy.
const PROXY_TIMEOUT: Duration = Duration::from_secs(30);

/// Why the token step failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRefusal {
    /// The server refuses to issue a token for this device: the device is
    /// revoked (decision Q13) until an operator allows it again.
    DeviceRevoked,
    /// The proxy refused a token the server had just issued (also after the
    /// one re-issue that follows a refused cached token).
    RejectedAfterReissue,
}

impl std::fmt::Display for TokenRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::DeviceRevoked => {
                "the server refuses to issue a proxy token: this device's proxy access is \
                 revoked (an operator can allow it again with `ah servers proxy devices allow`)"
            }
            Self::RejectedAfterReissue => "the proxy refused a newly issued device token",
        })
    }
}

/// Every way a remote-proxy launch preparation fails. Each one fails the
/// launch; none falls back to direct provider access. No variant carries a
/// token value.
#[derive(Debug, thiserror::Error)]
pub enum RemoteProxyClientError {
    /// The proxy could not be reached (connection, TLS or timeout).
    #[error("the remote LLM proxy {proxy} is unreachable: {detail}")]
    ProxyUnreachable {
        /// The proxy's origin.
        proxy: String,
        /// The transport failure.
        detail: String,
    },
    /// The Agent Harbor server could not be reached.
    #[error("the Agent Harbor server {server} is unreachable: {detail}")]
    ServerUnreachable {
        /// The server's URL.
        server: String,
        /// The transport failure.
        detail: String,
    },
    /// The server answered with an error (for example a refused credential).
    #[error("the Agent Harbor server {server} refused the request ({status}): {detail}")]
    ServerRefused {
        /// The server's URL.
        server: String,
        /// The HTTP status.
        status: u16,
        /// The server's error text.
        detail: String,
    },
    /// No proxy has registered its CA fingerprint with the server, so there
    /// is nothing to verify the proxy's certificate against.
    #[error(
        "no remote LLM proxy has registered its CA fingerprint with {server}; the proxy's \
         certificate cannot be verified"
    )]
    NotRegistered {
        /// The server's URL.
        server: String,
    },
    /// The proxy served a CA certificate whose fingerprint differs from the
    /// server's report.
    #[error(
        "the remote LLM proxy {proxy} served a CA certificate with fingerprint {served}, but \
         the server reports {reported}"
    )]
    FingerprintMismatch {
        /// The proxy's origin.
        proxy: String,
        /// The fingerprint of the served certificate.
        served: String,
        /// The server's report.
        reported: String,
    },
    /// The configured pin disagrees with the server's report (Q14).
    #[error(
        "the configured llm-proxy ca-sha256 pin {pinned} disagrees with the fingerprint the \
         server reports ({reported})"
    )]
    PinDisagreesWithReport {
        /// The configured pin.
        pinned: String,
        /// The server's report.
        reported: String,
    },
    /// The proxy's CA is not (sufficiently) name-constrained, so trusting it
    /// would let it impersonate other hosts.
    #[error("the remote LLM proxy's CA certificate is refused: {0}")]
    UnconstrainedCa(#[source] CaError),
    /// The device token could not be used.
    #[error("device proxy token refused: {0}")]
    TokenRefused(TokenRefusal),
    /// The proxy refused the capture session for another reason.
    #[error("the remote LLM proxy refused the capture session ({status}): {code}")]
    ProxyRefused {
        /// The HTTP status.
        status: u16,
        /// The proxy's error code (or status text).
        code: String,
    },
    /// A response could not be understood.
    #[error("invalid response from {from}: {detail}")]
    InvalidResponse {
        /// Who answered.
        from: String,
        /// What was wrong.
        detail: String,
    },
    /// The local cache could not be read or written safely.
    #[error("remote LLM proxy cache {path}: {detail}")]
    Cache {
        /// The file or directory.
        path: PathBuf,
        /// What was wrong.
        detail: String,
    },
}

type ClientResult<T> = Result<T, RemoteProxyClientError>;

/// A device proxy token. `Debug` never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceProxyToken(String);

impl DeviceProxyToken {
    /// The token value, for the one place that must send it (the device
    /// relay's `Proxy-Authorization`).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for DeviceProxyToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceProxyToken(<redacted>)")
    }
}

/// A CA certificate verified against the server's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCa {
    /// The certificate, PEM.
    pub pem: String,
    /// Its fingerprint (lowercase hex SHA-256 of the DER), equal to the
    /// server's report.
    pub sha256: String,
    /// The cache file holding it, for the agent's trust environment.
    pub path: PathBuf,
    /// Whether this call fetched it from the proxy (`false`: from the cache).
    pub fetched: bool,
}

/// What a capture session is opened for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureSessionParams {
    /// The device's AHR session id.
    pub ah_session_id: String,
    /// The agent (`claude`, `codex`, …).
    pub agent: String,
    /// The proxy-host account; `None` selects the host's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Everything a remote-mode launch needs from the proxy and the server.
#[derive(Debug, Clone)]
pub struct PreparedRemoteProxy {
    /// The proxy's origin.
    pub proxy_url: String,
    /// The verified CA certificate.
    pub ca: VerifiedCa,
    /// The device token the relay presents.
    pub token: DeviceProxyToken,
    /// The capture session the launch's requests belong to.
    pub capture_session: CaptureSessionIssued,
}

/// The token cache file's contents.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedToken {
    /// The server that issued it.
    server: String,
    /// The device it was issued for.
    device_id: String,
    /// Its non-secret id.
    token_id: String,
    /// The value.
    token: String,
    /// Its expiry.
    expires_at: Option<DateTime<Utc>>,
}

/// The device side of the remote LLM proxy (see the module documentation).
pub struct RemoteProxyClient {
    proxy: RemoteLlmProxy,
    server_url: String,
    server: RestTarget,
    device_id: String,
    cache_dir: PathBuf,
}

impl RemoteProxyClient {
    /// A client for `proxy`, vouched for by the server `server` reaches
    /// (`server_url` is its base URL, used for messages and to key the cache),
    /// for device `device_id`, caching under `state_dir`.
    ///
    /// Each server gets its own cache directory under `state_dir` (the server
    /// holds one proxy registration per organization, so the cache is keyed
    /// by the server that vouches, not by the proxy URL).
    pub fn new(
        proxy: RemoteLlmProxy,
        server_url: String,
        server: RestTarget,
        device_id: String,
        state_dir: &Path,
    ) -> Self {
        let key = hex::encode(Sha256::digest(server_url.trim_end_matches('/').as_bytes()));
        Self {
            proxy,
            cache_dir: state_dir.join(&key[..16]),
            server_url,
            server,
            device_id,
        }
    }

    /// A client resolved from the user's configuration: the server named by
    /// `[llm-proxy] server` (else the server `ah login` resolves) through the
    /// shared server resolution, this host's device id, and the default
    /// state directory ([`default_state_dir`]).
    pub fn for_config(
        proxy: RemoteLlmProxy,
        config: &crate::config::ConfigResult,
    ) -> anyhow::Result<Self> {
        let server = match &proxy.server {
            Some(server) => server.clone(),
            None => crate::login::resolve_server(None, config)
                .context("resolve the Agent Harbor server that vouches for the LLM proxy")?,
        };
        let ctx = crate::server_access::ServerAccessContext::from_config_result(config);
        let access = crate::server_access::resolve_server_access(&server, &ctx)?;
        let target =
            crate::rest_cli::RestTargetArgs::default().client_for_server_in(&server, &ctx)?;
        let device_id = crate::servers_proxy::this_device_id(config)?;
        Ok(Self::new(
            proxy,
            access.url,
            target,
            device_id,
            &default_state_dir()?,
        ))
    }

    /// This client's cache directory (one per vouching server).
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// The path the verified CA certificate is cached at.
    pub fn ca_cache_path(&self) -> PathBuf {
        self.cache_dir.join(CA_CACHE_FILE)
    }

    /// The path of the device token cache.
    pub fn token_cache_path(&self) -> PathBuf {
        self.cache_dir.join(TOKEN_CACHE_FILE)
    }

    /// Prepare a launch: the verified CA, a device token the proxy accepts,
    /// and a capture session (module documentation, steps 1-4).
    pub async fn prepare(
        &self,
        params: &CaptureSessionParams,
    ) -> ClientResult<PreparedRemoteProxy> {
        let ca = self.verified_ca().await?;
        let (mut token, mut fresh) = self.load_or_issue_token().await?;
        loop {
            match self.request_capture_session(&ca, &token, params).await? {
                CaptureOutcome::Issued(capture_session) => {
                    return Ok(PreparedRemoteProxy {
                        proxy_url: self.proxy.url.origin().to_string(),
                        ca,
                        token,
                        capture_session,
                    });
                }
                CaptureOutcome::TokenRejected if fresh => {
                    return Err(RemoteProxyClientError::TokenRefused(
                        TokenRefusal::RejectedAfterReissue,
                    ));
                }
                CaptureOutcome::TokenRejected => {
                    // The cached token was revoked (or expired) server-side:
                    // forget it and issue exactly one replacement.
                    tracing::info!(
                        server = %self.server_url,
                        "the remote LLM proxy refused the cached device token; issuing a new one"
                    );
                    self.discard_token()?;
                    token = self.issue_token().await?;
                    fresh = true;
                }
            }
        }
    }

    /// Prepare a launch that joins a capture session an earlier step of the
    /// same launch opened with [`RemoteProxyClient::prepare`] (the recorded
    /// launcher opens it before the recorder starts, so the recording names
    /// it): the verified CA (steps 1-2) and the cached device token (step 3),
    /// without opening a second session.
    ///
    /// The token is the one that opened the session, read back from the
    /// owner-only cache. When the cache no longer holds a token (it was
    /// discarded in between), a new one is issued; the proxy then refuses
    /// the session, because it is bound to the token that opened it, and the
    /// agent's requests fail closed.
    pub async fn verified_ca_and_token(&self) -> ClientResult<(VerifiedCa, DeviceProxyToken)> {
        let ca = self.verified_ca().await?;
        let (token, _) = self.load_or_issue_token().await?;
        Ok((ca, token))
    }

    /// The proxy's CA certificate, verified against the server's report and
    /// the optional pin, from the cache when the report still names it.
    pub async fn verified_ca(&self) -> ClientResult<VerifiedCa> {
        let reported = self.fingerprint_report().await?;
        if let Some(pinned) = &self.proxy.ca_sha256 {
            // Q14: the pin can only add a refusal. It is compared with the
            // report before anything is fetched or read from the cache.
            if *pinned != reported {
                return Err(RemoteProxyClientError::PinDisagreesWithReport {
                    pinned: pinned.clone(),
                    reported,
                });
            }
        }
        if let Some(cached) = self.cached_ca(&reported)? {
            return Ok(cached);
        }
        let pem = self.fetch_ca_pem().await?;
        let inspected =
            ca::inspect(&pem).map_err(|error| RemoteProxyClientError::InvalidResponse {
                from: self.proxy.url.origin().to_string(),
                detail: format!("the served CA certificate does not parse: {error}"),
            })?;
        if inspected.sha256 != reported {
            return Err(RemoteProxyClientError::FingerprintMismatch {
                proxy: self.proxy.url.origin().to_string(),
                served: inspected.sha256,
                reported,
            });
        }
        self.require_constrained(&inspected)?;
        // Only a fully verified certificate reaches the cache.
        let path = self.ca_cache_path();
        self.write_cache_file(&path, &pem, 0o644)?;
        Ok(VerifiedCa {
            pem,
            sha256: reported,
            path,
            fetched: true,
        })
    }

    /// `GET /api/v1/llm-proxy/registration`: the fingerprint the server
    /// vouches for, lowercase hex.
    async fn fingerprint_report(&self) -> ClientResult<String> {
        let (status, text) = self.server_call(Method::GET, "registration", None::<&()>).await?;
        if status == StatusCode::NOT_FOUND {
            return Err(RemoteProxyClientError::NotRegistered {
                server: self.server_url.clone(),
            });
        }
        if !status.is_success() {
            return Err(self.server_refused(status, text));
        }
        let registration: LlmProxyRegistration = serde_json::from_str(&text).map_err(|error| {
            RemoteProxyClientError::InvalidResponse {
                from: self.server_url.clone(),
                detail: format!("the proxy registration does not parse: {error}"),
            }
        })?;
        parse_ca_sha256(&registration.sha256).map_err(|_| RemoteProxyClientError::InvalidResponse {
            from: self.server_url.clone(),
            detail: "the reported CA fingerprint is not a SHA-256 hex digest".to_string(),
        })
    }

    /// The cached certificate when its own fingerprint equals `reported` and
    /// it still passes the constraint check; `None` when it must be fetched.
    fn cached_ca(&self, reported: &str) -> ClientResult<Option<VerifiedCa>> {
        let path = self.ca_cache_path();
        let Some(pem) = self.read_cache_file(&path)? else {
            return Ok(None);
        };
        let Ok(inspected) = ca::inspect(&pem) else {
            tracing::warn!(path = %path.display(), "ignoring an unparsable cached proxy CA");
            return Ok(None);
        };
        if inspected.sha256 != reported {
            return Ok(None);
        }
        self.require_constrained(&inspected)?;
        Ok(Some(VerifiedCa {
            pem,
            sha256: inspected.sha256,
            path,
            fetched: false,
        }))
    }

    /// The constraint check, with the proxy's own host as the one public name
    /// its CA may permit beyond the intercepted provider hosts.
    fn require_constrained(&self, inspected: &ca::InspectedCa) -> ClientResult<()> {
        let public_name: PublicName = self
            .proxy
            .url
            .bare_host()
            .parse()
            .map_err(RemoteProxyClientError::UnconstrainedCa)?;
        ca::require_name_constrained(inspected, &[public_name])
            .map_err(RemoteProxyClientError::UnconstrainedCa)
    }

    /// Fetch the served CA certificate with a client that carries no
    /// credential (module documentation, step 2).
    async fn fetch_ca_pem(&self) -> ClientResult<String> {
        let client = proxy_http_client(TlsTrust::AnyCertificate).map_err(|detail| {
            RemoteProxyClientError::ProxyUnreachable {
                proxy: self.proxy.url.origin().to_string(),
                detail,
            }
        })?;
        let url = format!("{}{WELL_KNOWN_CA_PEM}", self.proxy.url.origin());
        let response = client.get(&url).send().await.map_err(|error| self.unreachable(&error))?;
        let status = response.status();
        let body = read_limited(response, MAX_CA_PEM_BYTES)
            .await
            .map_err(|detail| self.proxy_invalid(detail))?;
        if !status.is_success() {
            return Err(self.proxy_invalid(format!("the CA endpoint answered {status}")));
        }
        String::from_utf8(body).map_err(|_| self.proxy_invalid("the CA certificate is not UTF-8"))
    }

    /// The cached token if usable, else a newly issued one. The flag says
    /// whether it was issued by this call.
    async fn load_or_issue_token(&self) -> ClientResult<(DeviceProxyToken, bool)> {
        let path = self.token_cache_path();
        if let Some(text) = self.read_cache_file(&path)? {
            match serde_json::from_str::<CachedToken>(&text) {
                Ok(cached)
                    if cached.server == self.server_url
                        && cached.device_id == self.device_id
                        && cached
                            .expires_at
                            .is_none_or(|expires| expires - TOKEN_EXPIRY_MARGIN > Utc::now()) =>
                {
                    return Ok((DeviceProxyToken(cached.token), false));
                }
                Ok(_) => {
                    tracing::info!("the cached device proxy token is stale; issuing a new one")
                }
                Err(_) => tracing::warn!(
                    path = %path.display(),
                    "ignoring an unreadable device proxy token cache"
                ),
            }
        }
        Ok((self.issue_token().await?, true))
    }

    /// Issue a device token and cache it (mode `0600`).
    async fn issue_token(&self) -> ClientResult<DeviceProxyToken> {
        let request = IssueDeviceTokenRequest {
            device_id: self.device_id.clone(),
            label: Some("ah remote LLM proxy client".to_string()),
            expires_in_seconds: None,
        };
        let (status, text) =
            self.server_call(Method::POST, "device-tokens", Some(&request)).await?;
        if status == StatusCode::FORBIDDEN && text.contains("llm_proxy_device_revoked") {
            return Err(RemoteProxyClientError::TokenRefused(
                TokenRefusal::DeviceRevoked,
            ));
        }
        if !status.is_success() {
            return Err(self.server_refused(status, text));
        }
        let issued: IssuedLlmProxyToken =
            serde_json::from_str(&text).map_err(|_| RemoteProxyClientError::InvalidResponse {
                from: self.server_url.clone(),
                // Not the parse error: it could quote the token.
                detail: "the issued device token response does not parse".to_string(),
            })?;
        let cached = CachedToken {
            server: self.server_url.clone(),
            device_id: self.device_id.clone(),
            token_id: issued.token_id,
            token: issued.token,
            expires_at: issued.expires_at,
        };
        let text = serde_json::to_string_pretty(&cached).map_err(|error| {
            RemoteProxyClientError::Cache {
                path: self.token_cache_path(),
                detail: format!("serialise: {error}"),
            }
        })?;
        self.write_cache_file(&self.token_cache_path(), &text, 0o600)?;
        Ok(DeviceProxyToken(cached.token))
    }

    /// Forget the cached token.
    fn discard_token(&self) -> ClientResult<()> {
        let path = self.token_cache_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(RemoteProxyClientError::Cache {
                path,
                detail: format!("remove: {error}"),
            }),
        }
    }

    /// `POST /.well-known/agent-harbor/capture-sessions` with the token, over
    /// TLS trusting only `ca`.
    async fn request_capture_session(
        &self,
        ca: &VerifiedCa,
        token: &DeviceProxyToken,
        params: &CaptureSessionParams,
    ) -> ClientResult<CaptureOutcome> {
        let der = rustls_pemfile::certs(&mut ca.pem.as_bytes())
            .next()
            .and_then(Result::ok)
            .ok_or_else(|| RemoteProxyClientError::Cache {
                path: ca.path.clone(),
                detail: "the verified CA certificate does not parse".to_string(),
            })?;
        let client = proxy_http_client(TlsTrust::Only(der)).map_err(|detail| {
            RemoteProxyClientError::ProxyUnreachable {
                proxy: self.proxy.url.origin().to_string(),
                detail,
            }
        })?;
        let url = format!("{}{WELL_KNOWN_CAPTURE_SESSIONS}", self.proxy.url.origin());
        let response = client
            .post(&url)
            .header("proxy-authorization", format!("Bearer {}", token.expose()))
            .json(params)
            .send()
            .await
            .map_err(|error| self.unreachable(&error))?;
        let status = response.status();
        let body = read_limited(response, MAX_CAPTURE_RESPONSE_BYTES)
            .await
            .map_err(|detail| self.proxy_invalid(detail))?;
        match status {
            StatusCode::CREATED => serde_json::from_slice::<CaptureSessionIssued>(&body)
                .map(CaptureOutcome::Issued)
                .map_err(|error| self.proxy_invalid(format!("capture session response: {error}"))),
            // 401: the proxy's verifier rejected the token (unknown, revoked,
            // expired); 407 would mean the header never arrived.
            StatusCode::UNAUTHORIZED => Ok(CaptureOutcome::TokenRejected),
            other => Err(RemoteProxyClientError::ProxyRefused {
                status: other.as_u16(),
                code: serde_json::from_slice::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|json| {
                        json.get("error").and_then(|code| code.as_str()).map(str::to_string)
                    })
                    .unwrap_or_else(|| other.canonical_reason().unwrap_or("error").to_string()),
            }),
        }
    }

    /// One call to the server's remote-proxy API.
    async fn server_call<B: Serialize>(
        &self,
        method: Method,
        route: &str,
        body: Option<&B>,
    ) -> ClientResult<(StatusCode, String)> {
        self.server
            .send_json_status(method, &format!("{API}/{route}"), body)
            .await
            .map_err(|error| RemoteProxyClientError::ServerUnreachable {
                server: self.server_url.clone(),
                detail: format!("{error:#}"),
            })
    }

    fn server_refused(&self, status: StatusCode, text: String) -> RemoteProxyClientError {
        RemoteProxyClientError::ServerRefused {
            server: self.server_url.clone(),
            status: status.as_u16(),
            detail: text.chars().take(512).collect(),
        }
    }

    fn unreachable(&self, error: &reqwest::Error) -> RemoteProxyClientError {
        // `{:#}`-style chain without the URL's query (there is none) or any
        // header: reqwest errors never carry request headers.
        let mut detail = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            detail.push_str(": ");
            detail.push_str(&cause.to_string());
            source = cause.source();
        }
        RemoteProxyClientError::ProxyUnreachable {
            proxy: self.proxy.url.origin().to_string(),
            detail,
        }
    }

    fn proxy_invalid(&self, detail: impl Into<String>) -> RemoteProxyClientError {
        RemoteProxyClientError::InvalidResponse {
            from: self.proxy.url.origin().to_string(),
            detail: detail.into(),
        }
    }

    /// Read a cache file, refusing a symlink, a non-regular file and (on
    /// Unix) one that group or others can access or another user owns.
    fn read_cache_file(&self, path: &Path) -> ClientResult<Option<String>> {
        let cache_error = |detail: String| RemoteProxyClientError::Cache {
            path: path.to_path_buf(),
            detail,
        };
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(cache_error(format!("stat: {error}"))),
        };
        if !metadata.file_type().is_file() {
            return Err(cache_error("not a regular file".to_string()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.uid() != effective_uid() {
                return Err(cache_error("owned by another user".to_string()));
            }
            if path.ends_with(TOKEN_CACHE_FILE) && metadata.mode() & 0o077 != 0 {
                return Err(cache_error(format!(
                    "mode {:o} lets other users read the device token; it must be 0600",
                    metadata.mode() & 0o777
                )));
            }
            if metadata.mode() & 0o022 != 0 {
                return Err(cache_error("writable by group or others".to_string()));
            }
        }
        std::fs::read_to_string(path)
            .map(Some)
            .map_err(|error| cache_error(format!("read: {error}")))
    }

    /// Atomically replace a cache file (`mode` for a new file; the token file
    /// is additionally stripped of group/other bits). The cache directory is
    /// created owner-only. A symlink in place of the file is refused rather
    /// than followed.
    fn write_cache_file(&self, path: &Path, content: &str, mode: u32) -> ClientResult<()> {
        let cache_error = |detail: String| RemoteProxyClientError::Cache {
            path: path.to_path_buf(),
            detail,
        };
        self.ensure_cache_dir()?;
        if std::fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.file_type().is_file()) {
            return Err(cache_error(
                "not a regular file; refusing to replace it".to_string(),
            ));
        }
        config_core::writer::write_text_atomically_with(
            path,
            content,
            &config_core::writer::AtomicWriteOptions {
                new_file_mode: Some(mode),
                private: mode & 0o077 == 0,
            },
        )
        .map_err(|error| cache_error(format!("write: {error:#}")))
    }

    fn ensure_cache_dir(&self) -> ClientResult<()> {
        let dir = &self.cache_dir;
        let cache_error = |detail: String| RemoteProxyClientError::Cache {
            path: dir.clone(),
            detail,
        };
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| cache_error(format!("create: {error}")))?;
        }
        match std::fs::symlink_metadata(dir) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return Err(cache_error("not a directory".to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt as _;
                    builder.mode(0o700);
                }
                builder.create(dir).map_err(|error| cache_error(format!("create: {error}")))?;
            }
            Err(error) => return Err(cache_error(format!("stat: {error}"))),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let metadata =
                std::fs::metadata(dir).map_err(|error| cache_error(format!("stat: {error}")))?;
            if metadata.uid() != effective_uid() || metadata.mode() & 0o077 != 0 {
                return Err(cache_error(format!(
                    "must be owned by this user with mode 0700 (found {:o})",
                    metadata.mode() & 0o777
                )));
            }
        }
        Ok(())
    }
}

/// The capture-session step's two non-error outcomes.
enum CaptureOutcome {
    Issued(CaptureSessionIssued),
    TokenRejected,
}

/// The default cache root: `$XDG_STATE_HOME/agent-harbor/llm-proxy`, else
/// `~/.local/state/agent-harbor/llm-proxy`.
pub fn default_state_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir).join("agent-harbor/llm-proxy"));
    }
    let home = ah_core::resolve_effective_user_home()
        .context("cannot determine $XDG_STATE_HOME or a user home for the LLM proxy cache")?;
    Ok(home.join(".local/state/agent-harbor/llm-proxy"))
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    // SAFETY-free: `geteuid` cannot fail (POSIX.1-2017).
    nix::unistd::geteuid().as_raw()
}

/// Read at most `limit` bytes of a response body.
async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| format!("read body: {error}"))? {
        if body.len() + chunk.len() > limit {
            return Err(format!("the response exceeds {limit} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// What a proxy HTTP client trusts on the listener's TLS.
enum TlsTrust {
    /// Any certificate (the unauthenticated CA fetch; module documentation,
    /// step 2). Handshake signatures are still verified.
    AnyCertificate,
    /// Only certificates chaining to this CA (every authenticated request).
    Only(CertificateDer<'static>),
}

/// An HTTP/1.1 client for the proxy listener: no environment proxy, no
/// redirects, no default headers, a bounded timeout. Nothing in it carries a
/// credential; a caller adds one per request.
fn proxy_http_client(trust: TlsTrust) -> Result<reqwest::Client, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("TLS configuration: {error}"))?;
    let mut tls = match trust {
        TlsTrust::AnyCertificate => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyServerCertificate {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_no_client_auth(),
        TlsTrust::Only(ca) => {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(ca).map_err(|error| format!("trust the verified CA: {error}"))?;
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    // The listener speaks HTTP/1.1 only.
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .timeout(PROXY_TIMEOUT)
        .build()
        .map_err(|error| format!("HTTP client: {error}"))
}

/// Accepts any server certificate but verifies the handshake signatures with
/// the provider's algorithms. Used only for the token-free CA fetch, whose
/// result is authenticated by the server-vouched fingerprint instead.
#[derive(Debug)]
struct AnyServerCertificate {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AnyServerCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_proxy_token_debug_is_redacted() {
        let token = DeviceProxyToken("ahpx_secretvalue".into());
        assert!(!format!("{token:?}").contains("secretvalue"));
        let error = RemoteProxyClientError::TokenRefused(TokenRefusal::DeviceRevoked);
        assert!(error.to_string().contains("revoked"));
    }

    #[test]
    fn default_state_dir_follows_xdg_state_home() {
        let dir = default_state_dir().expect("state dir");
        assert!(dir.ends_with("agent-harbor/llm-proxy"), "{}", dir.display());
    }
}
