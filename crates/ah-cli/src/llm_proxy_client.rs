// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device side of the remote LLM proxy: [`RemoteProxyClient`]
//! (`specs/Remote-LLM-Proxy-Trust.md` § "Certificate distribution" and
//! `specs/Remote-LLM-Proxy-Launch.md` § "Client side"; milestone M4 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`,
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
//!    requires it to be name-constrained for the proxy's host and the public
//!    names the report declares ([`llm_api_proxy::remote::ca::require_proxy_ca`],
//!    decision Q30), and only then writes it to the cache. A failed verification never touches the cache.
//!    The cache is invalidated by a fingerprint change, not by timestamps: a
//!    rotation always changes the fingerprint (new key), and a timestamp can
//!    neither prove nor disprove which certificate the bytes are.
//!
//!    The fetch's TLS session to the proxy listener is not authenticated (the
//!    device has no verified CA yet, and after a rotation its cached one no
//!    longer matches the listener); the fetched bytes are authenticated by the
//!    fingerprint the server vouches for, and nothing secret crosses that
//!    connection.
//! 3. **The device proxy token** (decision Q28). One token per device and
//!    vouching server, in the owner-only (`0600`) [`DeviceTokenStore`] that
//!    `ah servers proxy register` writes. A launch uses the stored token; with
//!    none stored (or one that expired) it registers the device itself
//!    (`POST /api/v1/llm-proxy/device-tokens`) into the same store. When the
//!    proxy refuses the stored token (revoked server-side) the launch fails
//!    with [`TokenRefusal::StoredTokenRefused`] and nothing is issued: an
//!    automatic replacement would make revoking a token meaningless. A
//!    revoked *device* cannot be issued a token (Q13). A token is never
//!    requested over plain HTTP from a non-loopback server unless
//!    `llm-proxy.allow-plain-http` allows it (Q29).
//! 4. **The capture session.** `POST /.well-known/agent-harbor/capture-sessions`
//!    with `Proxy-Authorization: Bearer <token>`, over TLS that trusts **only**
//!    the verified CA (Q15). Its id is what the launch records.
//!
//! A call that fails while connecting (refused, reset, timed out, or the
//! name did not resolve; never a TLS failure, never an answer) is repeated
//! after a short delay, within a budget of a few seconds that every call of
//! one launch shares ([`RemoteProxyClient::with_connect_retry`],
//! [`crate::connect_retry`], decision Q103). Only then does the launch fail
//! with [`RemoteProxyClientError::ServerUnreachable`] or
//! [`RemoteProxyClientError::ProxyUnreachable`], which say how often they
//! retried.
//!
//! The token is never logged, printed or put in an error; [`DeviceProxyToken`]
//! redacts it in `Debug`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::llm_proxy::{RemoteLlmProxy, parse_ca_sha256};
use ah_rest_api_contract::{
    IssueDeviceTokenRequest, IssuedLlmProxyToken, LlmProxyNameConstraints, LlmProxyRegistration,
};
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

use crate::connect_retry::ConnectRetry;
use crate::rest_cli::RestTarget;

/// The server's remote-proxy API prefix (`specs/REST-Service/API.md`).
const API: &str = "/api/v1/llm-proxy";

/// File name of the verified CA certificate in a server's cache directory.
pub const CA_CACHE_FILE: &str = "proxy-ca.pem";

/// File name of the device token cache in a server's cache directory.
pub const TOKEN_CACHE_FILE: &str = "device-token.json";

/// File name of the device token store's advisory lock, beside the store.
const TOKEN_LOCK_FILE: &str = "device-token.lock";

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

/// How long one call to the server may take, its connect retries included.
/// The REST client sets no timeout of its own, so without this a launch
/// whose server accepts the connection and never answers (a stalled
/// database behind it) would wait for ever before its agent starts; with
/// it, the launch fails with [`RemoteProxyClientError::ServerUnreachable`].
const SERVER_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `ah health fix-proxy-trust` waits for the server's CA report
/// ([`RemoteProxyClient::ca_report`]) before it counts as unavailable.
pub const CA_REPORT_TIMEOUT: Duration = Duration::from_secs(20);

/// Why [`RemoteProxyClient::ca_report`] has no report to give (decision
/// Q105).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaReportError {
    /// No valid report was obtained: why.
    Unavailable(String),
    /// A valid report naming `reported`, which the configured `ca-sha256`
    /// pin `pinned` refuses (Q14).
    PinRefused {
        /// The configured pin.
        pinned: String,
        /// The fingerprint the server reports.
        reported: String,
    },
}

/// Why the token step failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenRefusal {
    /// The server refuses to issue a token for this device: the device is
    /// revoked (decision Q13) until an operator allows it again.
    DeviceRevoked,
    /// The proxy refused the device's stored token (revoked, or expired on
    /// the server). It is not replaced automatically (decision Q28).
    StoredTokenRefused {
        /// The refused token's non-secret id.
        token_id: String,
    },
    /// The proxy refused a token the server had just issued.
    RejectedNewlyIssued,
}

impl std::fmt::Display for TokenRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeviceRevoked => f.write_str(
                "the server refuses to issue a proxy token: this device's proxy access is \
                 revoked (an operator can allow it again with `ah servers proxy devices allow`)",
            ),
            Self::StoredTokenRefused { token_id } => write!(
                f,
                "the proxy refused this device's proxy token {token_id} (revoked, or expired on \
                 the server); it is not replaced automatically, so that revoking it takes \
                 effect. Run `ah servers proxy register` to issue a new one"
            ),
            Self::RejectedNewlyIssued => {
                f.write_str("the proxy refused a device token the server had just issued")
            }
        }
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
    /// A proxy token would be requested over plain HTTP from a non-loopback
    /// server, which puts it on the wire in clear text (decision Q29).
    #[error(
        "refusing to request a proxy token from {server} over plain HTTP: the response carries \
         the token in clear text. Use the server's https:// URL, or set \
         `llm-proxy.allow-plain-http = true` if this network protects the traffic itself"
    )]
    PlainHttpRefused {
        /// The server's URL.
        server: String,
    },
    /// The proxy refused the capture session for another reason.
    #[error(
        "the remote LLM proxy refused the capture session ({status}): {code}{}",
        refusal_reason_suffix(.message.as_deref())
    )]
    ProxyRefused {
        /// The HTTP status.
        status: u16,
        /// The proxy's error code (or status text).
        code: String,
        /// The proxy's own account of the refusal (the body's `message`), so
        /// the operator learns which field it refused and why, not only the
        /// code: an invalid request names the field it could not accept.
        /// Absent when the body carries none.
        message: Option<String>,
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

/// The longest proxy refusal message a launch error repeats; a longer one is
/// cut, with an ellipsis.
const MAX_REFUSAL_MESSAGE_CHARS: usize = 300;

/// A proxy's refusal message as a terminal line may carry it: control
/// characters (an escape sequence, a newline that would forge another line)
/// and invisible formatting characters (bidirectional overrides and
/// isolates, which reorder what the line shows, and zero-width characters)
/// become spaces, runs of whitespace collapse, and the length is bounded. The
/// proxy is authenticated, but its text is still another machine's. `None`
/// when nothing printable is left.
fn printable_reason(message: &str) -> Option<String> {
    let cleaned: String = message
        .chars()
        .map(|c| {
            if c.is_control() || is_invisible_format(c) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.chars().count() <= MAX_REFUSAL_MESSAGE_CHARS {
        return Some(cleaned);
    }
    let mut cut: String = cleaned.chars().take(MAX_REFUSAL_MESSAGE_CHARS).collect();
    cut.push('…');
    Some(cut)
}

/// Whether `c` is one of the invisible Unicode format characters (category
/// Cf) a terminal line must not carry from another machine: the soft hyphen,
/// the Arabic letter mark, zero-width characters, the bidirectional marks,
/// embeddings, overrides and isolates, the invisible operators and the byte
/// order mark (https://www.unicode.org/reports/tr9/#Explicit_Directional_Formatting_Characters).
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// ` (<message>)` after a refusal code, or nothing.
fn refusal_reason_suffix(message: Option<&str>) -> String {
    message.map(|message| format!(" ({message})")).unwrap_or_default()
}

/// A device proxy token. `Debug` never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceProxyToken(String);

impl DeviceProxyToken {
    /// The token value, for the places that must send it: the device
    /// relay's `Proxy-Authorization`, and a managed proxy's
    /// `/prepare-session` (RLP-AREQ10, [`prepare_managed_session`]).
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
    /// The proxy-host account (`--account`); `None` lets the proxy host
    /// select one (`specs/Remote-LLM-Proxy-Account-Selection.md`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The session's persisted `associated_account` (a fork's inherited one,
    /// a resumed or migrated session's): the affinity hint of decision Q34.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub associated_account: Option<String>,
    /// The session's effective repository LLM policy in portable form
    /// (RLP-AREQ6, decision Q35).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_policy: Option<ah_credentials::remote_policy::PortableRepoLlmPolicy>,
    /// The agent's own conversation id the launch continues, read from the
    /// operator's passthrough arguments (`--resume <id>`, `codex exec
    /// resume|fork <id>`): the proxy binds the session to the account that
    /// served that conversation (decision Q119). Never sent when `None`, so
    /// a request without it is the one a proxy older than Q119 accepts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continues_native_session: Option<String>,
    /// The parent's AH session id when the session is a fork child: the
    /// proxy binds the child to the account the parent's affinity record
    /// holds now, after any runtime switch the device's row does not follow
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` step 2, ABG-M1). Never
    /// sent when `None`, so a request without it is the one a proxy older
    /// than ABG-M1 accepts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    /// The Manager's proxy-fed baseline feed stage for this session
    /// (`specs/Manager-Agent.md` FM-AREQ36): the proxy answers the baseline's
    /// journal-feed turns itself. Never sent when `None`; a proxy that does
    /// not take it refuses the request, and the launch fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager_feed: Option<ah_domain_types::manager_feed::ManagerFeedSpec>,
    /// The selection strategy the proxy host orders its scored choice by
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1):
    /// `highest-limit` or `round-robin`. Never sent for the default strategy
    /// (`balanced`, which is what a request that names none gets) or for a
    /// named account, so a launch that asks for neither is the request a proxy
    /// host that predates strategies accepts; a host that predates them
    /// refuses the field as unknown, and the launch is refused naming the
    /// strategy rather than run on another one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_strategy: Option<String>,
    /// The Manager's prefix-normalization stage for this session
    /// (`specs/Manager-Agent.md` FM-AREQ37): the proxy rewrites the session's
    /// requests by the rules it names. Never sent when `None`; a proxy that
    /// does not take it refuses the request, and the launch fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix_normalization:
        Option<ah_domain_types::prefix_normalization::PrefixNormalizationSpec>,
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

/// The token store file's contents.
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

/// A device token read from (or just written to) the [`DeviceTokenStore`].
#[derive(Debug, Clone)]
pub struct StoredToken {
    /// Its non-secret id.
    pub token_id: String,
    /// The value (redacted in `Debug`).
    pub token: DeviceProxyToken,
    /// Its expiry.
    pub expires_at: Option<DateTime<Utc>>,
}

/// What became of the token a registration replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacedToken {
    /// It was revoked on the server.
    Revoked {
        /// Its id.
        token_id: String,
    },
    /// It could not be revoked; it stays active until it expires unless an
    /// operator revokes it (`ah servers proxy tokens revoke`).
    NotRevoked {
        /// Its id.
        token_id: String,
        /// Why.
        detail: String,
    },
}

/// The outcome of [`DeviceTokenStore::register`].
#[derive(Debug, Clone)]
pub struct Registration {
    /// The new token.
    pub token: StoredToken,
    /// The device it was issued for.
    pub device_id: String,
    /// The store file holding it.
    pub path: PathBuf,
    /// The token it replaced, if the store held one for this device.
    pub replaced: Option<ReplacedToken>,
}

/// Decision Q29: refuse to request a proxy token from `server` over plain
/// HTTP unless its host is a loopback host (`localhost`, `127.0.0.0/8`,
/// `::1`) or `allow_plain_http` (`llm-proxy.allow-plain-http`) is set. The
/// issue response carries the token, so plain HTTP across a network would put
/// it on the wire in clear text. `https://` is always accepted; any other
/// scheme is refused.
pub fn require_token_channel(server: &reqwest::Url, allow_plain_http: bool) -> ClientResult<()> {
    let refused = || RemoteProxyClientError::PlainHttpRefused {
        server: server.as_str().trim_end_matches('/').to_string(),
    };
    match server.scheme() {
        "https" => Ok(()),
        "http" if url_host_is_loopback(server) => Ok(()),
        "http" if allow_plain_http => {
            tracing::warn!(
                server = %server,
                "requesting a proxy token over plain HTTP because llm-proxy.allow-plain-http is set"
            );
            Ok(())
        }
        _ => Err(refused()),
    }
}

/// Whether `url` names a loopback host (`localhost`, `127.0.0.0/8`, `::1`).
/// Only literal addresses and the name `localhost` count: a name that merely
/// resolves to a loopback address today could resolve elsewhere tomorrow.
fn url_host_is_loopback(url: &reqwest::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The owner-only cache directory of one vouching server.
#[derive(Debug, Clone)]
struct CacheDir {
    dir: PathBuf,
}

impl CacheDir {
    /// The directory for the server at `server_url` under `state_dir` (the
    /// first 16 hex digits of the SHA-256 of its URL).
    fn for_server(state_dir: &Path, server_url: &str) -> Self {
        let key = hex::encode(Sha256::digest(server_url.trim_end_matches('/').as_bytes()));
        Self {
            dir: state_dir.join(&key[..16]),
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Read a cache file, refusing a symlink, a non-regular file and (on
    /// Unix) one that group or others can access or another user owns.
    fn read(&self, path: &Path) -> ClientResult<Option<String>> {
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
    fn write(&self, path: &Path, content: &str, mode: u32) -> ClientResult<()> {
        let cache_error = |detail: String| RemoteProxyClientError::Cache {
            path: path.to_path_buf(),
            detail,
        };
        self.ensure()?;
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

    fn ensure(&self) -> ClientResult<()> {
        let dir = &self.dir;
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

/// One server-side call of the remote-proxy API, shared by the token store
/// and the client. A failure to connect is retried within `retry`'s budget
/// (decision Q103); it never sent the request, so retrying a `POST` or a
/// `DELETE` cannot apply it twice. An answer, whatever its status, is
/// returned as it is. The whole call, retries included, is bounded by
/// `deadline` ([`SERVER_CALL_TIMEOUT`]).
async fn server_call<B: Serialize>(
    server: &RestTarget,
    server_url: &str,
    retry: &ConnectRetry,
    deadline: Duration,
    method: Method,
    route: &str,
    body: Option<&B>,
) -> ClientResult<(StatusCode, String)> {
    let path = format!("{API}/{route}");
    let label = format!("{method} {server_url}{path}");
    let call = retry.run(
        &label,
        || server.send_json_status(method.clone(), &path, body),
        crate::connect_retry::transient_connect_failure_anyhow,
    );
    tokio::time::timeout(deadline, call)
        .await
        .map_err(|_| RemoteProxyClientError::ServerUnreachable {
            server: server_url.to_string(),
            detail: format!("{method} {path} got no answer within {deadline:?}"),
        })?
        .map_err(|failed| RemoteProxyClientError::ServerUnreachable {
            server: server_url.to_string(),
            detail: format!("{:#}{}", failed.error, failed.note()),
        })
}

fn server_refused(server_url: &str, status: StatusCode, text: String) -> RemoteProxyClientError {
    RemoteProxyClientError::ServerRefused {
        server: server_url.to_string(),
        status: status.as_u16(),
        detail: text.chars().take(512).collect(),
    }
}

/// The device's proxy token for one vouching server (decision Q28,
/// `specs/Remote-LLM-Proxy-Trust.md` § Device authentication): one owner-only file,
/// `<state>/<server key>/device-token.json`, written by
/// `ah servers proxy register` ([`DeviceTokenStore::register`]) and read by
/// every remote-mode launch ([`DeviceTokenStore::usable_or_register`]).
pub struct DeviceTokenStore {
    server_url: String,
    server: RestTarget,
    device_id: String,
    cache: CacheDir,
    allow_plain_http: bool,
    /// The budget for transient connection failures (decision Q103).
    retry: ConnectRetry,
    /// How long one server call may take ([`SERVER_CALL_TIMEOUT`]).
    server_deadline: Duration,
}

impl DeviceTokenStore {
    /// The store of device `device_id` for the server `server` reaches
    /// (`server_url` is its base URL, which keys the directory under
    /// `state_dir`).
    pub fn new(
        server_url: String,
        server: RestTarget,
        device_id: String,
        state_dir: &Path,
    ) -> Self {
        Self {
            cache: CacheDir::for_server(state_dir, &server_url),
            server_url,
            server,
            device_id,
            allow_plain_http: false,
            retry: ConnectRetry::new(),
            server_deadline: SERVER_CALL_TIMEOUT,
        }
    }

    /// Draw retries of transient connection failures from `retry`, a budget
    /// shared with the launch's other calls (decision Q103).
    pub fn with_connect_retry(mut self, retry: ConnectRetry) -> Self {
        self.retry = retry;
        self
    }

    /// Allow requesting a token over plain HTTP from a non-loopback server
    /// (`llm-proxy.allow-plain-http`, decision Q29).
    pub fn with_plain_http_allowed(mut self, allow: bool) -> Self {
        self.allow_plain_http = allow;
        self
    }

    /// The store file.
    pub fn path(&self) -> PathBuf {
        self.cache.file(TOKEN_CACHE_FILE)
    }

    /// The store's directory (one per vouching server).
    pub fn dir(&self) -> &Path {
        &self.cache.dir
    }

    /// The stored token for this server and device, whatever its expiry.
    /// `None` when the store is empty, unreadable as JSON, or holds a token
    /// of another server or device.
    pub fn stored(&self) -> ClientResult<Option<StoredToken>> {
        let path = self.path();
        let Some(text) = self.cache.read(&path)? else {
            return Ok(None);
        };
        match serde_json::from_str::<CachedToken>(&text) {
            Ok(cached)
                if cached.server == self.server_url && cached.device_id == self.device_id =>
            {
                Ok(Some(StoredToken {
                    token_id: cached.token_id,
                    token: DeviceProxyToken(cached.token),
                    expires_at: cached.expires_at,
                }))
            }
            Ok(_) => {
                tracing::info!(
                    path = %path.display(),
                    "the stored device proxy token belongs to another server or device"
                );
                Ok(None)
            }
            Err(_) => {
                // Not the parse error: it could quote the token.
                tracing::warn!(path = %path.display(), "ignoring an unreadable device token store");
                Ok(None)
            }
        }
    }

    /// The token a launch uses: the stored one while it is not about to
    /// expire, else a new registration into the store (a first launch, or a
    /// renewal). The flag says whether this call issued it.
    ///
    /// The store is read again under its lock before registering, so
    /// launches that start together on a device with an empty store issue
    /// one token between them, not one each.
    pub async fn usable_or_register(&self) -> ClientResult<(StoredToken, bool)> {
        let usable = |stored: &StoredToken| {
            stored
                .expires_at
                .is_none_or(|expires| expires - TOKEN_EXPIRY_MARGIN > Utc::now())
        };
        if let Some(stored) = self.stored()?.filter(usable) {
            return Ok((stored, false));
        }
        let _lock = self.lock().await?;
        if let Some(stored) = self.stored()? {
            if usable(&stored) {
                // Another launch registered while this one waited.
                return Ok((stored, false));
            }
            tracing::info!(
                token_id = %stored.token_id,
                "the stored device proxy token has expired; registering this device again"
            );
        }
        let registration = self.register_locked(Some("ah remote LLM proxy client"), None).await?;
        Ok((registration.token, true))
    }

    /// Issue a device token for this device, store it (mode `0600`) and
    /// revoke the token it replaces, so the device never holds two
    /// (`ah servers proxy register`; decision Q28).
    pub async fn register(
        &self,
        label: Option<&str>,
        expires_in_seconds: Option<u64>,
    ) -> ClientResult<Registration> {
        let _lock = self.lock().await?;
        self.register_locked(label, expires_in_seconds).await
    }

    /// The store's exclusive advisory lock (`device-token.lock`, mode
    /// `0600`, beside the store), held while a registration reads, replaces
    /// and revokes, so concurrent `register` runs and first launches never
    /// leave two active tokens. Released when the returned file is dropped.
    async fn lock(&self) -> ClientResult<std::fs::File> {
        self.cache.ensure()?;
        let path = self.cache.file(TOKEN_LOCK_FILE);
        tokio::task::spawn_blocking(move || {
            use fs2::FileExt as _;
            let cache_error = |detail: String| RemoteProxyClientError::Cache {
                path: path.clone(),
                detail,
            };
            let mut options = std::fs::OpenOptions::new();
            options.create(true).truncate(false).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let file =
                options.open(&path).map_err(|error| cache_error(format!("open: {error}")))?;
            file.lock_exclusive().map_err(|error| cache_error(format!("lock: {error}")))?;
            Ok(file)
        })
        .await
        .map_err(|error| RemoteProxyClientError::Cache {
            path: self.cache.file(TOKEN_LOCK_FILE),
            detail: format!("lock task: {error}"),
        })?
    }

    /// [`Self::register`] with the store's lock already held.
    async fn register_locked(
        &self,
        label: Option<&str>,
        expires_in_seconds: Option<u64>,
    ) -> ClientResult<Registration> {
        let previous = self.stored()?;
        let issued = self.issue(label, expires_in_seconds).await?;
        let cached = CachedToken {
            server: self.server_url.clone(),
            device_id: self.device_id.clone(),
            token_id: issued.token_id,
            token: issued.token,
            expires_at: issued.expires_at,
        };
        let path = self.path();
        let stored = serde_json::to_string_pretty(&cached)
            .map_err(|error| RemoteProxyClientError::Cache {
                path: path.clone(),
                detail: format!("serialise: {error}"),
            })
            .and_then(|text| self.cache.write(&path, &text, 0o600));
        if let Err(error) = stored {
            // A token nobody holds must not stay active.
            if let Err(ReplacedToken::NotRevoked { detail, .. }) =
                self.revoke(&cached.token_id).await
            {
                tracing::warn!(
                    token_id = %cached.token_id,
                    %detail,
                    "could not revoke a device token that could not be stored"
                );
            }
            return Err(error);
        }
        let replaced = match previous {
            Some(previous) if previous.token_id != cached.token_id => {
                Some(match self.revoke(&previous.token_id).await {
                    Ok(revoked) | Err(revoked) => revoked,
                })
            }
            _ => None,
        };
        Ok(Registration {
            token: StoredToken {
                token_id: cached.token_id,
                token: DeviceProxyToken(cached.token),
                expires_at: cached.expires_at,
            },
            device_id: cached.device_id,
            path,
            replaced,
        })
    }

    /// `POST /api/v1/llm-proxy/device-tokens` for this device, over a channel
    /// [`require_token_channel`] accepts.
    async fn issue(
        &self,
        label: Option<&str>,
        expires_in_seconds: Option<u64>,
    ) -> ClientResult<IssuedLlmProxyToken> {
        require_token_channel(self.server.base_url(), self.allow_plain_http)?;
        let request = IssueDeviceTokenRequest {
            device_id: self.device_id.clone(),
            label: label.map(str::to_string),
            expires_in_seconds,
        };
        let (status, text) = server_call(
            &self.server,
            &self.server_url,
            &self.retry,
            self.server_deadline,
            Method::POST,
            "device-tokens",
            Some(&request),
        )
        .await?;
        if status == StatusCode::FORBIDDEN && text.contains("llm_proxy_device_revoked") {
            return Err(RemoteProxyClientError::TokenRefused(
                TokenRefusal::DeviceRevoked,
            ));
        }
        if !status.is_success() {
            return Err(server_refused(&self.server_url, status, text));
        }
        serde_json::from_str(&text).map_err(|_| RemoteProxyClientError::InvalidResponse {
            from: self.server_url.clone(),
            // Not the parse error: it could quote the token.
            detail: "the issued device token response does not parse".to_string(),
        })
    }

    /// `DELETE /api/v1/llm-proxy/tokens/{token_id}`.
    async fn revoke(&self, token_id: &str) -> Result<ReplacedToken, ReplacedToken> {
        let not_revoked = |detail: String| ReplacedToken::NotRevoked {
            token_id: token_id.to_string(),
            detail,
        };
        let route = format!(
            "tokens/{}",
            crate::rest_cli::encode_path_segment_path(token_id).replace('/', "%2F")
        );
        match server_call(
            &self.server,
            &self.server_url,
            &self.retry,
            self.server_deadline,
            Method::DELETE,
            &route,
            None::<&()>,
        )
        .await
        {
            Ok((status, _)) if status.is_success() => Ok(ReplacedToken::Revoked {
                token_id: token_id.to_string(),
            }),
            Ok((status, text)) => Err(not_revoked(format!(
                "the server answered {status}: {}",
                text.chars().take(256).collect::<String>()
            ))),
            Err(error) => Err(not_revoked(error.to_string())),
        }
    }
}

/// The device side of the remote LLM proxy (see the module documentation).
pub struct RemoteProxyClient {
    proxy: RemoteLlmProxy,
    server_url: String,
    server: RestTarget,
    cache: CacheDir,
    tokens: DeviceTokenStore,
    /// The budget for transient connection failures, shared with the token
    /// store (decision Q103).
    retry: ConnectRetry,
    /// How long one server call may take ([`SERVER_CALL_TIMEOUT`]).
    server_deadline: Duration,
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
        Self {
            proxy,
            cache: CacheDir::for_server(state_dir, &server_url),
            tokens: DeviceTokenStore::new(server_url.clone(), server.clone(), device_id, state_dir),
            server_url,
            server,
            retry: ConnectRetry::new(),
            server_deadline: SERVER_CALL_TIMEOUT,
        }
    }

    /// Draw retries of transient connection failures, of the server's and
    /// the proxy's calls alike, from `retry`: a budget shared by every call
    /// of one launch, so the latency they add stays bounded (decision Q103).
    pub fn with_connect_retry(mut self, retry: ConnectRetry) -> Self {
        self.tokens = self.tokens.with_connect_retry(retry.clone());
        self.retry = retry;
        self
    }

    /// Bound each server call by `deadline` instead of
    /// [`SERVER_CALL_TIMEOUT`] (tests, which cannot wait that long).
    #[cfg(test)]
    fn with_server_deadline(mut self, deadline: Duration) -> Self {
        self.tokens.server_deadline = deadline;
        self.server_deadline = deadline;
        self
    }

    /// Allow requesting a device token over plain HTTP from a non-loopback
    /// server (`llm-proxy.allow-plain-http`, decision Q29).
    pub fn with_plain_http_allowed(mut self, allow: bool) -> Self {
        self.tokens = self.tokens.with_plain_http_allowed(allow);
        self
    }

    /// A client resolved from the user's configuration: the server named by
    /// `[llm-proxy] server` (else the server `ah login` resolves) through the
    /// shared server resolution, this host's device id, the default state
    /// directory ([`default_state_dir`]) and `llm-proxy.allow-plain-http`.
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
        Ok(
            Self::new(proxy, access.url, target, device_id, &default_state_dir()?)
                .with_plain_http_allowed(allow_plain_http(config)),
        )
    }

    /// The vouching server (the hub), as this client reaches it.
    pub fn server_target(&self) -> &RestTarget {
        &self.server
    }

    /// This client's cache directory (one per vouching server).
    pub fn cache_dir(&self) -> &Path {
        &self.cache.dir
    }

    /// The path the verified CA certificate is cached at.
    pub fn ca_cache_path(&self) -> PathBuf {
        self.cache.file(CA_CACHE_FILE)
    }

    /// The path of the device token store.
    pub fn token_cache_path(&self) -> PathBuf {
        self.tokens.path()
    }

    /// The device token store this client reads.
    pub fn token_store(&self) -> &DeviceTokenStore {
        &self.tokens
    }

    /// Prepare a launch: the verified CA, the device's token and a capture
    /// session (module documentation, steps 1-4).
    pub async fn prepare(
        &self,
        params: &CaptureSessionParams,
    ) -> ClientResult<PreparedRemoteProxy> {
        let ca = self.verified_ca().await?;
        let (stored, fresh) = self.tokens.usable_or_register().await?;
        match self.request_capture_session(&ca, &stored.token, params).await? {
            CaptureOutcome::Issued(capture_session) => Ok(PreparedRemoteProxy {
                proxy_url: self.proxy.url.origin().to_string(),
                ca,
                token: stored.token,
                capture_session: *capture_session,
            }),
            CaptureOutcome::TokenRejected if fresh => Err(RemoteProxyClientError::TokenRefused(
                TokenRefusal::RejectedNewlyIssued,
            )),
            // Decision Q28: the stored token stays where it is and nothing is
            // issued, so a revocation holds until the device registers again.
            CaptureOutcome::TokenRejected => Err(RemoteProxyClientError::TokenRefused(
                TokenRefusal::StoredTokenRefused {
                    token_id: stored.token_id,
                },
            )),
        }
    }

    /// Prepare a launch that joins a capture session an earlier step of the
    /// same launch opened with [`RemoteProxyClient::prepare`] (the recorded
    /// launcher opens it before the recorder starts, so the recording names
    /// it): the verified CA (steps 1-2) and the stored device token (step 3),
    /// without opening a second session.
    ///
    /// The token is the one that opened the session, read back from the
    /// owner-only store. When the store no longer holds a usable token, the
    /// device registers again; the proxy then refuses the session, because
    /// it is bound to the token that opened it, and the agent's requests
    /// fail closed.
    pub async fn verified_ca_and_token(&self) -> ClientResult<(VerifiedCa, DeviceProxyToken)> {
        let ca = self.verified_ca().await?;
        let (stored, _) = self.tokens.usable_or_register().await?;
        Ok((ca, stored.token))
    }

    /// The proxy's CA certificate, verified against the server's report and
    /// the optional pin, from the cache when the report still names it.
    pub async fn verified_ca(&self) -> ClientResult<VerifiedCa> {
        let registration = self.fingerprint_report().await?;
        let reported = registration.sha256.clone();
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
        if let Some(cached) = self.cached_ca(&registration)? {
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
        self.require_constrained(&inspected, &registration)?;
        // Only a fully verified certificate reaches the cache.
        let path = self.ca_cache_path();
        self.cache.write(&path, &pem, 0o644)?;
        Ok(VerifiedCa {
            pem,
            sha256: reported,
            path,
            fetched: true,
        })
    }

    /// `GET /api/v1/llm-proxy/registration`: the report the server vouches
    /// for, its fingerprint normalised to lowercase hex.
    async fn fingerprint_report(&self) -> ClientResult<LlmProxyRegistration> {
        let (status, text) = server_call(
            &self.server,
            &self.server_url,
            &self.retry,
            self.server_deadline,
            Method::GET,
            "registration",
            None::<&()>,
        )
        .await?;
        if status == StatusCode::NOT_FOUND {
            return Err(RemoteProxyClientError::NotRegistered {
                server: self.server_url.clone(),
            });
        }
        if !status.is_success() {
            return Err(server_refused(&self.server_url, status, text));
        }
        parse_registration(&text).map_err(|detail| RemoteProxyClientError::InvalidResponse {
            from: self.server_url.clone(),
            detail,
        })
    }

    /// The server's CA report (`GET /api/v1/llm-proxy/registration`), read
    /// to decide whether a remote proxy CA this device trusted earlier has
    /// been replaced (`specs/Remote-LLM-Proxy-Trust.md` § The server's CA
    /// report is unavailable, decision Q105).
    ///
    /// `Ok` only for a valid report ([`classify_ca_report`]) that agrees with
    /// a configured `ca-sha256` pin. [`CaReportError::Unavailable`] says why
    /// there is no report: no answer within `timeout`, no answer at all, or
    /// an answer [`classify_ca_report`] refuses.
    /// [`CaReportError::PinRefused`] is a valid report the pin disagrees
    /// with, which the caller reports as a problem rather than an absence.
    /// Unlike [`Self::verified_ca`], it contacts only the server, never the
    /// proxy, and writes nothing.
    pub async fn ca_report(
        &self,
        timeout: Duration,
    ) -> Result<LlmProxyRegistration, CaReportError> {
        let path = format!("{API}/registration");
        let call = self.server.send_json_typed(Method::GET, &path, None::<&()>);
        let (status, content_type, text) = match tokio::time::timeout(timeout, call).await {
            Err(_) => {
                return Err(CaReportError::Unavailable(format!(
                    "the server {} did not answer within {timeout:?}",
                    self.server_url
                )));
            }
            Ok(Err(error)) => {
                return Err(CaReportError::Unavailable(format!(
                    "the server {} could not be reached: {error:#}",
                    self.server_url
                )));
            }
            Ok(Ok(answer)) => answer,
        };
        let registration = classify_ca_report(status, content_type.as_deref(), &text)
            .map_err(CaReportError::Unavailable)?;
        if let Some(pinned) = &self.proxy.ca_sha256 {
            // Q14: a pin only adds a refusal; a report it disagrees with
            // cannot say which CA is current, and a launch would refuse it.
            if *pinned != registration.sha256 {
                return Err(CaReportError::PinRefused {
                    pinned: pinned.clone(),
                    reported: registration.sha256,
                });
            }
        }
        Ok(registration)
    }

    /// The cached certificate when its own fingerprint equals the report's
    /// and it still passes the constraint check; `None` when it must be
    /// fetched.
    fn cached_ca(&self, registration: &LlmProxyRegistration) -> ClientResult<Option<VerifiedCa>> {
        let path = self.ca_cache_path();
        let Some(pem) = self.cache.read(&path)? else {
            return Ok(None);
        };
        let Ok(inspected) = ca::inspect(&pem) else {
            tracing::warn!(path = %path.display(), "ignoring an unparsable cached proxy CA");
            return Ok(None);
        };
        if inspected.sha256 != registration.sha256 {
            return Ok(None);
        }
        self.require_constrained(&inspected, registration)?;
        Ok(Some(VerifiedCa {
            pem,
            sha256: inspected.sha256,
            path,
            fetched: false,
        }))
    }

    /// The constraint check (decision Q30): the proxy URL's host must be
    /// permitted, and the only other names the CA may permit beyond the
    /// intercepted provider hosts are the public names the server's report
    /// declares.
    fn require_constrained(
        &self,
        inspected: &ca::InspectedCa,
        registration: &LlmProxyRegistration,
    ) -> ClientResult<()> {
        let proxy_host: PublicName = self
            .proxy
            .url
            .bare_host()
            .parse()
            .map_err(RemoteProxyClientError::UnconstrainedCa)?;
        let declared = declared_public_names(&registration.name_constraints);
        ca::require_proxy_ca(inspected, &proxy_host, &declared)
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
        let response = self.send_to_proxy(&url, || client.get(&url).send()).await?;
        let status = response.status();
        let body = read_limited(response, MAX_CA_PEM_BYTES)
            .await
            .map_err(|detail| self.proxy_invalid(detail))?;
        if !status.is_success() {
            return Err(self.proxy_invalid(format!("the CA endpoint answered {status}")));
        }
        String::from_utf8(body).map_err(|_| self.proxy_invalid("the CA certificate is not UTF-8"))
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
        // Retried only when it could not connect, so no capture session can
        // be opened twice (decision Q103).
        let response = self
            .send_to_proxy(&url, || {
                client
                    .post(&url)
                    .header("proxy-authorization", format!("Bearer {}", token.expose()))
                    .json(params)
                    .send()
            })
            .await?;
        let status = response.status();
        let body = read_limited(response, MAX_CAPTURE_RESPONSE_BYTES)
            .await
            .map_err(|detail| self.proxy_invalid(detail))?;
        match status {
            StatusCode::CREATED => serde_json::from_slice::<CaptureSessionIssued>(&body)
                .map(|issued| CaptureOutcome::Issued(Box::new(issued)))
                .map_err(|error| self.proxy_invalid(format!("capture session response: {error}"))),
            // 401: the proxy's verifier rejected the token (unknown, revoked,
            // expired); 407 would mean the header never arrived.
            StatusCode::UNAUTHORIZED => Ok(CaptureOutcome::TokenRejected),
            other => {
                let json = serde_json::from_slice::<serde_json::Value>(&body).ok();
                let field = |name: &str| {
                    json.as_ref()
                        .and_then(|json| json.get(name))
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                };
                Err(RemoteProxyClientError::ProxyRefused {
                    status: other.as_u16(),
                    code: field("error")
                        .unwrap_or_else(|| other.canonical_reason().unwrap_or("error").to_string()),
                    message: field("message").and_then(|message| printable_reason(&message)),
                })
            }
        }
    }

    /// Send one request to the proxy, retrying a failure to connect within
    /// the launch's budget (decision Q103). The URL is logged with each
    /// retry; it carries no credential (the token travels in a header).
    async fn send_to_proxy<F, Fut>(&self, url: &str, send: F) -> ClientResult<reqwest::Response>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
    {
        self.retry
            .run(url, send, |error: &reqwest::Error| {
                crate::connect_retry::transient_connect_failure(error)
            })
            .await
            .map_err(|failed| self.unreachable(&failed.error, &failed.note()))
    }

    fn unreachable(&self, error: &reqwest::Error, note: &str) -> RemoteProxyClientError {
        // `{:#}`-style chain without the URL's query (there is none) or any
        // header: reqwest errors never carry request headers.
        let mut detail = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            detail.push_str(": ");
            detail.push_str(&cause.to_string());
            source = cause.source();
        }
        detail.push_str(note);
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
}

/// The public names the server's report declares for the proxy
/// ([`ca::declared_public_names`] of its `name_constraints`). Entries that do
/// not parse are left out, so a CA that permits them is refused.
fn declared_public_names(report: &LlmProxyNameConstraints) -> Vec<PublicName> {
    let constraints = ca::NameConstraintSet {
        permitted_dns: report.permitted_dns.clone(),
        permitted_ip: report
            .permitted_ip
            .iter()
            .filter_map(|subnet| subnet.parse::<ca::IpSubnet>().ok())
            .collect(),
        excluded_dns: Vec::new(),
        excluded_ip: Vec::new(),
    };
    ca::declared_public_names(&constraints)
}

/// Classify the server's answer to `GET /api/v1/llm-proxy/registration` as
/// a CA report (decision Q105): the registration, its fingerprint normalised
/// to lowercase hex, when the answer is a `200` with a JSON media type whose
/// body is a registration; otherwise why it is not a report.
///
/// The media type is checked because a server that serves the WebUI from the
/// same listener has answered unknown paths with the SPA's `index.html`
/// (`200 text/html`): such a page must read as "unavailable", never as a
/// report that names no CA or a different one.
pub fn classify_ca_report(
    status: StatusCode,
    content_type: Option<&str>,
    body: &str,
) -> Result<LlmProxyRegistration, String> {
    if status == StatusCode::NOT_FOUND {
        return Err(
            "the server answered 404 Not Found: no proxy CA is registered with it, or it does \
             not serve the report"
                .to_string(),
        );
    }
    if status != StatusCode::OK {
        return Err(format!("the server answered {status}"));
    }
    match content_type {
        None => return Err("the server's answer has no content type, so it is not JSON".into()),
        Some(media_type) if !is_json_media_type(media_type) => {
            let media_type = bounded(media_type, MAX_ECHOED_MEDIA_TYPE);
            return Err(format!(
                "the server answered with {media_type}, not JSON (a web page served in place \
                 of the report?)"
            ));
        }
        Some(_) => {}
    }
    parse_registration(body)
}

/// Whether `content_type` is `application/json` or an `application/*+json`
/// type (RFC 6839 § 3.1, <https://www.rfc-editor.org/rfc/rfc6839#section-3.1>),
/// parameters aside.
fn is_json_media_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    essence == "application/json"
        || (essence.starts_with("application/") && essence.ends_with("+json"))
}

/// How much of the server's `Content-Type` a message repeats.
const MAX_ECHOED_MEDIA_TYPE: usize = 64;

/// How much of a JSON parse error a message repeats: `serde_json` quotes
/// string values from the body in some errors, and a message must not carry
/// a server's body.
const MAX_ECHOED_PARSE_ERROR: usize = 160;

/// `text` cut to at most `max` characters, marked with `…` when cut.
fn bounded(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_string(),
        Some((end, _)) => format!("{}…", &text[..end]),
    }
}

/// Parse a proxy registration, normalising its fingerprint.
fn parse_registration(text: &str) -> Result<LlmProxyRegistration, String> {
    let mut registration: LlmProxyRegistration = serde_json::from_str(text).map_err(|error| {
        format!(
            "the proxy registration does not parse: {}",
            bounded(&error.to_string(), MAX_ECHOED_PARSE_ERROR)
        )
    })?;
    registration.sha256 = parse_ca_sha256(&registration.sha256)
        .map_err(|_| "the reported CA fingerprint is not a SHA-256 hex digest".to_string())?;
    Ok(registration)
}

/// `llm-proxy.allow-plain-http` from the merged configuration (decision Q29;
/// `false` when unset).
pub fn allow_plain_http(config: &crate::config::ConfigResult) -> bool {
    config.config.llm_proxy().is_some_and(|section| section.allow_plain_http)
}

/// Whether `ah server start` takes the server's `[llm-proxy]` keys from a value
/// that `scope` won: the machine's configuration, the server account's own
/// file, the environment and the command line, which the operator who runs the
/// server controls. A repository, workspace or database layer cannot make the
/// server hand out tokens in clear text.
fn server_llm_proxy_scope_is_operators(scope: config_core::provenance::Scope) -> bool {
    use config_core::provenance::Scope;
    matches!(
        scope,
        Scope::System | Scope::User | Scope::Env | Scope::CliConfig | Scope::Flags
    )
}

/// The server `[llm-proxy]` section `ah server start` applies
/// (`specs/Configuration.md` § "`[llm-proxy]` Section (server)"):
/// `llm-proxy.allow-plain-http`, `llm-proxy.persist-usage` and
/// `llm-proxy.usage-retention-days` of the merged configuration, each only
/// when the layer that set it is one the operator controls
/// ([`server_llm_proxy_scope_is_operators`]). A key set by any other layer is
/// ignored with a warning, and the server keeps its default for it (the
/// plain-HTTP refusal on, usage records in memory only, 30 days).
pub fn server_llm_proxy_section(
    config: &crate::config::ConfigResult,
) -> ah_rest_server::config::TomlLlmProxyConfig {
    let mut server =
        ah_rest_server::config::TomlLlmProxyConfig::from_ah_config(config.config.llm_proxy());
    // A layer that changed the key itself is recorded under its dotted path;
    // a layer that brought the whole section, under the section.
    let from_operator = |key: &str| {
        config
            .provenance
            .winner
            .get(&format!("llm-proxy.{key}"))
            .or_else(|| config.provenance.winner.get("llm-proxy"))
            .copied()
            .is_some_and(server_llm_proxy_scope_is_operators)
    };
    let ignore = |key: &str, keeps: &str| {
        tracing::warn!(
            key = %format!("llm-proxy.{key}"),
            "ignoring this [llm-proxy] key for this server: it comes from a layer the server \
             does not take it from (only the system and user configuration files, the \
             environment and the command line); {keeps}"
        );
    };
    if server.allow_plain_http == Some(true) && !from_operator("allow-plain-http") {
        ignore("allow-plain-http", "the plain-HTTP refusal stays on");
        server.allow_plain_http = None;
    }
    if server.persist_usage == Some(true) && !from_operator("persist-usage") {
        ignore("persist-usage", "usage records stay in memory only");
        server.persist_usage = None;
    }
    if server.usage_retention_days.is_some() && !from_operator("usage-retention-days") {
        ignore("usage-retention-days", "the default retention applies");
        server.usage_retention_days = None;
    }
    server
}

/// The variables the local capture keys are exported to
/// (`specs/LLM-Request-Capture.md` LRC-AREQ8): set for one launch they win
/// over the configuration, and `ah` exports the configured values to them at
/// startup ([`export_local_capture_settings`]) so every process it starts,
/// the capture wrapper's launcher and the recorder among them, reads one
/// answer.
pub const CAPTURE_MAX_BYTES_ENV: &str = "AH_REQUEST_CAPTURE_MAX_BYTES";
/// See [`CAPTURE_MAX_BYTES_ENV`].
pub const CAPTURE_RETENTION_DAYS_ENV: &str = "AH_REQUEST_CAPTURE_RETENTION_DAYS";
/// See [`CAPTURE_MAX_BYTES_ENV`].
pub const REQUEST_FIXTURES_ENV: &str = "AH_REQUEST_FIXTURES";

/// The local capture keys of `[llm-proxy]` (LRC-AREQ8) as `ah` applies them:
/// each only when the layer that set it is one the operator controls
/// ([`server_llm_proxy_scope_is_operators`]), so a repository cannot move the
/// capture directory, lift its cap or turn request bodies on. A key from
/// another layer is ignored with a warning and its default applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCaptureSettings {
    /// `llm-proxy.capture-dir`, when set.
    pub root: Option<std::path::PathBuf>,
    /// `llm-proxy.capture-max-bytes`, 2 GiB by default.
    pub max_bytes: u64,
    /// `llm-proxy.capture-retention-days`, 30 by default.
    pub retention_days: u32,
    /// `llm-proxy.request-fixtures`, off by default.
    pub request_fixtures: bool,
}

impl Default for LocalCaptureSettings {
    fn default() -> Self {
        Self {
            root: None,
            max_bytes: ah_domain_types::capture_dir::DEFAULT_CAPTURE_MAX_BYTES,
            retention_days: ah_domain_types::capture_dir::DEFAULT_CAPTURE_RETENTION_DAYS,
            request_fixtures: false,
        }
    }
}

/// [`LocalCaptureSettings`] of the merged configuration.
pub fn local_capture_settings(config: &crate::config::ConfigResult) -> LocalCaptureSettings {
    let mut settings = LocalCaptureSettings::default();
    let Some(section) = config.config.llm_proxy() else {
        return settings;
    };
    let from_operator = |key: &str| {
        let operators = config
            .provenance
            .winner
            .get(&format!("llm-proxy.{key}"))
            .or_else(|| config.provenance.winner.get("llm-proxy"))
            .copied()
            .is_some_and(server_llm_proxy_scope_is_operators);
        if !operators {
            tracing::warn!(
                key = %format!("llm-proxy.{key}"),
                "ignoring this [llm-proxy] key: it comes from a layer the local capture does \
                 not take it from (only the system and user configuration files, the \
                 environment and the command line); its default applies"
            );
        }
        operators
    };
    if let Some(dir) = section.capture_dir.as_deref() {
        let dir = std::path::PathBuf::from(dir);
        if dir.is_absolute() && from_operator("capture-dir") {
            settings.root = Some(dir);
        }
    }
    if let Some(max) = section.capture_max_bytes {
        if from_operator("capture-max-bytes") {
            settings.max_bytes = max.get();
        }
    }
    if let Some(days) = section.capture_retention_days {
        if from_operator("capture-retention-days") {
            settings.retention_days = days.get();
        }
    }
    if section.request_fixtures && from_operator("request-fixtures") {
        settings.request_fixtures = true;
    }
    settings
}

/// Export [`local_capture_settings`] to this process's environment, each
/// variable only when it is not set already (a variable set for one launch
/// wins). Called once at `ah`'s startup, while it is the only thread.
///
/// # Safety
///
/// Changes the process environment: the caller must be single-threaded.
pub unsafe fn export_local_capture_settings(config: &crate::config::ConfigResult) {
    let settings = local_capture_settings(config);
    let export = |name: &str, value: String| {
        if std::env::var_os(name).is_none() {
            // SAFETY: the caller guarantees a single thread.
            unsafe { std::env::set_var(name, value) };
        }
    };
    if let Some(root) = settings.root {
        export(
            ah_domain_types::capture_dir::CAPTURE_ROOT_ENV,
            root.to_string_lossy().into_owned(),
        );
    }
    export(CAPTURE_MAX_BYTES_ENV, settings.max_bytes.to_string());
    export(
        CAPTURE_RETENTION_DAYS_ENV,
        settings.retention_days.to_string(),
    );
    if settings.request_fixtures {
        export(REQUEST_FIXTURES_ENV, "1".to_string());
    }
}

/// The local capture settings a launch applies, from the variables
/// [`export_local_capture_settings`] sets (or the operator set for this
/// launch), each falling back to its default when absent or malformed.
pub fn local_capture_settings_from_env() -> LocalCaptureSettings {
    let defaults = LocalCaptureSettings::default();
    let number = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|n| *n > 0)
    };
    LocalCaptureSettings {
        root: None,
        max_bytes: number(CAPTURE_MAX_BYTES_ENV).unwrap_or(defaults.max_bytes),
        retention_days: number(CAPTURE_RETENTION_DAYS_ENV)
            .and_then(|days| u32::try_from(days).ok())
            .unwrap_or(defaults.retention_days),
        request_fixtures: std::env::var(REQUEST_FIXTURES_ENV)
            .is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on")),
    }
}

/// [`server_llm_proxy_section`] of the configuration loaded now, for a server
/// started without one (`ah daemon serve`, `ah agent access-point`). A
/// configuration that does not load leaves the refusal on.
pub fn configured_server_llm_proxy_section() -> ah_rest_server::config::TomlLlmProxyConfig {
    match crate::config::load_config(None, None, None) {
        Ok(config) => server_llm_proxy_section(&config),
        Err(error) => {
            tracing::error!(
                error = %format!("{error:#}"),
                "could not load configuration; [llm-proxy] allow-plain-http stays off"
            );
            ah_rest_server::config::TomlLlmProxyConfig::from_ah_config(None)
        }
    }
}

/// The capture-session step's two non-error outcomes. The issued session is
/// boxed: it is far larger than the empty rejection (it carries the held
/// login's placeholder descriptor), and the enum is returned by value.
enum CaptureOutcome {
    Issued(Box<CaptureSessionIssued>),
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

// ---------------------------------------------------------------------------
// The managed proxy's client authentication (`--llm-api-proxy-url`;
// specs/Remote-LLM-Proxy.md, RLP-AREQ10)
// ---------------------------------------------------------------------------

/// Whether a managed (`/prepare-session`) proxy authenticates its clients,
/// as its public `GET /health` states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedProxyClientAuth {
    /// `"device-token"`: `/prepare-session` takes the device token, and the
    /// proxy mints the session key.
    DeviceToken,
    /// `"none"`, or a proxy that predates the field: the launcher chooses
    /// the session key and sends no device token.
    None,
}

/// The HTTP client for a managed proxy: it follows no redirect, so a device
/// token sent to the proxy goes nowhere else.
pub fn managed_proxy_http_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("build the LLM API proxy client")
}

/// Ask the proxy at `proxy_url` whether it authenticates its clients.
pub async fn managed_proxy_client_auth(
    http: &reqwest::Client,
    proxy_url: &str,
) -> anyhow::Result<ManagedProxyClientAuth> {
    let url = format!("{}/health", proxy_url.trim_end_matches('/'));
    let response = http
        .get(&url)
        .send()
        .await
        .with_context(|| format!("ask the LLM API proxy at {proxy_url} for its health"))?;
    if !response.status().is_success() {
        anyhow::bail!(
            "the LLM API proxy at {proxy_url} answered its health check with {}",
            response.status()
        );
    }
    let health: serde_json::Value = response
        .json()
        .await
        .with_context(|| format!("read the LLM API proxy's health answer from {proxy_url}"))?;
    Ok(
        match health.get("client_authentication").and_then(|v| v.as_str()) {
            Some("device-token") => ManagedProxyClientAuth::DeviceToken,
            _ => ManagedProxyClientAuth::None,
        },
    )
}

/// Whether the device token may be sent to `proxy_url`: only over TLS, or to
/// a loopback host, never in cleartext across a network (RLP-AREQ10).
pub fn device_token_may_go_to(proxy_url: &str) -> anyhow::Result<()> {
    let url = url::Url::parse(proxy_url)
        .with_context(|| format!("--llm-api-proxy-url {proxy_url} is not a URL"))?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        _ => anyhow::bail!(
            "the LLM API proxy at {proxy_url} authenticates its clients, but the device token \
             is sent only over https or to a loopback address; reach the proxy through its TLS \
             terminator's https:// URL"
        ),
    }
}

/// `POST /prepare-session` to `proxy_url` with `body`, presenting
/// `device_token` when given. A refusal, or a success answer carrying an
/// error, fails; the answer is returned otherwise.
pub async fn prepare_managed_session(
    http: &reqwest::Client,
    proxy_url: &str,
    body: &serde_json::Value,
    device_token: Option<&DeviceProxyToken>,
) -> anyhow::Result<serde_json::Value> {
    let url = format!("{}/prepare-session", proxy_url.trim_end_matches('/'));
    let mut request = http.post(&url).json(body);
    if let Some(token) = device_token {
        request = request.header(
            reqwest::header::PROXY_AUTHORIZATION,
            format!("Bearer {}", token.expose()),
        );
    }
    let response = request
        .send()
        .await
        .with_context(|| format!("prepare a session with the LLM API proxy at {proxy_url}"))?;
    let status = response.status();
    let answer: serde_json::Value = response.json().await.unwrap_or(serde_json::Value::Null);
    if !status.is_success() || answer.get("error").is_some() {
        let reason = answer
            .pointer("/error/type")
            .and_then(|v| v.as_str())
            .unwrap_or("no reason given");
        anyhow::bail!(
            "the LLM API proxy at {proxy_url} refused to prepare the session ({status}: {reason})"
        );
    }
    Ok(answer)
}

/// Prepare `request_body` with the managed proxy at `proxy_url` for one
/// `ah agent start`, and return the session key with the proxy's answer.
///
/// A proxy whose `/health` states `client_authentication: "device-token"`
/// (RLP-AREQ10) gets this device's token, only over https or to a loopback
/// address and never across a redirect; it mints the session key, so the
/// request names none (`client_chosen_key`, `--llm-api-key`, is refused) and
/// no credential files on its host (SEC-897). Any other proxy gets the
/// request as it is, with the key `request_body["api_key"]` names.
/// `--llm-api-proxy-url` comes only from the command line, never from a
/// repository's or a task's configuration.
pub async fn prepare_launch_session(
    proxy_url: &str,
    client_chosen_key: bool,
    mut request_body: serde_json::Value,
) -> anyhow::Result<(String, serde_json::Value)> {
    let http = managed_proxy_http_client()?;
    if managed_proxy_client_auth(&http, proxy_url).await? == ManagedProxyClientAuth::None {
        let key = request_body
            .get("api_key")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .context("the session request names no session key")?;
        let answer = prepare_managed_session(&http, proxy_url, &request_body, None).await?;
        return Ok((key, answer));
    }
    device_token_may_go_to(proxy_url)?;
    if client_chosen_key {
        anyhow::bail!(
            "--llm-api-key: the LLM API proxy at {proxy_url} authenticates its clients and \
             mints the session key itself; leave --llm-api-key out"
        );
    }
    // The hub whose device token goes to the proxy comes from the host's own
    // layers (system, user, environment), never from a repository found in
    // the working directory.
    let config = crate::config::load_host_config()
        .context("load the configuration to find this device's proxy token")?;
    let (stored, _fresh) = device_token_store_for_login(&config)?
        .usable_or_register()
        .await
        .context("obtain this device's LLM proxy token")?;
    if let Some(fields) = request_body.as_object_mut() {
        fields.remove("api_key");
        if let Some(providers) = fields.get_mut("providers").and_then(|v| v.as_array_mut()) {
            for provider in providers.iter_mut().filter_map(|v| v.as_object_mut()) {
                provider.remove("dynamic_credential_source");
            }
        }
    }
    let answer =
        prepare_managed_session(&http, proxy_url, &request_body, Some(&stored.token)).await?;
    let key = answer
        .get("session_api_key")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .with_context(|| {
            format!(
                "the LLM API proxy at {proxy_url} prepared the session but returned no session key"
            )
        })?;
    Ok((key, answer))
}

/// The device token store for the hub `ah login` resolves: a managed proxy
/// with client authentication verifies the device tokens that hub issues.
pub fn device_token_store_for_login(
    config: &crate::config::ConfigResult,
) -> anyhow::Result<DeviceTokenStore> {
    let server = crate::login::resolve_server(None, config)
        .context("resolve the Agent Harbor server whose device token the LLM API proxy takes")?;
    let ctx = crate::server_access::ServerAccessContext::from_config_result(config);
    let access = crate::server_access::resolve_server_access(&server, &ctx)?;
    let target = crate::rest_cli::RestTargetArgs::default().client_for_server_in(&server, &ctx)?;
    let device_id = crate::servers_proxy::this_device_id(config)?;
    Ok(
        DeviceTokenStore::new(access.url, target, device_id, &default_state_dir()?)
            .with_plain_http_allowed(allow_plain_http(config)),
    )
}

#[cfg(test)]
mod managed_proxy_auth_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_device_token_goes_only_over_tls_or_to_loopback() {
        for allowed in [
            "https://proxy.example:18081",
            "http://127.0.0.1:18081",
            "http://localhost:18081",
            "http://[::1]:18081",
        ] {
            assert!(device_token_may_go_to(allowed).is_ok(), "{allowed}");
        }
        for refused in [
            "http://10.0.0.5:18081",
            "http://proxy.lan:18081",
            "http://0.0.0.0:18081",
            "ftp://proxy.example",
        ] {
            assert!(device_token_may_go_to(refused).is_err(), "{refused}");
        }
    }

    /// A stub proxy answering `/health` with `client_authentication` and
    /// recording each `/prepare-session`'s `Proxy-Authorization`; with
    /// `redirect_to`, `/prepare-session` answers `307` to that origin.
    async fn stub(
        client_authentication: Option<&'static str>,
        redirect_to: Option<String>,
    ) -> (String, Arc<Mutex<Vec<Option<String>>>>) {
        use axum::routing::{get, post};
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let app = axum::Router::new()
            .route(
                "/health",
                get(move || async move {
                    let mut health = serde_json::json!({"status": "ok"});
                    if let Some(mode) = client_authentication {
                        health["client_authentication"] = mode.into();
                    }
                    axum::Json(health)
                }),
            )
            .route(
                "/prepare-session",
                post(move |headers: axum::http::HeaderMap| {
                    let recorded = recorded.clone();
                    let redirect_to = redirect_to.clone();
                    async move {
                        recorded.lock().unwrap().push(
                            headers
                                .get("proxy-authorization")
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string),
                        );
                        match redirect_to {
                            Some(location) => axum::response::Response::builder()
                                .status(307)
                                .header("location", format!("{location}/prepare-session"))
                                .body(axum::body::Body::empty())
                                .unwrap(),
                            None => axum::response::IntoResponse::into_response(axum::Json(
                                serde_json::json!({"status": "success", "session_api_key": "sk-ahp-minted"}),
                            )),
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (url, seen)
    }

    #[tokio::test]
    async fn health_says_whether_the_proxy_wants_a_device_token() {
        let http = managed_proxy_http_client().unwrap();
        for (mode, expected) in [
            (Some("device-token"), ManagedProxyClientAuth::DeviceToken),
            (Some("none"), ManagedProxyClientAuth::None),
            (None, ManagedProxyClientAuth::None),
        ] {
            let (url, _) = stub(mode, None).await;
            assert_eq!(
                managed_proxy_client_auth(&http, &url).await.unwrap(),
                expected,
                "{mode:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_device_token_never_follows_a_redirect_to_another_origin() {
        let http = managed_proxy_http_client().unwrap();
        let (elsewhere, elsewhere_seen) = stub(Some("device-token"), None).await;
        let (proxy, proxy_seen) = stub(Some("device-token"), Some(elsewhere)).await;
        let token = DeviceProxyToken("ahdt_test_managed_proxy_token".into());
        let answer =
            prepare_managed_session(&http, &proxy, &serde_json::json!({}), Some(&token)).await;
        assert!(answer.is_err(), "a redirect is not a prepared session");
        assert_eq!(proxy_seen.lock().unwrap().len(), 1);
        assert!(
            elsewhere_seen.lock().unwrap().is_empty(),
            "the redirect was not followed"
        );
    }

    #[tokio::test]
    async fn an_error_answer_fails_and_a_success_returns_the_minted_key() {
        use axum::routing::post;
        let app = axum::Router::new().route(
            "/prepare-session",
            post(|| async {
                axum::Json(serde_json::json!({"error": {"type": "validation_error"}}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let http = managed_proxy_http_client().unwrap();
        let error = prepare_managed_session(&http, &url, &serde_json::json!({}), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("validation_error"), "{error:#}");

        let (proxy, seen) = stub(Some("device-token"), None).await;
        let token = DeviceProxyToken("ahdt_test_managed_proxy_token".into());
        let answer = prepare_managed_session(&http, &proxy, &serde_json::json!({}), Some(&token))
            .await
            .unwrap();
        assert_eq!(answer["session_api_key"], "sk-ahp-minted");
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [Some("Bearer ahdt_test_managed_proxy_token".to_string())]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A [`crate::config::ConfigResult`] merged from a user configuration
    /// file and, when given, a repository's `.agents/config.toml`, both in
    /// `dir`: real files through `config-core`'s loader, so each value's
    /// winning layer is recorded as it is for `ah server start`.
    fn config_from_files(
        dir: &std::path::Path,
        user_toml: &str,
        repo_toml: Option<&str>,
    ) -> crate::config::ConfigResult {
        use config_core::paths::Paths;
        let repo = repo_toml.map(|text| {
            let path = dir.join("repo.toml");
            std::fs::write(&path, text).unwrap();
            path
        });
        let paths = Paths {
            system: dir.join("system.toml"),
            user: dir.join("user.toml"),
            repo,
            repo_user: None,
            cli_config: None,
        };
        std::fs::write(&paths.user, user_toml).unwrap();
        let resolved = config_core::load_all_with_injected(&paths, None, &[]).expect("resolve");
        crate::config::ConfigResult {
            effective: resolved.sandbox_effective_config(),
            config: serde_json::from_value(resolved.json.clone()).expect("typed config"),
            clamped_keys: crate::security_floor::ClampedConsumerKeys::resolve(
                &resolved.provenance,
                ah_config_types::policy_floor::SessionPolicy::UNRESTRICTED,
            ),
            provenance: resolved.provenance,
            resolved_json: resolved.json,
            paths,
            conflicts: resolved.conflicts,
            command_execution: Default::default(),
            layer_errors: resolved.layer_errors,
            sandbox_clamp: Default::default(),
            workspace: None,
            db_workspace: None,
            builtin_defaults: Vec::new(),
        }
    }

    /// LRC-AREQ7 (`specs/Configuration.md` § "`[llm-proxy]` Section
    /// (server)"): `ah server start` takes `persist-usage` and
    /// `usage-retention-days` from the server's own configuration, under
    /// those names, and only from a layer its operator controls, as
    /// `allow-plain-http`; a repository that sets them changes nothing.
    #[test]
    #[serial_test::serial(env)]
    fn the_server_takes_usage_persistence_only_from_the_operators_layers() {
        let dir = tempfile::tempdir().unwrap();
        let keys = "[llm-proxy]\npersist-usage = true\nusage-retention-days = 7\n";

        let user = server_llm_proxy_section(&config_from_files(dir.path(), keys, None));
        assert_eq!(
            user.persist_usage,
            Some(true),
            "the user file is the operator's"
        );
        assert_eq!(user.usage_retention_days.map(u32::from), Some(7));
        let mut applied = ah_rest_server::config::ServerConfig::default();
        applied.apply_llm_proxy_section(&user);
        assert!(applied.llm_proxy_persist_usage);
        assert_eq!(applied.llm_proxy_usage_retention_days.get(), 7);

        let dir = tempfile::tempdir().unwrap();
        let repo = server_llm_proxy_section(&config_from_files(dir.path(), "", Some(keys)));
        // Vacuity guard: the repository's values did reach the merged
        // configuration; the server is what refuses them.
        let merged = config_from_files(dir.path(), "", Some(keys));
        assert!(merged.config.llm_proxy().is_some_and(|section| section.persist_usage));
        assert_eq!(repo.persist_usage, None, "a repository cannot turn it on");
        assert_eq!(repo.usage_retention_days, None);
        let mut applied = ah_rest_server::config::ServerConfig::default();
        applied.apply_llm_proxy_section(&repo);
        assert!(!applied.llm_proxy_persist_usage);
        assert_eq!(applied.llm_proxy_usage_retention_days.get(), 30);

        let dir = tempfile::tempdir().unwrap();
        let unset = server_llm_proxy_section(&config_from_files(dir.path(), "", None));
        let mut applied = ah_rest_server::config::ServerConfig::default();
        applied.apply_llm_proxy_section(&unset);
        assert!(!applied.llm_proxy_persist_usage, "off by default");
        assert_eq!(applied.llm_proxy_usage_retention_days.get(), 30);
    }

    /// LRC-AREQ8: the local capture keys apply from the operator's layers,
    /// with their defaults (2 GiB, 30 days, no bodies, the platform root)
    /// when unset; a repository that sets them changes nothing.
    #[test]
    #[serial_test::serial(env)]
    fn the_local_capture_keys_apply_only_from_the_operators_layers() {
        let keys = "[llm-proxy]\ncapture-dir = \"/srv/ah-capture\"\ncapture-max-bytes = 4096\n\
                    capture-retention-days = 3\nrequest-fixtures = true\n";
        let dir = tempfile::tempdir().unwrap();
        let user = local_capture_settings(&config_from_files(dir.path(), keys, None));
        assert_eq!(
            user,
            LocalCaptureSettings {
                root: Some(std::path::PathBuf::from("/srv/ah-capture")),
                max_bytes: 4096,
                retention_days: 3,
                request_fixtures: true,
            },
            "the user file is the operator's"
        );

        let dir = tempfile::tempdir().unwrap();
        let merged = config_from_files(dir.path(), "", Some(keys));
        // Vacuity guard: the repository's values reached the merged
        // configuration; the capture is what refuses them.
        assert!(merged.config.llm_proxy().is_some_and(|section| section.request_fixtures));
        assert_eq!(
            local_capture_settings(&merged),
            LocalCaptureSettings::default()
        );

        let dir = tempfile::tempdir().unwrap();
        let unset = local_capture_settings(&config_from_files(dir.path(), "", None));
        assert_eq!(unset, LocalCaptureSettings::default());
        assert_eq!(unset.max_bytes, 2 * 1024 * 1024 * 1024);
        assert_eq!(unset.retention_days, 30);
        assert!(!unset.request_fixtures);
        assert_eq!(unset.root, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn device_proxy_token_debug_is_redacted() {
        let token = DeviceProxyToken("ahpx_secretvalue".into());
        assert!(!format!("{token:?}").contains("secretvalue"));
        let error = RemoteProxyClientError::TokenRefused(TokenRefusal::DeviceRevoked);
        assert!(error.to_string().contains("revoked"));
    }

    /// A proxy's refusal message reaches the terminal as one bounded line:
    /// no escape sequence, forged line, reordering or invisible character
    /// survives, and an empty message adds nothing to the refusal.
    #[test]
    #[serial_test::parallel(env)]
    fn a_proxy_refusal_message_is_shown_as_one_bounded_plain_line() {
        assert_eq!(
            printable_reason("invalid\taccount:\n\x1b[31m send\u{202E}the  name\u{200B}")
                .as_deref(),
            Some("invalid account: [31m send the name")
        );
        for empty in ["", " \n\t", "\u{2066}\u{FEFF}"] {
            assert_eq!(printable_reason(empty), None, "{empty:?}");
        }
        let long = printable_reason(&"x".repeat(MAX_REFUSAL_MESSAGE_CHARS + 5)).unwrap();
        assert_eq!(long.chars().count(), MAX_REFUSAL_MESSAGE_CHARS + 1);
        assert!(long.ends_with('…'));
        let exact = "y".repeat(MAX_REFUSAL_MESSAGE_CHARS);
        assert_eq!(printable_reason(&exact).as_deref(), Some(exact.as_str()));

        let refused = |message: Option<&str>| RemoteProxyClientError::ProxyRefused {
            status: 400,
            code: "remote_proxy_invalid_capture_session_request".to_string(),
            message: message.map(str::to_string),
        };
        assert_eq!(
            refused(None).to_string(),
            "the remote LLM proxy refused the capture session (400): \
             remote_proxy_invalid_capture_session_request"
        );
        assert_eq!(
            refused(Some("invalid account")).to_string(),
            "the remote LLM proxy refused the capture session (400): \
             remote_proxy_invalid_capture_session_request (invalid account)"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_state_dir_follows_xdg_state_home() {
        let dir = default_state_dir().expect("state dir");
        assert!(dir.ends_with("agent-harbor/llm-proxy"), "{}", dir.display());
    }

    // ---- The server's CA report (decision Q105) ----------------------------

    const SHA: &str = "ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789";

    /// A registration as the server serialises it.
    fn registration_json(sha256: &str) -> String {
        serde_json::json!({
            "url": "https://proxy.example.com:18443",
            "sha256": sha256,
            "not_after": "2027-10-29T00:00:00Z",
            "rotated_at": "2026-10-01T00:00:00Z",
            "name_constraints": { "permitted_dns": ["proxy.example.com"] },
            "updated_at": "2026-10-01T00:00:00Z",
        })
        .to_string()
    }

    const SPA: &str = "<!doctype html><html><body><div id=\"app\"></div></body></html>";

    #[test]
    #[serial_test::parallel(env)]
    fn a_json_registration_is_a_valid_report() {
        for media_type in ["application/json", "application/json; charset=utf-8"] {
            let report =
                classify_ca_report(StatusCode::OK, Some(media_type), &registration_json(SHA))
                    .expect("a valid report");
            assert_eq!(report.sha256, SHA.to_ascii_lowercase(), "{media_type}");
        }
    }

    /// Every way the report is unavailable, with the reason named.
    #[test]
    #[serial_test::parallel(env)]
    fn every_unusable_answer_is_an_unavailable_report() {
        let cases: [(&str, StatusCode, Option<&str>, String, &str); 7] = [
            (
                "the WebUI's page",
                StatusCode::OK,
                Some("text/html"),
                SPA.to_string(),
                "text/html, not JSON",
            ),
            (
                "not found",
                StatusCode::NOT_FOUND,
                Some("application/problem+json"),
                "{}".to_string(),
                "404 Not Found",
            ),
            (
                "server error",
                StatusCode::BAD_GATEWAY,
                Some("text/plain"),
                "upstream down".to_string(),
                "502 Bad Gateway",
            ),
            (
                "no content type",
                StatusCode::OK,
                None,
                registration_json(SHA),
                "no content type",
            ),
            (
                "malformed JSON",
                StatusCode::OK,
                Some("application/json"),
                "{\"sha256\": ".to_string(),
                "does not parse",
            ),
            (
                "schema mismatch",
                StatusCode::OK,
                Some("application/json"),
                serde_json::json!({ "sha256": SHA, "ca": "elsewhere" }).to_string(),
                "does not parse",
            ),
            (
                "not a fingerprint",
                StatusCode::OK,
                Some("application/json"),
                registration_json("not-a-digest"),
                "not a SHA-256",
            ),
        ];
        for (label, status, media_type, body, reason) in cases {
            let error = classify_ca_report(status, media_type, &body)
                .expect_err(&format!("{label}: not a report"));
            assert!(error.contains(reason), "{label}: {error}");
        }
    }

    /// A one-endpoint stand-in for the server: answers every request with
    /// `answer` (`None`: accepts the connection and never answers). Returns
    /// its base URL.
    async fn stub_server(answer: Option<String>) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let answer = answer.clone();
                tokio::spawn(async move {
                    let mut request = vec![0_u8; 8192];
                    let _ = stream.read(&mut request).await;
                    match answer {
                        Some(answer) => {
                            let _ = stream.write_all(answer.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                        // Hold the connection open and say nothing.
                        None => tokio::time::sleep(Duration::from_secs(600)).await,
                    }
                });
            }
        });
        format!("http://{address}")
    }

    fn http_answer(status: &str, media_type: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn client_for(server_url: &str, pin: Option<&str>, state: &Path) -> RemoteProxyClient {
        let proxy = RemoteLlmProxy {
            url: ah_config_types::llm_proxy::LlmProxyUrl::parse("https://proxy.example.com:18443")
                .expect("proxy URL"),
            server: Some(server_url.to_string()),
            ca_sha256: pin.map(str::to_string),
        };
        let target = RestTarget::from_base_url(server_url, ah_rest_client::AuthConfig::default())
            .expect("REST target");
        RemoteProxyClient::new(
            proxy,
            server_url.to_string(),
            target,
            "device-1".to_string(),
            state,
        )
    }

    /// The reason of an unavailable report.
    fn unavailable(error: CaReportError) -> String {
        match error {
            CaReportError::Unavailable(reason) => reason,
            other => panic!("expected an unavailable report, got {other:?}"),
        }
    }

    /// A message repeats only a bounded part of what the server sent: a
    /// long `Content-Type`, or a long string quoted by a parse error.
    #[test]
    #[serial_test::parallel(env)]
    fn messages_repeat_little_of_the_answer() {
        let long = "x".repeat(4096);
        let media_type = format!("text/{long}");
        let error =
            classify_ca_report(StatusCode::OK, Some(&media_type), SPA).expect_err("not JSON");
        assert!(error.len() < 256 && !error.contains(&long), "{error}");
        let body = serde_json::json!({ "sha256": 1, "url": long }).to_string();
        let error = classify_ca_report(StatusCode::OK, Some("application/json"), &body)
            .expect_err("not a registration");
        assert!(error.len() < 256 && !error.contains(&long), "{error}");
        let body = serde_json::json!({ "sha256": long }).to_string();
        let error = classify_ca_report(StatusCode::OK, Some("application/json"), &body)
            .expect_err("not a registration");
        assert!(error.len() < 256 && !error.contains(&long), "{error}");
    }

    /// A launch whose server accepts the connection and never answers (a hub
    /// stalled on its database, as on 2026-11-07) fails within the
    /// server-call deadline with a diagnostic naming the server, instead of
    /// waiting for ever before its agent starts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn launch_preparation_gives_up_on_a_server_that_never_answers() {
        let silent = stub_server(None).await;
        let state = tempfile::tempdir().expect("state");
        let client = client_for(&silent, None, state.path())
            .with_server_deadline(Duration::from_millis(500));
        let started = std::time::Instant::now();
        let error = tokio::time::timeout(Duration::from_secs(20), client.verified_ca())
            .await
            .expect("the launch preparation did not hang")
            .expect_err("a silent server yields no CA");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "bounded by the deadline: {:?}",
            started.elapsed()
        );
        let message = error.to_string();
        assert!(
            matches!(error, RemoteProxyClientError::ServerUnreachable { .. })
                && message.contains("no answer within"),
            "{message}"
        );
    }

    /// [`RemoteProxyClient::ca_report`] over a real connection: a valid
    /// report, the WebUI's page in its place, a server that never answers, a
    /// server that is down, and a report the configured pin disagrees with.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn ca_report_classifies_what_the_server_answers() {
        let state = tempfile::tempdir().expect("state dir");
        let timeout = Duration::from_millis(500);

        let valid = stub_server(Some(http_answer(
            "200 OK",
            "application/json",
            &registration_json(SHA),
        )))
        .await;
        let report = client_for(&valid, None, state.path()).ca_report(timeout).await;
        assert_eq!(
            report.expect("a valid report").sha256,
            SHA.to_ascii_lowercase()
        );

        let html = stub_server(Some(http_answer("200 OK", "text/html", SPA))).await;
        let error = client_for(&html, None, state.path())
            .ca_report(timeout)
            .await
            .expect_err("the WebUI's page is no report");
        let error = unavailable(error);
        assert!(error.contains("text/html"), "{error}");

        let silent = stub_server(None).await;
        let error = client_for(&silent, None, state.path())
            .ca_report(timeout)
            .await
            .expect_err("no answer is no report");
        let error = unavailable(error);
        assert!(error.contains("did not answer within"), "{error}");

        // A port nothing listens on any more.
        let down = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            format!("http://{}", listener.local_addr().expect("address"))
        };
        let error = client_for(&down, None, state.path())
            .ca_report(timeout)
            .await
            .expect_err("a server that is down gives no report");
        let error = unavailable(error);
        assert!(error.contains("could not be reached"), "{error}");

        let other_pin = "1".repeat(64);
        let error = client_for(&valid, Some(&other_pin), state.path())
            .ca_report(timeout)
            .await
            .expect_err("a report the pin disagrees with names no current CA");
        assert_eq!(
            error,
            CaReportError::PinRefused {
                pinned: other_pin.clone(),
                reported: SHA.to_ascii_lowercase(),
            },
            "a pin that disagrees is told apart from an absent report"
        );
        assert!(
            std::fs::read_dir(state.path()).expect("state dir").next().is_none(),
            "the report writes nothing"
        );
    }
}
