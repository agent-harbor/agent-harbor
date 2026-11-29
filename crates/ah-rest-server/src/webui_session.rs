// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebUI sessions: the cookie sessions a browser holds after a password
//! sign-in, a passkey sign-in or a redeemed one-time link (`specs/WebUI-PRD.md`,
//! WSIGN-AREQ3 to WSIGN-AREQ6; `specs/Self-Hosted-Fleet.md` §3.9 "Session").
//!
//! - **Lasting.** A session's secret is 256 random bits handed to the browser
//!   once; only its SHA-256 digest is kept, in memory and, when the server has a
//!   database, in the `webui_sessions` table ([`WebSessionPersistence`]). The
//!   row is written before the cookie is sent, and the live rows are loaded at
//!   start, so a restart or an upgrade signs no browser out.
//! - **Sliding.** Each use moves the expiry forward by the session's lifetime
//!   ([`SessionLifetimes`]): browser-length, or days with "Keep me signed in".
//!   Requests are answered from memory; the slid expiry is written at most once
//!   a minute per session ([`PERSIST_TOUCH_EVERY_SECS`]) by a background
//!   writer, so a request never waits for the database.
//! - **Revocable.** A sign-out or a password change revokes in the database
//!   first and in memory second, so a failed write leaves the session as it was
//!   rather than one that would come back after a restart.
//! - **Behind TLS.** [`request_origin`] reads `X-Forwarded-Proto` and
//!   `X-Forwarded-For` only from a configured proxy, for the cookie's `Secure`
//!   attribute and for the client address the throttle and the log key on.
//! - **Observable.** [`SignInEvents`] logs one `ah_audit` line per sign-in
//!   outcome and counts them.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use rand::RngCore as _;
use sha2::{Digest as _, Sha256};

use crate::error::ServerError;
use crate::handlers::api_key_session::error as json_error;
use crate::state::AppState;

/// Default idle lifetime of a browser-length session (`webui.session-idle-hours`).
pub const DEFAULT_BROWSER_IDLE: Duration = Duration::from_secs(12 * 60 * 60);
/// Default idle lifetime of a kept session (`webui.keep-signed-in-days`).
pub const DEFAULT_KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A session's slid expiry is written to the database at most this often.
pub const PERSIST_TOUCH_EVERY_SECS: i64 = 60;
/// Expired and revoked rows are deleted this often (and at start).
pub const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);
/// The most live web sessions held at once; a sign-in beyond it is refused
/// with `503`, so a flood of sign-ins cannot grow memory without bound.
pub const MAX_WEB_SESSIONS: usize = crate::data_auth::MAX_OUTSTANDING_UI_SECRETS;

/// How long a session lives without a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLifetimes {
    /// A browser-length session (the cookie has no `Max-Age`).
    pub browser_idle: Duration,
    /// A "Keep me signed in" session (the cookie's `Max-Age`).
    pub kept: Duration,
}

impl Default for SessionLifetimes {
    fn default() -> Self {
        Self {
            browser_idle: DEFAULT_BROWSER_IDLE,
            kept: DEFAULT_KEPT,
        }
    }
}

impl SessionLifetimes {
    /// The lifetime of a session that asked to be kept (`keep`) or not.
    pub fn of(&self, keep: bool) -> Duration {
        if keep { self.kept } else { self.browser_idle }
    }
}

/// The server's web session settings, read from the user configuration at
/// start (`crates/ah-cli/src/webui_sign_in.rs`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebuiSessionConfig {
    pub lifetimes: SessionLifetimes,
    /// Peers whose `X-Forwarded-Proto` and `X-Forwarded-For` are believed
    /// (`webui.trusted-proxies`). Empty: no peer's are.
    pub trusted_proxies: Vec<IpAddr>,
}

/// How a web session was signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSessionMethod {
    Password,
    Passkey,
    /// A one-time link from `ah webui --open` or `--login-url`.
    LoginLink,
}

impl WebSessionMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey => "passkey",
            Self::LoginLink => "login-link",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "password" => Some(Self::Password),
            "passkey" => Some(Self::Passkey),
            "login-link" => Some(Self::LoginLink),
            _ => None,
        }
    }
}

/// What the server knows of a live web session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSessionInfo {
    pub method: WebSessionMethod,
    pub keep_signed_in: bool,
    /// Unix seconds.
    pub expires_at: i64,
}

/// The wall clock the sessions are timed by. Injected so tests can move time.
pub trait Clock: Send + Sync {
    /// The current time in Unix seconds.
    fn now_unix(&self) -> i64;
}

/// The system clock.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or_default()
    }
}

/// Where web sessions are kept across restarts. Errors are messages for the
/// log; they never contain a secret.
#[async_trait::async_trait]
pub trait WebSessionPersistence: Send + Sync {
    async fn insert(&self, row: ah_local_db::WebuiSessionRow) -> Result<(), String>;
    async fn load_live(&self, now: i64) -> Result<Vec<ah_local_db::WebuiSessionRow>, String>;
    async fn touch(&self, digest: &str, last_used_at: i64, expires_at: i64) -> Result<(), String>;
    async fn revoke(&self, digest: &str, now: i64) -> Result<(), String>;
    async fn revoke_all(&self, now: i64) -> Result<(), String>;
    async fn prune(&self, now: i64) -> Result<u64, String>;
}

/// [`WebSessionPersistence`] in the server's own database.
pub struct DatabaseWebSessions(pub Arc<ah_local_db::Database>);

#[async_trait::async_trait]
impl WebSessionPersistence for DatabaseWebSessions {
    async fn insert(&self, row: ah_local_db::WebuiSessionRow) -> Result<(), String> {
        self.store().insert(&row).await.map_err(|error| error.to_string())
    }

    async fn load_live(&self, now: i64) -> Result<Vec<ah_local_db::WebuiSessionRow>, String> {
        self.store().load_live(now).await.map_err(|error| error.to_string())
    }

    async fn touch(&self, digest: &str, last_used_at: i64, expires_at: i64) -> Result<(), String> {
        self.store()
            .touch(digest, last_used_at, expires_at)
            .await
            .map_err(|error| error.to_string())
    }

    async fn revoke(&self, digest: &str, now: i64) -> Result<(), String> {
        self.store()
            .revoke(digest, now)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    async fn revoke_all(&self, now: i64) -> Result<(), String> {
        self.store()
            .revoke_all(now)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    async fn prune(&self, now: i64) -> Result<u64, String> {
        self.store().prune(now).await.map_err(|error| error.to_string())
    }
}

impl DatabaseWebSessions {
    fn store(&self) -> ah_local_db::WebuiSessionStore<'_> {
        ah_local_db::WebuiSessionStore::new(self.0.pool())
    }
}

/// One live session in memory.
#[derive(Debug, Clone, Copy)]
struct Entry {
    method: WebSessionMethod,
    keep: bool,
    expires_at: i64,
    /// When the expiry was last written to the database (Unix seconds).
    persisted_at: i64,
}

impl Entry {
    fn info(&self) -> WebSessionInfo {
        WebSessionInfo {
            method: self.method,
            keep_signed_in: self.keep,
            expires_at: self.expires_at,
        }
    }
}

/// A slid expiry for the background writer.
struct Touch {
    digest: [u8; 32],
    last_used_at: i64,
    expires_at: i64,
}

struct Attached {
    store: Arc<dyn WebSessionPersistence>,
    touches: tokio::sync::mpsc::UnboundedSender<Touch>,
}

/// The live web sessions, in memory, backed by a [`WebSessionPersistence`]
/// once [`Self::attach`] has run.
pub struct WebSessions {
    entries: Mutex<HashMap<[u8; 32], Entry>>,
    attached: OnceLock<Attached>,
    /// Serializes a mint's write-then-add with [`Self::revoke_all`], so a
    /// revocation can never fall between them (a session added after its row
    /// was revoked would live on in memory), and keeps the count of live
    /// sessions under [`MAX_WEB_SESSIONS`] across concurrent mints.
    mint_gate: tokio::sync::Mutex<()>,
    /// Bumped by every [`Self::revoke_all`]. A sign-in reads it before it
    /// checks a credential ([`Self::generation`]) and mints only if it is
    /// unchanged, so a sign-in that proved the old password cannot mint a
    /// session after the password changed.
    generation: std::sync::atomic::AtomicU64,
    clock: Arc<dyn Clock>,
    config: WebuiSessionConfig,
}

impl std::fmt::Debug for WebSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSessions")
            .field(
                "live",
                &self.entries.lock().map(|map| map.len()).unwrap_or_default(),
            )
            .field("persisted", &self.attached.get().is_some())
            .finish()
    }
}

impl Default for WebSessions {
    fn default() -> Self {
        Self::new(WebuiSessionConfig::default(), Arc::new(SystemClock))
    }
}

impl WebSessions {
    pub fn new(config: WebuiSessionConfig, clock: Arc<dyn Clock>) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            attached: OnceLock::new(),
            mint_gate: tokio::sync::Mutex::new(()),
            generation: std::sync::atomic::AtomicU64::new(0),
            clock,
            config,
        }
    }

    pub fn config(&self) -> &WebuiSessionConfig {
        &self.config
    }

    /// Keep sessions in `store` from now on: prune it, load its live sessions
    /// into memory, and start the background writer and the hourly prune.
    /// Returns how many sessions were loaded. Call once, from the runtime;
    /// a second call is refused.
    ///
    /// The store is attached even when loading fails, so that a sign-in then
    /// fails visibly (`503`) instead of minting a session that would not last.
    pub async fn attach(&self, store: Arc<dyn WebSessionPersistence>) -> Result<usize, String> {
        let (touches, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.attached
            .set(Attached {
                store: Arc::clone(&store),
                touches,
            })
            .map_err(|_| "the web session store is already attached".to_string())?;
        tokio::spawn(write_behind(
            Arc::clone(&store),
            Arc::clone(&self.clock),
            receiver,
        ));

        let now = self.clock.now_unix();
        // Nothing is live in memory yet, so every expired row can go.
        if let Err(error) = store.prune(now).await {
            tracing::warn!(error = %error, "could not prune expired WebUI sessions");
        }
        let rows = store.load_live(now).await?;
        let mut loaded = 0;
        let mut entries = self.lock().map_err(|error| error.to_string())?;
        for row in rows {
            let (Some(digest), Some(method)) = (
                parse_digest(&row.secret_digest),
                WebSessionMethod::parse(&row.method),
            ) else {
                tracing::warn!("skipped a malformed WebUI session row");
                continue;
            };
            if entries.len() >= MAX_WEB_SESSIONS {
                break;
            }
            entries.insert(
                digest,
                Entry {
                    method,
                    keep: row.keep_signed_in,
                    expires_at: row.expires_at,
                    persisted_at: now,
                },
            );
            loaded += 1;
        }
        Ok(loaded)
    }

    /// The revocation generation a sign-in passes to [`Self::open_if_current`].
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Mint a session signed in by `method`, kept (`keep`) or browser-length.
    /// The returned secret is the only copy; callers must never log it. With a
    /// store attached, the row is written first, and a failed write is `503`
    /// with no session.
    pub async fn open(
        &self,
        method: WebSessionMethod,
        keep: bool,
    ) -> Result<(String, WebSessionInfo), ServerError> {
        self.open_if_current(method, keep, None).await
    }

    /// [`Self::open`], refused (`401`, the credential no longer holds) when
    /// `generation` is given and every session was revoked since it was read.
    pub async fn open_if_current(
        &self,
        method: WebSessionMethod,
        keep: bool,
        generation: Option<u64>,
    ) -> Result<(String, WebSessionInfo), ServerError> {
        let _gate = self.mint_gate.lock().await;
        if generation.is_some_and(|generation| generation != self.generation()) {
            return Err(ServerError::DataAuthRequired(
                "the WebUI password changed during the sign-in; sign in again".to_string(),
            ));
        }
        let mut raw = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let digest = digest(&secret);
        let now = self.clock.now_unix();
        let entry = Entry {
            method,
            keep,
            expires_at: now.saturating_add(lifetime_secs(self.config.lifetimes.of(keep))),
            persisted_at: now,
        };
        {
            let mut entries = self.lock()?;
            entries.retain(|_, entry| entry.expires_at > now);
            if entries.len() >= MAX_WEB_SESSIONS {
                return Err(ServerError::ServiceUnavailable(
                    "too many WebUI sessions; retry after some expire".to_string(),
                ));
            }
        }
        if let Some(attached) = self.attached.get() {
            let row = ah_local_db::WebuiSessionRow {
                secret_digest: hex::encode(digest),
                method: method.as_str().to_string(),
                keep_signed_in: keep,
                created_at: now,
                last_used_at: now,
                expires_at: entry.expires_at,
            };
            attached.store.insert(row).await.map_err(|error| {
                tracing::error!(error = %error, "could not record a WebUI session");
                ServerError::ServiceUnavailable(
                    "the WebUI session could not be recorded; try again".to_string(),
                )
            })?;
        }
        self.lock()?.insert(digest, entry);
        Ok((secret, entry.info()))
    }

    /// The session `secret` names, when it is live, after sliding its expiry
    /// for this use. `None` for an unknown, expired or revoked secret.
    pub fn authenticate(&self, secret: &str) -> Option<([u8; 32], WebSessionInfo)> {
        let digest = digest(secret);
        let now = self.clock.now_unix();
        let mut entries = self.entries.lock().ok()?;
        let entry = entries.get_mut(&digest)?;
        if entry.expires_at <= now {
            entries.remove(&digest);
            return None;
        }
        entry.expires_at = now.saturating_add(lifetime_secs(self.config.lifetimes.of(entry.keep)));
        if now.saturating_sub(entry.persisted_at) >= PERSIST_TOUCH_EVERY_SECS {
            if let Some(attached) = self.attached.get() {
                // A send fails only once the writer is gone (the runtime is
                // shutting down); the next start loads the last written expiry.
                let _ = attached.touches.send(Touch {
                    digest,
                    last_used_at: now,
                    expires_at: entry.expires_at,
                });
            }
            entry.persisted_at = now;
        }
        Some((digest, entry.info()))
    }

    /// End the session `secret` names. Returns whether it was live. With a
    /// store attached, the revocation is written before the session leaves
    /// memory, so a failed write leaves it signed in rather than half-revoked.
    pub async fn revoke(&self, secret: &str) -> Result<bool, ServerError> {
        let digest = digest(secret);
        if let Some(attached) = self.attached.get() {
            attached
                .store
                .revoke(&hex::encode(digest), self.clock.now_unix())
                .await
                .map_err(revocation_failed)?;
        }
        Ok(self.lock()?.remove(&digest).is_some())
    }

    /// End every web session. Returns how many were live in memory.
    pub async fn revoke_all(&self) -> Result<usize, ServerError> {
        let _gate = self.mint_gate.lock().await;
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(attached) = self.attached.get() {
            attached
                .store
                .revoke_all(self.clock.now_unix())
                .await
                .map_err(revocation_failed)?;
        }
        let mut entries = self.lock()?;
        let count = entries.len();
        entries.clear();
        Ok(count)
    }

    /// How many sessions are live.
    pub fn live(&self) -> usize {
        let now = self.clock.now_unix();
        self.entries
            .lock()
            .map(|entries| entries.values().filter(|entry| entry.expires_at > now).count())
            .unwrap_or_default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<[u8; 32], Entry>>, ServerError> {
        self.entries
            .lock()
            .map_err(|_| ServerError::Internal("the WebUI session store is poisoned".to_string()))
    }
}

fn revocation_failed(error: String) -> ServerError {
    tracing::error!(error = %error, "could not record a WebUI session revocation");
    ServerError::ServiceUnavailable("the sign-out could not be recorded; try again".to_string())
}

/// Write slid expiries as they come, and prune once an hour, until the
/// sessions are dropped (the sender closes).
async fn write_behind(
    store: Arc<dyn WebSessionPersistence>,
    clock: Arc<dyn Clock>,
    mut touches: tokio::sync::mpsc::UnboundedReceiver<Touch>,
) {
    let mut prune = tokio::time::interval(PRUNE_EVERY);
    prune.tick().await; // The first tick is immediate; `attach` pruned already.
    loop {
        tokio::select! {
            touch = touches.recv() => {
                let Some(touch) = touch else { return };
                if let Err(error) = store
                    .touch(&hex::encode(touch.digest), touch.last_used_at, touch.expires_at)
                    .await
                {
                    tracing::warn!(error = %error, "could not record a WebUI session's use");
                }
            }
            _ = prune.tick() => {
                // Memory can be up to a minute ahead of a row's expiry (uses are
                // written at most once a minute), so a row is deleted only once
                // that minute has passed too: a session still live in memory keeps
                // its row.
                let horizon = clock.now_unix().saturating_sub(2 * PERSIST_TOUCH_EVERY_SECS);
                if let Err(error) = store.prune(horizon).await {
                    tracing::warn!(error = %error, "could not prune expired WebUI sessions");
                }
            }
        }
    }
}

fn lifetime_secs(lifetime: Duration) -> i64 {
    i64::try_from(lifetime.as_secs()).unwrap_or(i64::MAX)
}

/// The SHA-256 digest a session is known by.
pub fn digest(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn parse_digest(text: &str) -> Option<[u8; 32]> {
    hex::decode(text).ok()?.try_into().ok()
}

/// What the server believes about where a request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestOrigin {
    /// The request reached the server's front end over HTTPS.
    pub https: bool,
    /// The client's address: the socket peer, or, behind a trusted proxy, the
    /// address that proxy appended. `None` when unknown.
    pub client: Option<IpAddr>,
}

impl RequestOrigin {
    /// The client address as the log shows it.
    pub fn client_label(&self) -> String {
        self.client.map_or_else(|| "unknown".to_string(), |client| client.to_string())
    }
}

/// Where a request from socket peer `peer` with `headers` came from.
///
/// `X-Forwarded-Proto` and `X-Forwarded-For` are read only when `peer` is one
/// of `trusted` (WSIGN-AREQ5), and only their last entry, which is the one
/// that proxy wrote: entries before it are whatever the client sent
/// (<https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/X-Forwarded-For#security_and_privacy_concerns>).
/// A request on the server's own TLS listener (`--rest-tls-dir`) is `https`;
/// any other request is `http`.
pub fn request_origin(
    peer: Option<IpAddr>,
    headers: &HeaderMap,
    trusted: &[IpAddr],
) -> RequestOrigin {
    let peer = peer.map(|peer| peer.to_canonical());
    let proxied = peer.is_some_and(|peer| trusted.iter().any(|proxy| proxy.to_canonical() == peer));
    if !proxied {
        return RequestOrigin {
            // A request on this server's own TLS listener is HTTPS.
            https: crate::tls_serve::arrived_over_tls(headers),
            client: peer,
        };
    }
    let https = last_entry(headers, "x-forwarded-proto")
        .is_some_and(|proto| proto.eq_ignore_ascii_case("https"));
    let client = last_entry(headers, "x-forwarded-for")
        .and_then(|entry| {
            let address = forwarded_address(&entry);
            if address.is_none() {
                tracing::warn!(entry = %entry, "an X-Forwarded-For entry from a trusted proxy is not an address");
            }
            address
        })
        .map(|client| client.to_canonical())
        .or(peer);
    RequestOrigin { https, client }
}

/// The address in an `X-Forwarded-For` entry: `192.0.2.5`, `2001:db8::1`,
/// or either with a port (`192.0.2.5:1234`, `[2001:db8::1]:443`), which some
/// proxies append.
fn forwarded_address(entry: &str) -> Option<IpAddr> {
    if let Ok(address) = entry.parse::<IpAddr>() {
        return Some(address);
    }
    if let Ok(socket) = entry.parse::<SocketAddr>() {
        return Some(socket.ip());
    }
    entry.strip_prefix('[')?.strip_suffix(']')?.parse().ok()
}

/// The last comma-separated entry of the last instance of header `name`.
/// A value that is not visible ASCII has no usable entry.
fn last_entry(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get_all(name).iter().next_back()?.to_str().ok()?;
    let entry = value.rsplit(',').next()?.trim();
    (!entry.is_empty()).then(|| entry.to_string())
}

/// The `Set-Cookie` value that hands a web session to the browser: `HttpOnly`
/// (no script reads it), `SameSite=Strict` (no cross-site request carries it),
/// `Max-Age` only for a kept session (otherwise it ends with the browser), and
/// `Secure` when the request came over HTTPS.
pub fn session_cookie(
    secret: &str,
    max_age: Option<Duration>,
    secure: bool,
) -> Result<HeaderValue, ServerError> {
    let mut cookie = format!(
        "{}={secret}; HttpOnly; SameSite=Strict; Path=/",
        crate::data_auth::UI_SESSION_COOKIE
    );
    if let Some(max_age) = max_age {
        cookie.push_str(&format!("; Max-Age={}", max_age.as_secs()));
    }
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .map_err(|_| ServerError::Internal("the session cookie is not a header value".into()))
}

/// The `Set-Cookie` value that removes the session cookie.
pub fn cleared_cookie(secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure}",
        crate::data_auth::UI_SESSION_COOKIE
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("ah_ui_session=; Path=/; Max-Age=0"))
}

/// What a sign-in route was used for, as the log and the counters name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInMethod {
    Password,
    Passkey,
    LoginLink,
    SignOut,
}

impl SignInMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey => "passkey",
            Self::LoginLink => "login-link",
            Self::SignOut => "sign-out",
        }
    }
}

/// How a sign-in attempt ended (WSIGN-AREQ6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInOutcome {
    SignedIn,
    /// The password was right and a passkey must follow.
    PasskeyPending,
    WrongPassword,
    PasswordNotSet,
    /// The address must wait this many whole seconds.
    Throttled {
        retry_after_s: u64,
    },
    WrongPasskey,
    CrossSite,
    NotOffered,
    InvalidLink,
    SignedOut,
    /// A sign-out with no live session to end.
    NotSignedIn,
    Error,
}

impl SignInOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignedIn => "signed_in",
            Self::PasskeyPending => "passkey_pending",
            Self::WrongPassword => "wrong_password",
            Self::PasswordNotSet => "password_not_set",
            Self::Throttled { .. } => "throttled",
            Self::WrongPasskey => "wrong_passkey",
            Self::CrossSite => "cross_site",
            Self::NotOffered => "not_offered",
            Self::InvalidLink => "invalid_link",
            Self::SignedOut => "signed_out",
            Self::NotSignedIn => "not_signed_in",
            Self::Error => "error",
        }
    }
}

/// The sign-in log and its counters.
#[derive(Debug)]
pub struct SignInEvents {
    since: i64,
    counts: Mutex<BTreeMap<String, u64>>,
}

impl Default for SignInEvents {
    fn default() -> Self {
        Self {
            since: SystemClock.now_unix(),
            counts: Mutex::new(BTreeMap::new()),
        }
    }
}

impl SignInEvents {
    /// Log `outcome` of `method` from `origin`'s client, at `info` on the
    /// `ah_audit` target, and count it. The line holds no password, secret,
    /// ticket, challenge or digest: only these fields.
    pub fn record(&self, method: SignInMethod, outcome: SignInOutcome, origin: &RequestOrigin) {
        let client = origin.client_label();
        match outcome {
            SignInOutcome::Throttled { retry_after_s } => tracing::info!(
                target: "ah_audit",
                event = "webui_sign_in",
                method = method.as_str(),
                outcome = outcome.as_str(),
                client = %client,
                retry_after_s,
                "WebUI sign-in: {} {}", method.as_str(), outcome.as_str()
            ),
            _ => tracing::info!(
                target: "ah_audit",
                event = "webui_sign_in",
                method = method.as_str(),
                outcome = outcome.as_str(),
                client = %client,
                "WebUI sign-in: {} {}", method.as_str(), outcome.as_str()
            ),
        }
        if let Ok(mut counts) = self.counts.lock() {
            *counts.entry(format!("{}.{}", method.as_str(), outcome.as_str())).or_default() += 1;
        }
    }

    /// When counting started (Unix seconds), and each `"<method>.<outcome>"`
    /// count since.
    pub fn snapshot(&self) -> (i64, BTreeMap<String, u64>) {
        let counts = self.counts.lock().map(|counts| counts.clone()).unwrap_or_default();
        (self.since, counts)
    }
}

/// `GET /api/v1/auth/webui/session`.
pub const SESSION_PATH: &str = "/api/v1/auth/webui/session";
/// `POST /api/v1/auth/webui/sign-out`.
pub const SIGN_OUT_PATH: &str = "/api/v1/auth/webui/sign-out";
/// `GET /api/v1/auth/webui/sign-in/stats`.
pub const SIGN_IN_STATS_PATH: &str = "/api/v1/auth/webui/sign-in/stats";

/// Mint a web session for a sign-in that passed, and the `204` that hands it
/// to the browser, with `Cache-Control: no-store` and no referrer.
pub(crate) async fn signed_in_response(
    ui_auth: &crate::data_auth::UiAuth,
    method: WebSessionMethod,
    keep: bool,
    origin: &RequestOrigin,
    generation: u64,
) -> Result<Response, ServerError> {
    let sessions = ui_auth.web_sessions();
    let (secret, _) = sessions.open_if_current(method, keep, Some(generation)).await?;
    let max_age = keep.then(|| sessions.config().lifetimes.kept);
    let cookie = session_cookie(&secret, max_age, origin.https)?;
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers = response.headers_mut();
    headers.insert(header::SET_COOKIE, cookie);
    no_store(headers);
    Ok(response)
}

fn no_store(headers: &mut HeaderMap) {
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

fn origin_of(
    state: &AppState,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
) -> RequestOrigin {
    request_origin(
        peer.map(|ConnectInfo(addr)| addr.ip()),
        headers,
        &state.ui_auth.web_sessions().config().trusted_proxies,
    )
}

fn not_signed_in() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "not_signed_in",
        "this browser is not signed in",
    )
}

/// `GET /api/v1/auth/webui/session`: the cookie's live web session, as
/// `{"method", "keepSignedIn", "expiresAt"}`, or `401`. A kept session's
/// cookie is re-sent with its full `Max-Age`, so the browser's copy slides
/// with the server's (WSIGN-AREQ4). The WebUI calls it once per page load.
pub async fn session(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Response {
    let Some(secret) = crate::data_auth::ui_session_cookie(&headers) else {
        return not_signed_in();
    };
    if !crate::webui_password::sign_in_fetch_is_allowed(&headers) {
        return not_signed_in();
    }
    let sessions = state.ui_auth.web_sessions();
    let Some((_, info)) = sessions.authenticate(secret) else {
        return not_signed_in();
    };
    let mut response = Json(serde_json::json!({
        "method": info.method.as_str(),
        "keepSignedIn": info.keep_signed_in,
        "expiresAt": info.expires_at,
    }))
    .into_response();
    if info.keep_signed_in {
        let origin = origin_of(&state, peer, &headers);
        match session_cookie(secret, Some(sessions.config().lifetimes.kept), origin.https) {
            Ok(cookie) => {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            Err(error) => return error.into_response(),
        }
    }
    no_store(response.headers_mut());
    response
}

/// `POST /api/v1/auth/webui/sign-out`: revoke the cookie's web session (in the
/// database first) and clear the cookie. Only the WebUI's own page may ask:
/// the request must carry `Sec-Fetch-Site: same-origin`, so neither another
/// site nor a typed address can sign the user out.
pub async fn sign_out(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
) -> Response {
    let origin = origin_of(&state, peer, &headers);
    let events = state.ui_auth.sign_in_events();
    let same_origin =
        headers.get("sec-fetch-site").and_then(|value| value.to_str().ok()) == Some("same-origin");
    if !same_origin {
        events.record(SignInMethod::SignOut, SignInOutcome::CrossSite, &origin);
        return json_error(
            StatusCode::FORBIDDEN,
            "cross_site_sign_out",
            "a sign-out must come from the WebUI's own page",
        );
    }
    let Some(secret) = crate::data_auth::ui_session_cookie(&headers) else {
        events.record(SignInMethod::SignOut, SignInOutcome::NotSignedIn, &origin);
        return not_signed_in();
    };
    match state.ui_auth.web_sessions().revoke(secret).await {
        Ok(false) => {
            events.record(SignInMethod::SignOut, SignInOutcome::NotSignedIn, &origin);
            let mut response = not_signed_in();
            response.headers_mut().insert(header::SET_COOKIE, cleared_cookie(origin.https));
            return response;
        }
        Ok(true) => {}
        Err(error) => {
            events.record(SignInMethod::SignOut, SignInOutcome::Error, &origin);
            return error.into_response();
        }
    }
    events.record(SignInMethod::SignOut, SignInOutcome::SignedOut, &origin);
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(header::SET_COOKIE, cleared_cookie(origin.https));
    no_store(response.headers_mut());
    response
}

/// `GET /api/v1/auth/webui/sign-in/stats`: the sign-in counters, for the
/// owner: a live web session's cookie, or, on a server with REST
/// authentication, an `Authorization` credential (the tenant middleware has
/// validated it by the time this runs). A server without REST authentication
/// validates no header, so there only a web session counts.
pub async fn sign_in_stats(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let header_credential = headers.contains_key(header::AUTHORIZATION)
        && matches!(
            state.config.deployment_mode,
            crate::config::DeploymentMode::SingleUser
        )
        && crate::auth::AuthConfig::from_server_config(&state.config).requires_auth();
    let session = crate::data_auth::ui_session_cookie(&headers)
        .filter(|_| crate::webui_password::sign_in_fetch_is_allowed(&headers))
        .is_some_and(|secret| state.ui_auth.authenticate_browser_session(secret));
    if !header_credential && !session {
        return not_signed_in();
    }
    let (since, counts) = state.ui_auth.sign_in_events().snapshot();
    Json(serde_json::json!({"since": since, "counts": counts})).into_response()
}

#[cfg(test)]
mod tests {
    //! Unit tests of the session table, timed by an injected clock, and of how
    //! a request's origin is read. The database side is exercised for real by
    //! `tests/webui_sessions.rs`; here a recording store stands in for it,
    //! because the question is what the table asks the store to do and when.

    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct TestClock(AtomicI64);

    impl Clock for TestClock {
        fn now_unix(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct Recorded {
        rows: Mutex<HashMap<String, ah_local_db::WebuiSessionRow>>,
        touches: Mutex<Vec<(String, i64, i64)>>,
        fail_inserts: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl WebSessionPersistence for Recorded {
        async fn insert(&self, row: ah_local_db::WebuiSessionRow) -> Result<(), String> {
            if self.fail_inserts.load(Ordering::SeqCst) {
                return Err("refused".to_string());
            }
            self.rows.lock().unwrap().insert(row.secret_digest.clone(), row);
            Ok(())
        }
        async fn load_live(&self, now: i64) -> Result<Vec<ah_local_db::WebuiSessionRow>, String> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .values()
                .filter(|r| r.expires_at > now)
                .cloned()
                .collect())
        }
        async fn touch(&self, digest: &str, last: i64, expires: i64) -> Result<(), String> {
            self.touches.lock().unwrap().push((digest.to_string(), last, expires));
            Ok(())
        }
        async fn revoke(&self, digest: &str, _: i64) -> Result<(), String> {
            self.rows.lock().unwrap().remove(digest);
            Ok(())
        }
        async fn revoke_all(&self, _: i64) -> Result<(), String> {
            self.rows.lock().unwrap().clear();
            Ok(())
        }
        async fn prune(&self, _: i64) -> Result<u64, String> {
            Ok(0)
        }
    }

    const START: i64 = 1_762_400_000;

    /// Wait until `store` has seen `count` touches, or half a second passes:
    /// long enough for the writer task to drain its queue on any runtime.
    async fn settle(store: &Recorded, count: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        while store.touches.lock().unwrap().len() < count && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn sessions(clock: &Arc<TestClock>) -> WebSessions {
        let lifetimes = SessionLifetimes {
            browser_idle: Duration::from_secs(3600),
            kept: Duration::from_secs(86_400),
        };
        WebSessions::new(
            WebuiSessionConfig {
                lifetimes,
                trusted_proxies: Vec::new(),
            },
            Arc::clone(clock) as Arc<dyn Clock>,
        )
    }

    #[tokio::test]
    async fn webui_session_slides_on_use() {
        let clock = Arc::new(TestClock(AtomicI64::new(START)));
        let store = Arc::new(Recorded::default());
        let sessions = sessions(&clock);
        sessions
            .attach(Arc::clone(&store) as Arc<dyn WebSessionPersistence>)
            .await
            .unwrap();

        let (browser, info) = sessions.open(WebSessionMethod::Password, false).await.unwrap();
        assert_eq!(info.expires_at, START + 3600);
        let (kept, info) = sessions.open(WebSessionMethod::Passkey, true).await.unwrap();
        assert_eq!(info.expires_at, START + 86_400);

        // Used just before its idle hour ends, the browser session lives on.
        clock.0.store(START + 3599, Ordering::SeqCst);
        let (_, info) = sessions.authenticate(&browser).expect("live before the hour");
        assert_eq!(
            info.expires_at,
            START + 3599 + 3600,
            "the use slid the expiry"
        );
        clock.0.store(START + 3599 + 3599, Ordering::SeqCst);
        assert!(
            sessions.authenticate(&browser).is_some(),
            "still live: it slid"
        );
        // Left idle a whole hour, it ends.
        clock.0.store(START + 3599 + 3599 + 3600, Ordering::SeqCst);
        assert!(
            sessions.authenticate(&browser).is_none(),
            "idle an hour: gone"
        );
        assert!(sessions.authenticate(&browser).is_none(), "and stays gone");

        // The kept session outlives that hour and slides by a day.
        let now = START + 3599 + 3599 + 3600;
        assert!(now < START + 86_400);
        let (_, info) = sessions.authenticate(&kept).expect("kept session lives");
        assert!(info.keep_signed_in);
        assert_eq!(info.expires_at, now + 86_400);

        // Uses are written at most once a minute per session. The writer is a
        // task of its own, so give it real time to drain what was sent.
        settle(&store, usize::MAX).await;
        let before = store.touches.lock().unwrap().len();
        assert!(sessions.authenticate(&kept).is_some());
        clock.0.store(now + 30, Ordering::SeqCst);
        assert!(sessions.authenticate(&kept).is_some());
        settle(&store, before + 1).await;
        assert_eq!(
            store.touches.lock().unwrap().len(),
            before,
            "no write within the minute"
        );
        clock.0.store(now + 61, Ordering::SeqCst);
        assert!(sessions.authenticate(&kept).is_some());
        settle(&store, before + 1).await;
        let touches = store.touches.lock().unwrap();
        assert_eq!(touches.len(), before + 1, "one write after the minute");
        assert_eq!(touches.last().unwrap().2, now + 61 + 86_400);
    }

    #[tokio::test]
    async fn a_failed_write_mints_nothing() {
        let clock = Arc::new(TestClock(AtomicI64::new(START)));
        let store = Arc::new(Recorded::default());
        store.fail_inserts.store(true, Ordering::SeqCst);
        let sessions = sessions(&clock);
        sessions
            .attach(Arc::clone(&store) as Arc<dyn WebSessionPersistence>)
            .await
            .unwrap();
        assert!(matches!(
            sessions.open(WebSessionMethod::Password, false).await,
            Err(ServerError::ServiceUnavailable(_))
        ));
        assert_eq!(sessions.live(), 0);
    }

    #[tokio::test]
    async fn attach_loads_what_an_earlier_server_wrote() {
        let clock = Arc::new(TestClock(AtomicI64::new(START)));
        let store = Arc::new(Recorded::default());
        let first = sessions(&clock);
        first
            .attach(Arc::clone(&store) as Arc<dyn WebSessionPersistence>)
            .await
            .unwrap();
        let (secret, _) = first.open(WebSessionMethod::LoginLink, false).await.unwrap();
        let (revoked, _) = first.open(WebSessionMethod::Password, true).await.unwrap();
        assert!(first.revoke(&revoked).await.unwrap());
        assert!(
            !first.revoke(&revoked).await.unwrap(),
            "revoking twice finds nothing"
        );

        let second = sessions(&clock);
        assert_eq!(
            second
                .attach(Arc::clone(&store) as Arc<dyn WebSessionPersistence>)
                .await
                .unwrap(),
            1
        );
        let (_, info) = second.authenticate(&secret).expect("loaded");
        assert_eq!(info.method, WebSessionMethod::LoginLink);
        assert!(second.authenticate(&revoked).is_none());
        assert_eq!(second.revoke_all().await.unwrap(), 1);
        assert!(second.authenticate(&secret).is_none());
    }

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn forwarding_headers_count_only_from_a_trusted_proxy() {
        let proxy: IpAddr = "127.0.0.1".parse().unwrap();
        let client: IpAddr = "192.0.2.5".parse().unwrap();
        let forwarded = headers(&[
            ("x-forwarded-proto", "https"),
            ("x-forwarded-for", "192.0.2.5"),
        ]);

        let untrusted = request_origin(Some(proxy), &forwarded, &[]);
        assert_eq!(
            untrusted,
            RequestOrigin {
                https: false,
                client: Some(proxy)
            }
        );

        let trusted = request_origin(Some(proxy), &forwarded, &[proxy]);
        assert_eq!(
            trusted,
            RequestOrigin {
                https: true,
                client: Some(client)
            }
        );

        // The last entry is the proxy's; the client's own entries come first.
        let spoofed = headers(&[
            ("x-forwarded-proto", "https, http"),
            ("x-forwarded-for", "10.9.9.9, 192.0.2.5"),
        ]);
        assert_eq!(
            request_origin(Some(proxy), &spoofed, &[proxy]),
            RequestOrigin {
                https: false,
                client: Some(client)
            }
        );

        // A port, as some proxies add it, is not part of the address.
        for entry in ["192.0.2.5:1234", "[192.0.2.5]"] {
            let mut ported = HeaderMap::new();
            ported.insert("x-forwarded-for", HeaderValue::from_str(entry).unwrap());
            assert_eq!(
                request_origin(Some(proxy), &ported, &[proxy]).client,
                Some(client),
                "{entry}"
            );
        }
        let mut v6 = HeaderMap::new();
        v6.insert(
            "x-forwarded-for",
            HeaderValue::from_static("[2001:db8::1]:443"),
        );
        assert_eq!(
            request_origin(Some(proxy), &v6, &[proxy]).client,
            Some("2001:db8::1".parse().unwrap())
        );

        // A garbled entry leaves the peer.
        let garbled = headers(&[("x-forwarded-for", "not-an-address")]);
        assert_eq!(
            request_origin(Some(proxy), &garbled, &[proxy]).client,
            Some(proxy)
        );

        // An IPv4-mapped peer matches its IPv4 proxy entry.
        let mapped: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        assert!(request_origin(Some(mapped), &forwarded, &[proxy]).https);

        assert_eq!(request_origin(None, &forwarded, &[proxy]).client, None);
    }

    #[test]
    fn cookies_carry_max_age_and_secure_only_when_asked() {
        let browser = session_cookie("s", None, false).unwrap();
        assert_eq!(
            browser.to_str().unwrap(),
            "ah_ui_session=s; HttpOnly; SameSite=Strict; Path=/"
        );
        let kept = session_cookie("s", Some(Duration::from_secs(60)), true).unwrap();
        assert_eq!(
            kept.to_str().unwrap(),
            "ah_ui_session=s; HttpOnly; SameSite=Strict; Path=/; Max-Age=60; Secure"
        );
        assert!(cleared_cookie(false).to_str().unwrap().contains("Max-Age=0"));
    }
}
