// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client authentication of the forwarding proxy (`llm-api-proxy proxy`;
//! `specs/Remote-LLM-Proxy.md` § "Client authentication of the forwarding
//! proxy").
//!
//! The forwarding proxy spends its provider key (`--api-key`, the provider's
//! environment variable) and its local inference backends (`--backends`) for
//! whoever it serves. `--client-auth <MODE>` ([`ClientAuthConfig`]) says who
//! that may be:
//!
//! - not given: nobody is asked, and the proxy may listen on a loopback
//!   address only ([`validate_listener`] refuses any other at start);
//! - `token-file:<PATH>` / `token-hashes:<PATH>`: a client token, read the
//!   way the admin surface reads its own ([`crate::admin`]) into a table of
//!   its own, opens the client routes ([`require_client_credential`]);
//! - `none`: nobody is asked, on any address; only when an operator asks for
//!   it by name, with a warning on a non-loopback one ([`warn_if_exposed`]).
//!
//! # Where a client presents its token
//!
//! `Proxy-Authorization: Bearer <token>` (RFC 9110 §11.7.2, the credential
//! meant for the proxy itself), or, for a base-URL client that can only set
//! its API key, `Authorization: Bearer <token>` or `x-api-key: <token>`.
//! When `Proxy-Authorization` is present it alone decides, so an agent's own
//! key in `Authorization` beside it is not mistaken for a failed attempt.
//! The header that carried the token is removed before the request reaches a
//! handler, and `Proxy-Authorization` always is, so the client token reaches
//! neither a provider nor a backend.
//!
//! A request without a client token is still admitted when the session key
//! the proxy would route it by (`LlmApiProxy::session_api_key`) names a
//! session `/prepare-session` prepared. That route itself needs a client
//! token, so only an authenticated client can create such a key; it is not a
//! client token and never opens `/prepare-session` or `/end-session`.
//!
//! Tokens are compared by SHA-256 digest in constant time and never logged;
//! a refusal is logged as `llm_proxy_request_refused` with the first 8 hex
//! characters of the presented credential's digest
//! ([`crate::log_events::log_request_refused`]).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::admin::{TokenTable, TokenTableError, is_token_shaped, sha256_hex};
use crate::log_events::RefusedClient;
use crate::proxy_admin::SharedProxy;

/// Realm of the client challenge (distinct from the admin realm,
/// [`crate::admin::ADMIN_REALM`]).
pub const CLIENT_REALM: &str = "agent-harbor-llm-proxy";
/// Error code: no client credential was presented.
pub const CLIENT_AUTH_REQUIRED: &str = "client_auth_required";
/// Error code: the presented credential is malformed, or is neither a client
/// token nor a prepared session's key.
pub const CLIENT_TOKEN_INVALID: &str = "client_token_invalid";

/// The routes that manage sessions: they need a client token, never a
/// prepared session's key.
const SESSION_MANAGEMENT_PATHS: [&str; 2] = ["/prepare-session", "/end-session"];

/// `--client-auth <MODE>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientAuthConfig {
    /// No authentication, asked for by name.
    None,
    /// One bearer token read from an owner-only (`0600`) file.
    TokenFile {
        /// The file.
        path: PathBuf,
    },
    /// `<sha256-hex> <label>` lines.
    TokenHashes {
        /// The file.
        path: PathBuf,
    },
}

impl FromStr for ClientAuthConfig {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        if input == "none" {
            return Ok(Self::None);
        }
        let path = |prefix: &str| {
            input.strip_prefix(prefix).filter(|path| !path.is_empty()).map(PathBuf::from)
        };
        if let Some(path) = path("token-file:") {
            return Ok(Self::TokenFile { path });
        }
        if let Some(path) = path("token-hashes:") {
            return Ok(Self::TokenHashes { path });
        }
        Err("expected token-file:<PATH>, token-hashes:<PATH> or none".to_string())
    }
}

impl ClientAuthConfig {
    /// The mode's name, for logs.
    pub fn mode_name(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::TokenFile { .. } => "token-file",
            Self::TokenHashes { .. } => "token-hashes",
        }
    }

    /// Read the file the mode names. A file that does not load is a start
    /// failure, never an open proxy.
    pub fn load(&self) -> Result<ClientAuth, TokenTableError> {
        const WHAT: &str = "client";
        let tokens = match self {
            Self::None => return Ok(ClientAuth::open()),
            Self::TokenFile { path } => TokenTable::read_token_file(path, WHAT)?,
            Self::TokenHashes { path } => TokenTable::read_token_hashes(path, WHAT)?,
        };
        if tokens.is_empty() {
            tracing::warn!(
                "the client token hashes file lists no token; every client request without a \
                 prepared session will be refused"
            );
        }
        Ok(ClientAuth {
            tokens: Some(tokens),
        })
    }
}

/// The loaded client authentication of one proxy process.
#[derive(Debug, Clone, Default)]
pub struct ClientAuth {
    /// `None`: every client is served.
    tokens: Option<TokenTable>,
}

/// How [`ClientAuth::authenticate`] decided a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientDecision {
    /// No authentication is configured.
    Open,
    /// A client token was presented; `strip` names the headers that carried
    /// it, to remove before the request goes further.
    Granted {
        /// The token's label (never a secret).
        label: String,
        /// The headers to remove.
        strip: Vec<HeaderName>,
    },
    /// No client token. `rescuable` is whether a prepared session's key may
    /// still admit the request (not when `Proxy-Authorization` decided).
    Refused {
        /// [`CLIENT_AUTH_REQUIRED`] or [`CLIENT_TOKEN_INVALID`].
        code: &'static str,
        /// A secret-free explanation for the client.
        message: &'static str,
        /// The full SHA-256 hex of the presented credential, for the log.
        credential_sha256: Option<String>,
        /// Whether a prepared session's key may still admit the request.
        rescuable: bool,
    },
}

impl ClientAuth {
    /// No authentication (no `--client-auth`, or `--client-auth none`).
    pub fn open() -> Self {
        Self { tokens: None }
    }

    /// Client tokens whose SHA-256 digests (lowercase hex) map to labels.
    pub fn from_digests<I, D, L>(entries: I) -> Self
    where
        I: IntoIterator<Item = (D, L)>,
        D: Into<String>,
        L: Into<String>,
    {
        Self {
            tokens: Some(TokenTable::from_digests(entries)),
        }
    }

    /// Whether a client must present a credential.
    pub fn is_required(&self) -> bool {
        self.tokens.is_some()
    }

    /// Decide a request from its headers (the prepared-session rescue is
    /// [`require_client_credential`]'s, which can consult the proxy).
    pub fn authenticate(&self, headers: &HeaderMap) -> ClientDecision {
        let Some(tokens) = &self.tokens else {
            return ClientDecision::Open;
        };
        let refused =
            |code, message, credential: Option<&str>, rescuable| ClientDecision::Refused {
                code,
                message,
                credential_sha256: credential.map(sha256_hex),
                rescuable,
            };

        // Proxy-Authorization is the credential addressed to the proxy: when
        // present it alone decides.
        let mut proxy_credentials = headers.get_all(header::PROXY_AUTHORIZATION).iter();
        if let Some(value) = proxy_credentials.next() {
            if proxy_credentials.next().is_some() {
                return refused(
                    CLIENT_TOKEN_INVALID,
                    "more than one Proxy-Authorization header",
                    None,
                    false,
                );
            }
            let Some(token) = value.to_str().ok().and_then(bearer_token) else {
                return refused(
                    CLIENT_TOKEN_INVALID,
                    "Proxy-Authorization must be Bearer <client token>",
                    None,
                    false,
                );
            };
            if !is_token_shaped(token) {
                return refused(
                    CLIENT_TOKEN_INVALID,
                    "the client token is empty, too long or not printable",
                    None,
                    false,
                );
            }
            return match tokens.label_of(token) {
                Some(label) => ClientDecision::Granted {
                    label: label.to_string(),
                    strip: vec![header::PROXY_AUTHORIZATION],
                },
                None => refused(
                    CLIENT_TOKEN_INVALID,
                    "not a client token of this proxy",
                    Some(token),
                    false,
                ),
            };
        }

        // A base-URL client's API key: Authorization: Bearer, or x-api-key.
        let x_api_key = HeaderName::from_static("x-api-key");
        let mut presented: Option<&str> = None;
        let mut granted: Option<String> = None;
        let mut strip = Vec::new();
        for (name, candidates) in [
            (
                header::AUTHORIZATION,
                headers
                    .get_all(header::AUTHORIZATION)
                    .iter()
                    .filter_map(|value| value.to_str().ok().and_then(bearer_token))
                    .collect::<Vec<_>>(),
            ),
            (
                x_api_key.clone(),
                headers
                    .get_all(&x_api_key)
                    .iter()
                    .filter_map(|value| value.to_str().ok().map(str::trim))
                    .collect(),
            ),
        ] {
            for candidate in candidates {
                presented.get_or_insert(candidate);
                if !is_token_shaped(candidate) {
                    continue;
                }
                if let Some(label) = tokens.label_of(candidate) {
                    granted.get_or_insert_with(|| label.to_string());
                    if !strip.contains(&name) {
                        strip.push(name.clone());
                    }
                }
            }
        }
        if let Some(label) = granted {
            return ClientDecision::Granted { label, strip };
        }
        let any_credential = headers.contains_key(header::AUTHORIZATION)
            || headers.contains_key(&x_api_key)
            || headers.contains_key("api-key");
        if !any_credential {
            return refused(
                CLIENT_AUTH_REQUIRED,
                "this proxy needs a client token: Proxy-Authorization: Bearer <token>, \
                 Authorization: Bearer <token> or x-api-key: <token>",
                None,
                true,
            );
        }
        refused(
            CLIENT_TOKEN_INVALID,
            "neither a client token of this proxy nor the key of a prepared session",
            presented,
            true,
        )
    }
}

/// The token of a `Bearer` credential (scheme matched case-insensitively,
/// RFC 9110 §11.1), trimmed.
fn bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.trim().split_once(char::is_whitespace)?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// What [`require_client_credential`] needs.
#[derive(Clone)]
pub struct ClientGate {
    /// The loaded authentication.
    pub auth: Arc<ClientAuth>,
    /// The proxy, for its prepared sessions.
    pub proxy: SharedProxy,
}

/// Layer over the forwarding proxy's client routes: under a token mode a
/// request is admitted only with a client token (whose header is then
/// removed) or a prepared session's key, and refused `401` otherwise, before
/// any handler runs. `Proxy-Authorization` never goes further.
pub async fn require_client_credential(
    State(gate): State<ClientGate>,
    mut request: Request,
    next: Next,
) -> Response {
    let decision = gate.auth.authenticate(request.headers());
    match decision {
        ClientDecision::Open => next.run(request).await,
        ClientDecision::Granted { label, strip } => {
            tracing::debug!(client = %label, "admitted a client by its client token");
            let headers = request.headers_mut();
            for name in strip {
                headers.remove(name);
            }
            headers.remove(header::PROXY_AUTHORIZATION);
            next.run(request).await
        }
        ClientDecision::Refused {
            code,
            message,
            credential_sha256,
            rescuable,
        } => {
            // The key is read before the await: the request (its body) is not
            // `Sync`, so a borrow of it cannot be held across one.
            let session_key = if rescuable {
                client_session_key(&request)
            } else {
                None
            };
            let prepared = match session_key {
                Some(key) => is_prepared_session(&gate.proxy, &key).await,
                None => false,
            };
            if prepared {
                tracing::debug!("admitted a client by its prepared session's key");
                request.headers_mut().remove(header::PROXY_AUTHORIZATION);
                return next.run(request).await;
            }
            // Without `ConnectInfo` (a router served without it, as in unit
            // tests) the peer is unknown; the unspecified address says so.
            let peer = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(peer)| *peer)
                .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
            let client = match credential_sha256.as_deref() {
                Some(digest) => RefusedClient::CredentialSha256(digest),
                None => RefusedClient::NoCredential,
            };
            crate::log_events::log_request_refused(&peer, code, client);
            refusal_response(code, message)
        }
    }
}

/// The session key a client request (not session management) would be
/// routed by, if it carries one.
fn client_session_key(request: &Request) -> Option<String> {
    if SESSION_MANAGEMENT_PATHS.contains(&request.uri().path()) {
        return None;
    }
    let headers = crate::proxy::request_headers_for_proxy(request.headers());
    crate::proxy::LlmApiProxy::session_api_key(&headers)
}

/// Whether `key` names a session the proxy prepared (and has not ended).
async fn is_prepared_session(proxy: &SharedProxy, key: &str) -> bool {
    let proxy = proxy.read().await;
    proxy.get_session_config(key).await.is_some()
}

/// The `401` of a refused client: the client realm's challenge and an error
/// body both OpenAI- and Anthropic-style clients display.
fn refusal_response(code: &'static str, message: &'static str) -> Response {
    let body = serde_json::json!({
        "type": "error",
        "error": {"type": "authentication_error", "code": code, "message": message},
    });
    let mut response = (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
    let error = if code == CLIENT_AUTH_REQUIRED {
        String::new()
    } else {
        ", error=\"invalid_token\"".to_string()
    };
    if let Ok(challenge) = HeaderValue::from_str(&format!("Bearer realm=\"{CLIENT_REALM}\"{error}"))
    {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, challenge);
    }
    response
}

/// Why the forwarding proxy may not listen where it was asked to.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientListenError {
    /// A non-loopback listener without `--client-auth`.
    #[error(
        "--host {0} is not a loopback address: without client authentication anyone who \
         reaches it could spend this proxy's provider key and local backends; pass \
         --client-auth token-file:<PATH> or --client-auth token-hashes:<PATH>, bind a loopback \
         --host, or pass --client-auth none to serve it unauthenticated on purpose"
    )]
    NeedsClientAuth(std::net::IpAddr),
}

/// Decide whether the forwarding proxy may listen on `addr` with the client
/// authentication `config` names (`None`: no `--client-auth`). Loopback is
/// decided on the address itself, so a wildcard (`0.0.0.0`, `::`) or an
/// IPv4-mapped IPv6 address counts as non-loopback.
pub fn validate_listener(
    config: Option<&ClientAuthConfig>,
    addr: &SocketAddr,
) -> Result<(), ClientListenError> {
    if config.is_none() && !addr.ip().is_loopback() {
        return Err(ClientListenError::NeedsClientAuth(addr.ip()));
    }
    Ok(())
}

/// Warn about a listener beyond loopback: `llm_proxy_client_auth_none` when
/// it is unauthenticated by `--client-auth none` (naming what anyone who
/// reaches it can spend), and that tokens cross the network in clear under a
/// token mode (the listener is plain HTTP). Returns whether it warned about
/// an unauthenticated listener.
pub fn warn_if_exposed(
    config: Option<&ClientAuthConfig>,
    listen: &SocketAddr,
    provider: &str,
    backends: &[String],
) -> bool {
    if listen.ip().is_loopback() {
        return false;
    }
    match config {
        Some(ClientAuthConfig::None) => {
            let backends = backends
                .iter()
                .map(|url| crate::proxy_admin::redacted_url(url))
                .collect::<Vec<_>>()
                .join(",");
            tracing::warn!(
                event = "llm_proxy_client_auth_none",
                listen = %listen,
                provider,
                backends = %backends,
                "--client-auth none: the forwarding proxy serves every client that reaches this \
                 non-loopback address with its provider key and local backends, without \
                 authentication"
            );
            true
        }
        Some(ClientAuthConfig::TokenFile { .. } | ClientAuthConfig::TokenHashes { .. }) => {
            tracing::warn!(
                listen = %listen,
                "the forwarding proxy's listener is plain HTTP: client tokens cross the network \
                 to this non-loopback address in clear; use it on a trusted network or behind \
                 TLS termination"
            );
            false
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "ahcl_unit_client_token";

    fn auth() -> ClientAuth {
        ClientAuth::from_digests([(sha256_hex(TOKEN), "unit")])
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).expect("name"),
                HeaderValue::from_str(value).expect("value"),
            );
        }
        map
    }

    fn code_of(decision: &ClientDecision) -> Option<(&'static str, bool)> {
        match decision {
            ClientDecision::Refused {
                code, rescuable, ..
            } => Some((code, *rescuable)),
            _ => None,
        }
    }

    #[test]
    fn modes_parse_and_reject_everything_else() {
        assert_eq!("none".parse(), Ok(ClientAuthConfig::None));
        assert_eq!(
            "token-file:/x".parse(),
            Ok(ClientAuthConfig::TokenFile { path: "/x".into() })
        );
        assert_eq!(
            "token-hashes:/y".parse(),
            Ok(ClientAuthConfig::TokenHashes { path: "/y".into() })
        );
        for bad in [
            "",
            "disabled",
            "open",
            "token-file:",
            "token-hashes:",
            "NONE",
        ] {
            assert!(bad.parse::<ClientAuthConfig>().is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn an_open_proxy_decides_nothing() {
        assert_eq!(
            ClientAuth::open().authenticate(&headers(&[])),
            ClientDecision::Open
        );
        assert!(!ClientAuth::open().is_required());
        assert!(auth().is_required());
    }

    #[test]
    fn a_client_token_is_granted_in_each_header_and_names_the_header_to_strip() {
        let bearer = format!("Bearer {TOKEN}");
        let lower = format!("bearer   {TOKEN} ");
        for (pairs, strip) in [
            (
                vec![("proxy-authorization", bearer.as_str())],
                vec![header::PROXY_AUTHORIZATION],
            ),
            (
                vec![("authorization", bearer.as_str())],
                vec![header::AUTHORIZATION],
            ),
            (
                vec![("authorization", lower.as_str())],
                vec![header::AUTHORIZATION],
            ),
            (
                vec![("x-api-key", TOKEN)],
                vec![HeaderName::from_static("x-api-key")],
            ),
            (
                vec![("authorization", "Bearer agent-key"), ("x-api-key", TOKEN)],
                vec![HeaderName::from_static("x-api-key")],
            ),
        ] {
            assert_eq!(
                auth().authenticate(&headers(&pairs)),
                ClientDecision::Granted {
                    label: "unit".to_string(),
                    strip,
                },
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn proxy_authorization_alone_decides_when_present() {
        let token = format!("Bearer {TOKEN}");
        for pairs in [
            vec![("proxy-authorization", "Bearer wrong-token")],
            vec![
                ("proxy-authorization", "Bearer wrong-token"),
                ("authorization", token.as_str()),
            ],
            vec![
                ("proxy-authorization", token.as_str()),
                ("proxy-authorization", token.as_str()),
            ],
            vec![("proxy-authorization", "Basic dXNlcjpwYXNz")],
            vec![("proxy-authorization", "Bearer")],
            // obs-text: a valid header byte, not a printable token.
            vec![("proxy-authorization", "Bearer t\u{e9}x")],
        ] {
            assert_eq!(
                code_of(&auth().authenticate(&headers(&pairs))),
                Some((CLIENT_TOKEN_INVALID, false)),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn without_a_client_token_a_session_key_may_still_rescue() {
        assert_eq!(
            code_of(&auth().authenticate(&headers(&[]))),
            Some((CLIENT_AUTH_REQUIRED, true))
        );
        for pairs in [
            vec![("authorization", "Bearer session-key")],
            vec![("x-api-key", "session-key")],
            vec![("api-key", "session-key")],
            vec![("authorization", "Basic dXNlcjpwYXNz")],
        ] {
            assert_eq!(
                code_of(&auth().authenticate(&headers(&pairs))),
                Some((CLIENT_TOKEN_INVALID, true)),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn a_refusal_logs_only_a_digest_of_the_presented_credential() {
        let decision = auth().authenticate(&headers(&[("x-api-key", "presented-secret")]));
        let ClientDecision::Refused {
            credential_sha256, ..
        } = decision
        else {
            panic!("granted an unknown key");
        };
        assert_eq!(credential_sha256, Some(sha256_hex("presented-secret")));
    }

    #[test]
    fn only_a_loopback_listener_may_go_without_client_auth() {
        let addr = |text: &str| text.parse::<SocketAddr>().expect("addr");
        for loopback in ["127.0.0.1:1", "127.9.9.9:1", "[::1]:1"] {
            assert_eq!(
                validate_listener(None, &addr(loopback)),
                Ok(()),
                "{loopback}"
            );
        }
        for exposed in [
            "0.0.0.0:1",
            "[::]:1",
            "192.168.1.5:1",
            "[::ffff:127.0.0.1]:1",
        ] {
            assert!(
                validate_listener(None, &addr(exposed)).is_err(),
                "{exposed} accepted without client auth"
            );
            for config in [
                ClientAuthConfig::None,
                ClientAuthConfig::TokenHashes { path: "/h".into() },
            ] {
                assert_eq!(validate_listener(Some(&config), &addr(exposed)), Ok(()));
            }
        }
        let message = validate_listener(None, &addr("0.0.0.0:1")).unwrap_err().to_string();
        assert!(message.contains("--client-auth") && message.contains("not a loopback address"));
    }

    #[test]
    fn only_explicit_none_beyond_loopback_warns_as_unauthenticated() {
        let open: SocketAddr = "0.0.0.0:1".parse().expect("addr");
        let loopback: SocketAddr = "127.0.0.1:1".parse().expect("addr");
        let hashes = ClientAuthConfig::TokenHashes { path: "/h".into() };
        assert!(warn_if_exposed(
            Some(&ClientAuthConfig::None),
            &open,
            "p",
            &[]
        ));
        assert!(!warn_if_exposed(
            Some(&ClientAuthConfig::None),
            &loopback,
            "p",
            &[]
        ));
        assert!(!warn_if_exposed(Some(&hashes), &open, "p", &[]));
        assert!(!warn_if_exposed(None, &loopback, "p", &[]));
    }
}
