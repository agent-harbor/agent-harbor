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
//! - `none`: nobody is asked, said by name; on a loopback address only, like
//!   no flag at all.
//!
//! So a non-loopback listener always needs a token mode: the proxy never
//! serves its key or backends to a network without authentication.
//!
//! # Where a client presents its token
//!
//! `Proxy-Authorization: Bearer <token>` (RFC 9110 §11.7.2, the credential
//! meant for the proxy itself), or, for a base-URL client that can only set
//! its API key, `Authorization: Bearer <token>` or `x-api-key: <token>`.
//! When `Proxy-Authorization` is present it alone decides, so an agent's own
//! key in `Authorization` beside it is not mistaken for a failed attempt.
//! Before the request reaches a handler every header value that carries a
//! client token the request presented is removed ([`PresentedTokens`]),
//! wherever it appears and however often, and `Proxy-Authorization` always
//! is, so a client token reaches neither a provider nor a backend.
//!
//! A request without a client token is still admitted when the session key
//! the proxy would route it by (`LlmApiProxy::session_api_key`) names a
//! session `/prepare-session` prepared. That route itself needs a client
//! token, so only an authenticated client can create such a key; it is not a
//! client token and never opens `/prepare-session` or `/end-session`.
//! Because it is a credential, `/prepare-session` refuses a key too weak to be
//! one ([`session_key_strength_bits`]) under a token mode, and a WebSocket
//! admitted by one is bound to its session: each turn is refused once the
//! session ends or expires ([`AdmittedSessionKey`]).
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
    /// A client token was presented; `strip` holds every client token the
    /// request carries, to remove before the request goes further.
    Granted {
        /// The token's label (never a secret).
        label: String,
        /// The client tokens to remove wherever they appear.
        strip: PresentedTokens,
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
                Some(label) => {
                    let mut presented = vec![token.to_string()];
                    presented.extend(client_tokens_in(tokens, headers));
                    ClientDecision::Granted {
                        label: label.to_string(),
                        strip: PresentedTokens(presented),
                    }
                }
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
        for (_, candidates) in [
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
                }
            }
        }
        if let Some(label) = granted {
            return ClientDecision::Granted {
                label,
                strip: PresentedTokens(client_tokens_in(tokens, headers)),
            };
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

/// Every client token of `tokens` among the request's API-key headers
/// (`Authorization: Bearer`, `x-api-key`, `api-key`), copies included.
fn client_tokens_in(tokens: &TokenTable, headers: &HeaderMap) -> Vec<String> {
    let bearers = headers
        .get_all(header::AUTHORIZATION)
        .iter()
        .filter_map(|value| value.to_str().ok().and_then(bearer_token));
    let keys = ["x-api-key", "api-key"].into_iter().flat_map(|name| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::trim))
    });
    bearers
        .chain(keys)
        .filter(|candidate| is_token_shaped(candidate) && tokens.label_of(candidate).is_some())
        .map(str::to_string)
        .collect()
}

/// The client tokens a granted request presented, which never go further
/// than the proxy. Never printed: `Debug` shows only how many there are.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct PresentedTokens(Vec<String>);

impl std::fmt::Debug for PresentedTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PresentedTokens({} redacted)", self.0.len())
    }
}

impl PresentedTokens {
    /// Remove `Proxy-Authorization` and every header value that contains one
    /// of the tokens, whatever its header and however often it appears; every
    /// other value, including other values of the same header, stays.
    pub fn strip_from(&self, headers: &mut HeaderMap) {
        let original = std::mem::take(headers);
        let mut current: Option<HeaderName> = None;
        // `HeaderMap::into_iter` names a header once, before its first value
        // (`None` for each further value of the same header).
        for (name, value) in original {
            if let Some(name) = name {
                current = Some(name);
            }
            let Some(name) = current.as_ref() else {
                continue;
            };
            if *name == header::PROXY_AUTHORIZATION {
                continue;
            }
            let carries_token = self.0.iter().any(|token| {
                let token = token.as_bytes();
                !token.is_empty()
                    && value.as_bytes().windows(token.len()).any(|window| window == token)
            });
            if !carries_token {
                headers.append(name.clone(), value);
            }
        }
    }
}

/// The least estimated strength of a prepared session's key under a client
/// token mode, in bits.
pub const MIN_SESSION_KEY_BITS: f64 = 128.0;

/// A key with fewer distinct characters than this is repetitive, whatever
/// its length (`aaaa…`, `abab…`), and is estimated at zero bits.
const MIN_SESSION_KEY_DISTINCT_CHARACTERS: usize = 10;

/// The refusal code of a `/prepare-session` whose key is too weak.
pub const SESSION_KEY_TOO_WEAK: &str = "session_key_too_weak";

/// An upper estimate of a session key's strength in bits, and zero for a
/// repetitive key (fewer than [`MIN_SESSION_KEY_DISTINCT_CHARACTERS`]
/// distinct characters):
///
/// - a key whose groups (split at `-`, `_`, `.`, `:` and `/`) are, after
///   any leading groups of letters only (a fixed prefix such as the
///   launcher's `sk-session-`, in any case), hexadecimal digits in any case
///   counts 4 bits a digit and nothing for the prefix or the separators;
/// - any other key counts its length times the bits of the alphabet its
///   characters are drawn from (lowercase 26, uppercase 26, digits 10,
///   anything else 33).
///
/// One sample cannot show how a key was generated, so this is a floor that
/// refuses short, small-alphabet and repetitive keys, not a measure of
/// randomness.
pub fn session_key_strength_bits(key: &str) -> f64 {
    if let Some(digits) = hexadecimal_digits(key) {
        let distinct = digits.bytes().collect::<std::collections::BTreeSet<_>>().len();
        if distinct < MIN_SESSION_KEY_DISTINCT_CHARACTERS {
            return 0.0;
        }
        return digits.len() as f64 * 4.0;
    }
    let (mut lower, mut upper, mut digit, mut other) = (false, false, false, false);
    let mut distinct = std::collections::BTreeSet::new();
    let mut length = 0_u32;
    for character in key.chars() {
        length += 1;
        distinct.insert(character);
        match character {
            'a'..='z' => lower = true,
            'A'..='Z' => upper = true,
            '0'..='9' => digit = true,
            _ => other = true,
        }
    }
    if distinct.len() < MIN_SESSION_KEY_DISTINCT_CHARACTERS {
        return 0.0;
    }
    let alphabet = [(lower, 26), (upper, 26), (digit, 10), (other, 33)]
        .into_iter()
        .filter_map(|(present, size)| present.then_some(size))
        .sum::<u32>();
    f64::from(length) * f64::from(alphabet).log2()
}

/// The hexadecimal digits of `key`, lowercased and without separators, when
/// its groups after any leading letters-only groups are all hexadecimal
/// (`sk-session-<hex>`, `SK_SESSION_<HEX>`, a dashed UUID, mixed case); a key
/// of letters-only groups counts as hexadecimal when all its letters are.
fn hexadecimal_digits(key: &str) -> Option<String> {
    let groups = key
        .split(['-', '_', '.', ':', '/'])
        .filter(|group| !group.is_empty())
        .collect::<Vec<_>>();
    let words = groups
        .iter()
        .take_while(|group| group.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .count();
    let body = if words == groups.len() {
        &groups[..]
    } else {
        &groups[words..]
    };
    let hexadecimal = !body.is_empty()
        && body.iter().all(|group| group.bytes().all(|byte| byte.is_ascii_hexdigit()));
    hexadecimal.then(|| body.concat().to_ascii_lowercase())
}

/// Whether `key` is strong enough to be a prepared session's key under a
/// client token mode ([`MIN_SESSION_KEY_BITS`]).
pub fn is_strong_session_key(key: &str) -> bool {
    session_key_strength_bits(key) >= MIN_SESSION_KEY_BITS
}

/// Request extension: the request was admitted by the key of a prepared
/// session, not by a client token. A WebSocket opened this way serves only
/// while that session lasts. Never printed: `Debug` hides the key.
#[derive(Clone)]
pub struct AdmittedSessionKey(String);

impl AdmittedSessionKey {
    /// The prepared session's key.
    pub fn key(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AdmittedSessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdmittedSessionKey(<redacted>)")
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
/// request is admitted only with a client token (every copy of which is then
/// removed) or a prepared session's key, and refused `401` otherwise, before
/// any handler runs. `Proxy-Authorization` never goes further, and
/// `/prepare-session` refuses a weak session key `400`.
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
            strip.strip_from(request.headers_mut());
            if request.uri().path() == PREPARE_SESSION_PATH {
                return match refuse_weak_session_key(request).await {
                    Ok(request) => next.run(request).await,
                    Err(refusal) => refusal,
                };
            }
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
            // Only a key strong enough to be prepared under a token mode is
            // looked up at all.
            let admitted = match session_key {
                Some(key) if is_strong_session_key(&key) => {
                    is_prepared_session(&gate.proxy, &key).await.then_some(key)
                }
                _ => None,
            };
            if let Some(key) = admitted {
                tracing::debug!("admitted a client by its prepared session's key");
                request.headers_mut().remove(header::PROXY_AUTHORIZATION);
                request.extensions_mut().insert(AdmittedSessionKey(key.clone()));
                // Routing then fails closed if this session is gone by the
                // time the request is routed, however late that is.
                return crate::proxy::with_admitted_session(Some(key), next.run(request)).await;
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

/// The route that prepares sessions.
const PREPARE_SESSION_PATH: &str = "/prepare-session";

/// The most of a `/prepare-session` body read to judge its key; a larger one
/// is refused (a session's providers and mappings are far smaller).
const PREPARE_SESSION_BODY_LIMIT: usize = 4 * 1024 * 1024;

/// `request` back, its body read and restored, unless it prepares a session
/// with a key too weak to be a credential: then the `400` refusing it. A
/// body that is not JSON, or has no string `api_key`, is left to the
/// handler, which reports it.
async fn refuse_weak_session_key(request: Request) -> Result<Request, Response> {
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, PREPARE_SESSION_BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(prepare_refusal(
                StatusCode::PAYLOAD_TOO_LARGE,
                "prepare_session_body_unreadable",
                "the /prepare-session body could not be read, or is larger than 4 MiB",
            ));
        }
    };
    let weak = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|body| {
            body.get("api_key")
                .and_then(|key| key.as_str())
                .map(|key| !is_strong_session_key(key))
        })
        .unwrap_or(false);
    if weak {
        return Err(prepare_refusal(
            StatusCode::BAD_REQUEST,
            SESSION_KEY_TOO_WEAK,
            "the session key is a credential of this proxy and too weak to be one: use at \
             least 128 bits from a secure random source, such as 32 random hexadecimal \
             digits or 22 random base64 characters",
        ));
    }
    Ok(Request::from_parts(parts, axum::body::Body::from(bytes)))
}

/// A refused `/prepare-session`, in the handler's own error shape.
fn prepare_refusal(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    let body = serde_json::json!({
        "error": {"type": "validation_error", "code": code, "message": message},
    });
    (status, axum::Json(body)).into_response()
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
    /// A non-loopback listener without a client token mode (no
    /// `--client-auth`, or `--client-auth none`, which is loopback-only).
    #[error(
        "--host {0} is not a loopback address: without client authentication anyone who \
         reaches it could spend this proxy's provider key and local backends; pass \
         --client-auth token-file:<PATH> or --client-auth token-hashes:<PATH>, or bind a \
         loopback --host"
    )]
    NeedsClientAuth(std::net::IpAddr),
}

/// Decide whether the forwarding proxy may listen on `addr` with the client
/// authentication `config` names (`None`: no `--client-auth`). A loopback
/// address takes any mode; any other needs a token mode, so neither a
/// missing flag nor `--client-auth none` opens one. Loopback is decided on
/// the address itself, so a wildcard (`0.0.0.0`, `::`) or an IPv4-mapped
/// IPv6 address counts as non-loopback.
pub fn validate_listener(
    config: Option<&ClientAuthConfig>,
    addr: &SocketAddr,
) -> Result<(), ClientListenError> {
    let authenticates = matches!(
        config,
        Some(ClientAuthConfig::TokenFile { .. } | ClientAuthConfig::TokenHashes { .. })
    );
    if !authenticates && !addr.ip().is_loopback() {
        return Err(ClientListenError::NeedsClientAuth(addr.ip()));
    }
    Ok(())
}

/// Warn that client tokens cross the network in clear when a token mode
/// serves a non-loopback listener (the listener is plain HTTP). Returns
/// whether it warned.
pub fn warn_if_tokens_in_clear(config: Option<&ClientAuthConfig>, listen: &SocketAddr) -> bool {
    let token_mode = matches!(
        config,
        Some(ClientAuthConfig::TokenFile { .. } | ClientAuthConfig::TokenHashes { .. })
    );
    if !token_mode || listen.ip().is_loopback() {
        return false;
    }
    tracing::warn!(
        listen = %listen,
        "the forwarding proxy's listener is plain HTTP: client tokens cross the network to this \
         non-loopback address in clear; use it on a trusted network or behind TLS termination"
    );
    true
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
    fn a_client_token_is_granted_in_each_header_and_every_copy_is_stripped() {
        let bearer = format!("Bearer {TOKEN}");
        let lower = format!("bearer   {TOKEN} ");
        let wrapped = format!("prefix-{TOKEN}-suffix");
        for pairs in [
            vec![("proxy-authorization", bearer.as_str())],
            vec![("authorization", bearer.as_str())],
            vec![("authorization", lower.as_str())],
            vec![("x-api-key", TOKEN)],
            vec![("authorization", "Bearer agent-key"), ("x-api-key", TOKEN)],
            vec![
                ("proxy-authorization", bearer.as_str()),
                ("authorization", bearer.as_str()),
                ("x-api-key", TOKEN),
                ("api-key", TOKEN),
            ],
            vec![
                ("authorization", bearer.as_str()),
                ("authorization", "Bearer agent-key"),
                ("x-copy", wrapped.as_str()),
            ],
            vec![("x-api-key", TOKEN), ("x-api-key", TOKEN)],
        ] {
            let mut map = headers(&pairs);
            let ClientDecision::Granted { label, strip } = auth().authenticate(&map) else {
                panic!("{pairs:?} is not granted");
            };
            assert_eq!(label, "unit", "{pairs:?}");
            assert!(
                !format!("{strip:?}").contains(TOKEN),
                "Debug hides the tokens"
            );
            strip.strip_from(&mut map);
            assert!(
                map.iter().all(|(_, value)| !value
                    .as_bytes()
                    .windows(TOKEN.len())
                    .any(|w| w == TOKEN.as_bytes())),
                "{pairs:?}: a copy of the client token is left: {map:?}"
            );
            assert!(!map.contains_key(header::PROXY_AUTHORIZATION), "{pairs:?}");
            let agent_keys = pairs.iter().filter(|(_, value)| *value == "Bearer agent-key").count();
            assert_eq!(
                map.get_all(header::AUTHORIZATION)
                    .iter()
                    .filter(|value| *value == "Bearer agent-key")
                    .count(),
                agent_keys,
                "{pairs:?}: an agent's own key beside the token stays"
            );
        }
    }

    #[test]
    fn a_second_client_token_beside_the_deciding_one_is_stripped_too() {
        const SECOND: &str = "ahcl_unit_second_client_token";
        let two =
            ClientAuth::from_digests([(sha256_hex(TOKEN), "unit"), (sha256_hex(SECOND), "second")]);
        let bearer = format!("Bearer {TOKEN}");
        for pairs in [
            vec![
                ("proxy-authorization", bearer.as_str()),
                ("x-api-key", SECOND),
            ],
            vec![("authorization", bearer.as_str()), ("api-key", SECOND)],
        ] {
            let mut map = headers(&pairs);
            let ClientDecision::Granted { strip, .. } = two.authenticate(&map) else {
                panic!("{pairs:?} is not granted");
            };
            strip.strip_from(&mut map);
            assert!(
                map.iter().all(|(_, value)| {
                    let value = value.as_bytes();
                    !value.windows(SECOND.len()).any(|w| w == SECOND.as_bytes())
                        && !value.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes())
                }),
                "{pairs:?}: a client token is left: {map:?}"
            );
        }
    }

    #[test]
    fn hexadecimal_keys_count_four_bits_a_digit() {
        let hex32 = "3f9c2a7be14d4c0e9a51d2b6f08e7c3a";
        let hex31 = &hex32[..31];
        for weak in [
            hex31.to_string(),
            hex31.to_uppercase(),
            format!("sk-session-{hex31}"),
            "sk-session-0123456789abcdef".to_string(),
            format!("ahcl_session_key_{}", &hex32[..8]),
        ] {
            assert!(!is_strong_session_key(&weak), "{weak:?} accepted");
        }
        for strong in [
            hex32.to_string(),
            hex32.to_uppercase(),
            format!("sk-session-{hex32}"),
            "sk-session-8e1f4b7a2c5d40968f3e6a9b1c4d7e02".to_string(),
        ] {
            assert!(is_strong_session_key(&strong), "{strong:?} refused");
        }
        assert_eq!(session_key_strength_bits(hex32), 128.0);
        assert_eq!(
            session_key_strength_bits(&format!("sk-session-{hex32}")),
            128.0
        );
    }

    #[test]
    fn decorated_hexadecimal_keys_still_count_four_bits_a_digit() {
        let hex32 = "3f9c2a7be14d4c0e9a51d2b6f08e7c3a";
        let hex31 = &hex32[..31];
        let dashed = |hex: &str| {
            hex.as_bytes()
                .chunks(4)
                .map(|chunk| std::str::from_utf8(chunk).expect("ascii"))
                .collect::<Vec<_>>()
                .join("-")
        };
        let mixed = |hex: &str| {
            hex.chars()
                .enumerate()
                .map(|(i, c)| {
                    if i % 2 == 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    }
                })
                .collect::<String>()
        };
        for weak in [
            format!("SK-SESSION-{hex31}"),
            format!("Sk-Session-{}", hex31.to_uppercase()),
            format!("sk-session-{}", mixed(hex31)),
            mixed(hex31),
            dashed(hex31),
            format!("sk.session:{}", dashed(hex31)),
            format!("SK_SESSION_{}", dashed(&mixed(hex31))),
        ] {
            assert!(!is_strong_session_key(&weak), "{weak:?} accepted");
        }
        for strong in [
            format!("SK-SESSION-{hex32}"),
            mixed(hex32),
            dashed(hex32),
            "3f9c2a7b-e14d-4c0e-9a51-d2b6f08e7c3a".to_string(),
        ] {
            assert!(is_strong_session_key(&strong), "{strong:?} refused");
            assert_eq!(session_key_strength_bits(&strong), 128.0, "{strong:?}");
        }
    }

    #[test]
    fn a_session_key_must_be_strong_enough_to_be_a_credential() {
        for weak in [
            "",
            "abc",
            "test-session-key",
            "0123456789",
            "abababababababababababababababababababab",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "AbCdEfGh1234",
            "ahcl_prepared_session_key_0004",
        ] {
            assert!(!is_strong_session_key(weak), "{weak:?} accepted");
        }
        for strong in [
            "sk-session-3f9c2a7be14d4c0e9a51d2b6f08e7c3a",
            "3f9c2a7be14d4c0e9a51d2b6f08e7c3a",
            "Zq3vR8mW1xN5pL0kT7yB4c",
            "Zq3v-R8mW_1xN5pL0kT7yB4c",
        ] {
            assert!(is_strong_session_key(strong), "{strong:?} refused");
        }
        assert!(session_key_strength_bits("Zq3vR8mW1xN5pL0kT7yB4c") >= MIN_SESSION_KEY_BITS);
        assert_eq!(
            format!("{:?}", AdmittedSessionKey("sk-session-secret".to_string())),
            "AdmittedSessionKey(<redacted>)"
        );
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
        let none = ClientAuthConfig::None;
        let hashes = ClientAuthConfig::TokenHashes { path: "/h".into() };
        for loopback in ["127.0.0.1:1", "127.9.9.9:1", "[::1]:1"] {
            for config in [None, Some(&none), Some(&hashes)] {
                assert_eq!(
                    validate_listener(config, &addr(loopback)),
                    Ok(()),
                    "{loopback} {config:?}"
                );
            }
        }
        for exposed in [
            "0.0.0.0:1",
            "[::]:1",
            "192.168.1.5:1",
            "[::ffff:127.0.0.1]:1",
        ] {
            for config in [None, Some(&none)] {
                assert_eq!(
                    validate_listener(config, &addr(exposed)),
                    Err(ClientListenError::NeedsClientAuth(addr(exposed).ip())),
                    "{exposed} accepted with {config:?}"
                );
            }
            assert_eq!(validate_listener(Some(&hashes), &addr(exposed)), Ok(()));
            let file = ClientAuthConfig::TokenFile { path: "/f".into() };
            assert_eq!(validate_listener(Some(&file), &addr(exposed)), Ok(()));
        }
        let message = validate_listener(Some(&none), &addr("0.0.0.0:1")).unwrap_err().to_string();
        assert!(message.contains("--client-auth") && message.contains("not a loopback address"));
        assert!(
            !message.contains("none"),
            "the refusal never suggests an unauthenticated mode: {message}"
        );
    }

    #[test]
    fn only_a_token_mode_beyond_loopback_warns_of_tokens_in_clear() {
        let open: SocketAddr = "0.0.0.0:1".parse().expect("addr");
        let loopback: SocketAddr = "127.0.0.1:1".parse().expect("addr");
        let hashes = ClientAuthConfig::TokenHashes { path: "/h".into() };
        assert!(warn_if_tokens_in_clear(Some(&hashes), &open));
        assert!(!warn_if_tokens_in_clear(Some(&hashes), &loopback));
        assert!(!warn_if_tokens_in_clear(
            Some(&ClientAuthConfig::None),
            &loopback
        ));
        assert!(!warn_if_tokens_in_clear(None, &loopback));
    }
}
