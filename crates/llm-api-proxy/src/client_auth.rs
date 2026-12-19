// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client authentication for `llm-api-proxy proxy`
//! (specs/Remote-LLM-Proxy.md, RLP-AREQ10; SEC-861).
//!
//! With a device token verifier configured, the forwarding proxy admits a
//! client the way `serve-remote` does: by a device token the hub issued
//! ([`crate::remote::auth`]). Two credentials, two kinds of route:
//!
//! - `POST /prepare-session` and `POST /end-session` take only a device
//!   token, in `Proxy-Authorization`. The proxy mints the session's key
//!   itself ([`mint_session_key`]) and returns it once, as
//!   `session_api_key`; a request naming its own `api_key` is refused.
//! - Every other route this layer wraps takes only a registered, unexpired
//!   session key, in the header the agent sends its API key in. The admin
//!   routes and `GET /health` are merged outside this layer
//!   ([`crate::proxy_admin`]) and keep their own authentication.
//! - An admitted request goes on with the key in one form only,
//!   `Authorization: Bearer <key>` ([`canonicalize_session_key`]), so the
//!   proxy serves it under the session the key was admitted for, and only
//!   when the proxy holds that session ([`SessionDirectory`]): no request is
//!   served on the proxy's default provider.
//!
//! A key ends at the first of: `/end-session` for it, the refusal of its
//! device token on revalidation ([`ClientAuth::revalidate`]), the idle
//! lifetime without use, and the absolute lifetime after minting. A hub that
//! does not answer ends nothing (decision Q117): the verifier answers from
//! the token's last good answer.
//!
//! Custody: the registry is keyed by the SHA-256 digest of each key and
//! holds the device token in memory only, to revalidate it; nothing here is
//! written to disk or logged except by `credential_digest`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::log_events::{RefusedClient, credential_digest, log_request_refused};
use crate::remote::auth::{
    AuthFailure, AuthenticatedDevice, DeviceToken, DeviceTokenVerifier, TokenVerdict, authenticate,
    proxy_credentials,
};

/// The routes that take a device token instead of a session key.
pub const PREPARE_SESSION_PATH: &str = "/prepare-session";
/// See [`PREPARE_SESSION_PATH`].
pub const END_SESSION_PATH: &str = "/end-session";

/// The default idle lifetime of a session key: the documented session expiry.
pub const DEFAULT_SESSION_KEY_IDLE_TTL: Duration = crate::proxy::SESSION_IDLE_TIMEOUT;
/// The default absolute lifetime of a session key; it is never extended.
pub const DEFAULT_SESSION_KEY_MAX_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The prefix of a minted session key, so a log or an agent's configuration
/// shows what kind of credential it is.
pub const SESSION_KEY_PREFIX: &str = "sk-ahp-";

/// The largest `/prepare-session` or `/end-session` body read.
const MAX_SESSION_BODY_BYTES: usize = 1024 * 1024;

/// The realm named in the challenges this layer answers with.
const REALM: &str = "agent-harbor-llm-proxy";

/// The headers an agent sends its API key in, in the order the proxy's
/// session lookup reads them (`crate::proxy::extract_api_key_from_headers`);
/// `x-goog-api-key` is Gemini's, which the proxy normalizes to `x-api-key`.
const KEY_HEADERS: [&str; 3] = ["api-key", "x-api-key", "x-goog-api-key"];

/// How long a session key lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyLifetime {
    /// Without use for this long, the key ends.
    pub idle: Duration,
    /// This long after it was minted, the key ends, used or not.
    pub max: Duration,
}

impl Default for KeyLifetime {
    fn default() -> Self {
        Self {
            idle: DEFAULT_SESSION_KEY_IDLE_TTL,
            max: DEFAULT_SESSION_KEY_MAX_TTL,
        }
    }
}

/// A fresh session key: 256 bits from the operating system's random source.
pub fn mint_session_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{SESSION_KEY_PREFIX}{}", hex::encode(bytes))
}

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

struct KeyEntry {
    device_id: String,
    token_sha256: String,
    minted: Instant,
    last_used: Instant,
}

struct HeldToken {
    token: DeviceToken,
    keys: HashSet<String>,
}

#[derive(Default)]
struct Registry {
    /// Session key digest → its binding.
    keys: HashMap<String, KeyEntry>,
    /// Device token digest → the token (to revalidate it) and its keys.
    tokens: HashMap<String, HeldToken>,
}

/// Why a session key was not admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRefusal {
    /// No key in any header that carries one.
    Missing,
    /// Two headers carry different keys.
    Ambiguous,
    /// Not a key this proxy minted, or one that has ended.
    Unknown,
    /// Its idle or absolute lifetime has passed.
    Expired,
    /// The proxy holds no session for it (ended or expired there).
    NoSession,
}

impl KeyRefusal {
    /// The machine-readable reason.
    pub fn code(self) -> &'static str {
        match self {
            Self::Missing => "missing_session_key",
            Self::Ambiguous => "ambiguous_session_key",
            Self::Unknown => "unknown_session_key",
            Self::Expired => "expired_session_key",
            Self::NoSession => "no_session",
        }
    }
}

/// The proxy's own session table, as the client authentication asks it:
/// whether it holds a session for a key.
pub trait SessionDirectory: Send + Sync {
    /// Whether the proxy holds a session for `key`.
    fn has_session<'a>(&'a self, key: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// The client authentication of one `proxy` process.
pub struct ClientAuth {
    verifier: Arc<dyn DeviceTokenVerifier>,
    lifetime: KeyLifetime,
    registry: Mutex<Registry>,
    sessions: OnceLock<Arc<dyn SessionDirectory>>,
}

impl ClientAuth {
    /// Client authentication by `verifier`'s device tokens, minting keys
    /// that live for `lifetime`.
    pub fn new(verifier: Arc<dyn DeviceTokenVerifier>, lifetime: KeyLifetime) -> Arc<Self> {
        Arc::new(Self {
            verifier,
            lifetime,
            registry: Mutex::new(Registry::default()),
            sessions: OnceLock::new(),
        })
    }

    /// The proxy's session table, which every admitted request is checked
    /// against (set once, when the proxy exists; a later call changes
    /// nothing).
    pub fn set_session_directory(&self, sessions: Arc<dyn SessionDirectory>) {
        let _ = self.sessions.set(sessions);
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        // A panic while the lock was held leaves no partial entry behind
        // (every update is a single insert or removal), so the data is
        // still consistent.
        self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The number of live session keys.
    pub fn session_keys(&self) -> usize {
        self.registry().keys.len()
    }

    /// Admit `key` at `now`, marking it used, or say why not. An expired
    /// key is removed.
    pub fn admit(&self, key: &str, now: Instant) -> Result<(), KeyRefusal> {
        let digest = sha256_hex(key);
        let mut registry = self.registry();
        let Some(entry) = registry.keys.get_mut(&digest) else {
            return Err(KeyRefusal::Unknown);
        };
        let expired = now.saturating_duration_since(entry.last_used) >= self.lifetime.idle
            || now.saturating_duration_since(entry.minted) >= self.lifetime.max;
        if expired {
            remove_key(&mut registry, &digest, &*self.verifier);
            return Err(KeyRefusal::Expired);
        }
        entry.last_used = now;
        Ok(())
    }

    /// Register a minted `key` for `device`, which presented `token`.
    fn register(&self, key: &str, device: &AuthenticatedDevice, token: DeviceToken, now: Instant) {
        let digest = sha256_hex(key);
        let mut registry = self.registry();
        let held = registry.tokens.entry(device.token_sha256.clone()).or_insert_with(|| {
            // The verifier keeps a held token's last good answer.
            self.verifier.hold(&device.token_sha256);
            HeldToken {
                token,
                keys: HashSet::new(),
            }
        });
        held.keys.insert(digest.clone());
        registry.keys.insert(
            digest,
            KeyEntry {
                device_id: device.identity.device_id.clone(),
                token_sha256: device.token_sha256.clone(),
                minted: now,
                last_used: now,
            },
        );
    }

    /// Whether `key` is a live key of `device_id`.
    fn belongs_to(&self, key: &str, device_id: &str) -> bool {
        self.registry()
            .keys
            .get(&sha256_hex(key))
            .is_some_and(|entry| entry.device_id == device_id)
    }

    /// End `key`.
    fn end(&self, key: &str) {
        let digest = sha256_hex(key);
        remove_key(&mut self.registry(), &digest, &*self.verifier);
    }

    /// Remove every key whose lifetime has passed at `now`.
    pub fn sweep(&self, now: Instant) {
        let mut registry = self.registry();
        let expired: Vec<String> = registry
            .keys
            .iter()
            .filter(|(_, entry)| {
                now.saturating_duration_since(entry.last_used) >= self.lifetime.idle
                    || now.saturating_duration_since(entry.minted) >= self.lifetime.max
            })
            .map(|(digest, _)| digest.clone())
            .collect();
        for digest in expired {
            remove_key(&mut registry, &digest, &*self.verifier);
        }
    }

    /// Ask the verifier about every held device token again; a token it
    /// rejects ends all of its keys. A verifier that cannot decide ends
    /// nothing (decision Q117).
    pub async fn revalidate(&self) {
        let held: Vec<(String, DeviceToken)> = self
            .registry()
            .tokens
            .iter()
            .map(|(digest, held)| (digest.clone(), held.token.clone()))
            .collect();
        for (token_sha256, token) in held {
            if let Ok(TokenVerdict::Rejected(rejection)) = self.verifier.verify(&token).await {
                let mut registry = self.registry();
                let keys: Vec<String> = registry
                    .tokens
                    .get(&token_sha256)
                    .map(|held| held.keys.iter().cloned().collect())
                    .unwrap_or_default();
                for digest in &keys {
                    remove_key(&mut registry, digest, &*self.verifier);
                }
                tracing::warn!(
                    event = "llm_proxy_device_token_rejected",
                    credential_digest = credential_digest(&token_sha256),
                    reason = rejection.as_str(),
                    ended_session_keys = keys.len(),
                    "a revalidated device token was rejected; its session keys ended"
                );
            }
        }
    }

    /// Revalidate the held device tokens and sweep expired keys every
    /// `interval` (none: never revalidate; keys still expire when used).
    pub fn spawn_maintenance(
        self: &Arc<Self>,
        interval: Option<Duration>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let interval = interval?;
        let auth = Arc::downgrade(self);
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(auth) = auth.upgrade() else {
                    return;
                };
                auth.revalidate().await;
                auth.sweep(Instant::now());
            }
        }))
    }
}

fn remove_key(registry: &mut Registry, digest: &str, verifier: &dyn DeviceTokenVerifier) {
    let Some(entry) = registry.keys.remove(digest) else {
        return;
    };
    let now_unused = registry.tokens.get_mut(&entry.token_sha256).is_some_and(|held| {
        held.keys.remove(digest);
        held.keys.is_empty()
    });
    if now_unused {
        registry.tokens.remove(&entry.token_sha256);
        verifier.release(&entry.token_sha256);
    }
}

/// The session key a request carries: `Authorization: Bearer <key>` or one
/// of [`KEY_HEADERS`]. Two headers carrying different keys are refused, so
/// the key admitted is the key the session lookup uses.
pub fn session_key(headers: &HeaderMap) -> Result<String, KeyRefusal> {
    let mut found: Option<String> = None;
    let mut offer = |value: &str| -> Result<(), KeyRefusal> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(());
        }
        match &found {
            Some(existing) if existing != value => Err(KeyRefusal::Ambiguous),
            Some(_) => Ok(()),
            None => {
                found = Some(value.to_string());
                Ok(())
            }
        }
    };
    for value in headers.get_all(header::AUTHORIZATION) {
        let value = value.to_str().map_err(|_| KeyRefusal::Unknown)?;
        match value.split_once(' ') {
            Some((scheme, credential)) if scheme.eq_ignore_ascii_case("bearer") => {
                offer(credential)?;
            }
            _ => return Err(KeyRefusal::Unknown),
        }
    }
    for name in KEY_HEADERS {
        for value in headers.get_all(name) {
            offer(value.to_str().map_err(|_| KeyRefusal::Unknown)?)?;
        }
    }
    found.ok_or(KeyRefusal::Missing)
}

/// Rewrite an admitted request's key headers into the one form the proxy
/// reads, `Authorization: Bearer <key>`: every other header that carries a
/// key ([`KEY_HEADERS`], any other `Authorization`) is removed, so a spelling
/// the proxy would read differently (a lower-case scheme, extra spaces, a
/// repeated header) cannot select another session or none.
pub fn canonicalize_session_key(headers: &mut HeaderMap, key: &str) {
    headers.remove(header::AUTHORIZATION);
    for name in KEY_HEADERS {
        headers.remove(name);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("Bearer {key}")) {
        headers.insert(header::AUTHORIZATION, value);
    }
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect()
}

fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    let mut response = (
        status,
        axum::Json(serde_json::json!({
            "error": { "type": code, "message": message }
        })),
    )
        .into_response();
    let challenge = match status {
        StatusCode::PROXY_AUTHENTICATION_REQUIRED => Some(header::PROXY_AUTHENTICATE),
        StatusCode::UNAUTHORIZED => Some(header::WWW_AUTHENTICATE),
        _ => None,
    };
    if let Some(name) = challenge {
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer realm=\"{REALM}\"")) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

fn device_refusal(failure: &AuthFailure) -> Response {
    let status = match failure {
        AuthFailure::Missing => StatusCode::PROXY_AUTHENTICATION_REQUIRED,
        AuthFailure::Malformed(_) | AuthFailure::Rejected(_) => StatusCode::UNAUTHORIZED,
        AuthFailure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    };
    refusal(status, failure.code(), failure.describe())
}

fn log_refused(peer: Option<SocketAddr>, reason: &str, client: RefusedClient<'_>) {
    let peer = peer.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));
    log_request_refused(&peer, reason, client);
}

/// The client authentication layer (module docs), for
/// `axum::middleware::from_fn_with_state`.
pub async fn middleware(
    State(auth): State<Arc<ClientAuth>>,
    mut request: Request,
    next: Next,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| *peer);
    let path = request.uri().path();
    if path == PREPARE_SESSION_PATH || path == END_SESSION_PATH {
        return session_route(&auth, peer, request, next).await;
    }
    let refused = match session_key(request.headers()) {
        Ok(key) => match auth.admit(&key, Instant::now()) {
            Ok(()) => {
                canonicalize_session_key(request.headers_mut(), &key);
                let held = match auth.sessions.get() {
                    Some(sessions) => sessions.has_session(&key).await,
                    None => true,
                };
                if held {
                    return next.run(request).await;
                }
                auth.end(&key);
                (KeyRefusal::NoSession, Some(sha256_hex(&key)))
            }
            Err(refusal) => (refusal, Some(sha256_hex(&key))),
        },
        Err(refusal) => (refusal, None),
    };
    let (reason, digest) = refused;
    let client = digest
        .as_deref()
        .map_or(RefusedClient::NoCredential, RefusedClient::CredentialSha256);
    log_refused(peer, reason.code(), client);
    refusal(
        StatusCode::UNAUTHORIZED,
        reason.code(),
        "this route takes the session key the proxy issued for a prepared session",
    )
}

/// `/prepare-session` and `/end-session`: a device token, then the route.
async fn session_route(
    auth: &Arc<ClientAuth>,
    peer: Option<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let pairs = header_pairs(request.headers());
    let device = match authenticate(&*auth.verifier, &pairs).await {
        Ok(device) => device,
        Err(failure) => {
            let digest =
                proxy_credentials(&pairs).ok().map(|credentials| credentials.token.sha256_hex());
            let client = digest
                .as_deref()
                .map_or(RefusedClient::NoCredential, RefusedClient::CredentialSha256);
            log_refused(peer, failure.code(), client);
            return device_refusal(&failure);
        }
    };
    // `authenticate` read this same header, so it parses.
    let Ok(credentials) = proxy_credentials(&pairs) else {
        return device_refusal(&AuthFailure::Missing);
    };
    let (mut parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_SESSION_BODY_BYTES).await else {
        return refusal(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "the request body is too large",
        );
    };
    let Ok(serde_json::Value::Object(mut fields)) =
        serde_json::from_slice::<serde_json::Value>(&bytes)
    else {
        return refusal(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "the request body is not a JSON object",
        );
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    if parts.uri.path() == PREPARE_SESSION_PATH {
        if fields.contains_key("api_key") {
            log_refused(
                peer,
                "client_chosen_session_key",
                RefusedClient::Device(&device.identity.device_id),
            );
            return refusal(
                StatusCode::BAD_REQUEST,
                "client_chosen_session_key",
                "the proxy mints the session key; leave api_key out",
            );
        }
        let key = mint_session_key();
        fields.insert(
            "api_key".to_string(),
            serde_json::Value::String(key.clone()),
        );
        let request = Request::from_parts(
            parts,
            Body::from(serde_json::Value::Object(fields).to_string()),
        );
        let (status, answer) = run_json(next, request).await;
        if answer.as_ref().and_then(|answer| answer.get("status")).and_then(|v| v.as_str())
            != Some("success")
        {
            return session_failure(status, answer.as_ref());
        }
        let Some(mut answer) = answer else {
            return generic_session_failure(status);
        };
        auth.register(&key, &device, credentials.token, Instant::now());
        if let Some(object) = answer.as_object_mut() {
            object.insert(
                "session_api_key".to_string(),
                serde_json::Value::String(key),
            );
        }
        return (StatusCode::OK, axum::Json(answer)).into_response();
    }
    // `/end-session`: only a key of the presenting device.
    let Some(key) = fields.get("api_key").and_then(|value| value.as_str()).map(str::to_string)
    else {
        return refusal(
            StatusCode::BAD_REQUEST,
            "missing_api_key",
            "name the session key to end",
        );
    };
    if !auth.belongs_to(&key, &device.identity.device_id) {
        return refusal(
            StatusCode::NOT_FOUND,
            "unknown_session_key",
            "no such session key of this device",
        );
    }
    let request = Request::from_parts(
        parts,
        Body::from(serde_json::Value::Object(fields).to_string()),
    );
    let (status, answer) = run_json(next, request).await;
    if answer.as_ref().and_then(|answer| answer.get("status")).and_then(|v| v.as_str())
        != Some("success")
    {
        return session_failure(status, answer.as_ref());
    }
    auth.end(&key);
    (StatusCode::OK, axum::Json(answer)).into_response()
}

/// Run the route and read its JSON answer.
async fn run_json(next: Next, request: Request) -> (StatusCode, Option<serde_json::Value>) {
    let response = next.run(request).await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), MAX_SESSION_BODY_BYTES).await;
    (
        status,
        body.ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()),
    )
}

/// The route answered with an error (as `200` with an `error` body, the
/// unauthenticated protocol): a real status instead. The route's own message
/// is logged by the route, not repeated here.
/// The answer to a session request the inner layers or the route did not
/// complete: their own refusal (its error type and message only) when they
/// gave one, as a proxy without client authentication answers; otherwise a
/// generic failure.
fn session_failure(status: StatusCode, answer: Option<&serde_json::Value>) -> Response {
    let error = answer.and_then(|answer| answer.get("error"));
    let code = error.and_then(|error| error.get("type")).and_then(|v| v.as_str());
    let message = error.and_then(|error| error.get("message")).and_then(|v| v.as_str());
    if let (Some(code), Some(message)) = (code, message) {
        if status.is_client_error() {
            return refusal(status, code, message);
        }
    }
    generic_session_failure(status)
}

fn generic_session_failure(status: StatusCode) -> Response {
    let status = if status.is_success() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        status
    };
    refusal(
        status,
        "session_request_failed",
        "the session request failed; see the proxy's log",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::StaticTokenVerifier;

    fn verifier() -> Arc<dyn DeviceTokenVerifier> {
        Arc::new(StaticTokenVerifier::from_digests([(
            DeviceToken::new("device-token").sha256_hex(),
            "device-1".to_string(),
        )]))
    }

    fn device() -> AuthenticatedDevice {
        AuthenticatedDevice {
            identity: crate::remote::auth::DeviceIdentity {
                device_id: "device-1".to_string(),
            },
            token_sha256: DeviceToken::new("device-token").sha256_hex(),
            capture_session_id: None,
        }
    }

    #[test]
    fn minted_keys_are_long_and_distinct() {
        let a = mint_session_key();
        let b = mint_session_key();
        assert_ne!(a, b);
        assert!(a.starts_with(SESSION_KEY_PREFIX));
        assert_eq!(a.len(), SESSION_KEY_PREFIX.len() + 64, "256 bits, hex");
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_ends_idle_or_at_its_absolute_lifetime_whichever_first() {
        let lifetime = KeyLifetime {
            idle: Duration::from_secs(10),
            max: Duration::from_secs(25),
        };
        let auth = ClientAuth::new(verifier(), lifetime);
        let key = mint_session_key();
        auth.register(
            &key,
            &device(),
            DeviceToken::new("device-token"),
            Instant::now(),
        );
        assert_eq!(auth.admit(&key, Instant::now()), Ok(()));
        // Used every 9 s: alive until the absolute lifetime.
        for _ in 0..2 {
            tokio::time::advance(Duration::from_secs(9)).await;
            assert_eq!(auth.admit(&key, Instant::now()), Ok(()));
        }
        tokio::time::advance(Duration::from_secs(9)).await;
        assert_eq!(auth.admit(&key, Instant::now()), Err(KeyRefusal::Expired));
        assert_eq!(auth.session_keys(), 0);
        // Idle past its idle lifetime.
        let idle = mint_session_key();
        auth.register(
            &idle,
            &device(),
            DeviceToken::new("device-token"),
            Instant::now(),
        );
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(auth.admit(&idle, Instant::now()), Err(KeyRefusal::Expired));
        assert_eq!(
            auth.admit("sk-ahp-never-minted", Instant::now()),
            Err(KeyRefusal::Unknown)
        );
    }

    #[test]
    fn the_key_is_read_from_every_header_an_agent_uses_and_must_agree() {
        let key = |pairs: &[(&str, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.append(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                );
            }
            session_key(&headers)
        };
        assert_eq!(key(&[("authorization", "Bearer k1")]), Ok("k1".to_string()));
        assert_eq!(key(&[("x-api-key", "k1")]), Ok("k1".to_string()));
        assert_eq!(key(&[("x-goog-api-key", "k1")]), Ok("k1".to_string()));
        assert_eq!(
            key(&[("api-key", "k1"), ("x-api-key", "k1")]),
            Ok("k1".to_string())
        );
        assert_eq!(
            key(&[("authorization", "Bearer k1"), ("x-api-key", "k2")]),
            Err(KeyRefusal::Ambiguous)
        );
        assert_eq!(
            key(&[("authorization", "Basic azE6")]),
            Err(KeyRefusal::Unknown)
        );
        assert_eq!(key(&[]), Err(KeyRefusal::Missing));
    }

    struct Directory(bool);

    impl SessionDirectory for Directory {
        fn has_session<'a>(
            &'a self,
            _key: &'a str,
        ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            let held = self.0;
            Box::pin(async move { held })
        }
    }

    /// The route behind the layer, answering the key headers it was given.
    fn behind_the_layer(auth: Arc<ClientAuth>) -> axum::Router {
        axum::Router::new()
            .route(
                "/v1/messages",
                axum::routing::post(|headers: HeaderMap| async move {
                    let mut seen: Vec<String> = headers
                        .iter()
                        .filter(|(name, _)| {
                            *name == header::AUTHORIZATION || KEY_HEADERS.contains(&name.as_str())
                        })
                        .map(|(name, value)| format!("{name}: {}", value.to_str().unwrap_or("?")))
                        .collect();
                    seen.sort();
                    seen.join("\n")
                }),
            )
            .layer(axum::middleware::from_fn_with_state(auth, middleware))
    }

    async fn send(app: &axum::Router, headers: &[(&str, &str)]) -> (StatusCode, String) {
        use tower::ServiceExt as _;
        let mut request = axum::http::Request::post("/v1/messages");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn an_admitted_key_reaches_the_route_in_one_form_and_only_with_a_session() {
        let auth = ClientAuth::new(verifier(), KeyLifetime::default());
        let key = mint_session_key();
        auth.register(
            &key,
            &device(),
            DeviceToken::new("device-token"),
            Instant::now(),
        );
        auth.set_session_directory(Arc::new(Directory(true)));
        let app = behind_the_layer(auth.clone());
        let lower = format!("bearer {key}");
        let spaced = format!("Bearer  {key}");
        let canonical = format!("authorization: Bearer {key}");
        for (what, headers) in [
            (
                "a lower-case scheme",
                vec![("authorization", lower.as_str())],
            ),
            ("two spaces", vec![("authorization", spaced.as_str())]),
            ("x-goog-api-key", vec![("x-goog-api-key", key.as_str())]),
            (
                "a repeated x-api-key",
                vec![("x-api-key", key.as_str()), ("x-api-key", key.as_str())],
            ),
            ("api-key", vec![("api-key", key.as_str())]),
        ] {
            let (status, seen) = send(&app, &headers).await;
            assert_eq!(status, StatusCode::OK, "{what}: {seen}");
            assert_eq!(seen, canonical, "{what}");
        }

        // A key the proxy holds no session for ends, and nothing is served.
        let auth = ClientAuth::new(verifier(), KeyLifetime::default());
        let key = mint_session_key();
        auth.register(
            &key,
            &device(),
            DeviceToken::new("device-token"),
            Instant::now(),
        );
        auth.set_session_directory(Arc::new(Directory(false)));
        let app = behind_the_layer(auth.clone());
        let (status, body) = send(&app, &[("x-api-key", key.as_str())]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert!(body.contains("no_session"), "{body}");
        assert_eq!(auth.session_keys(), 0, "the key ended with its session");
    }
}
