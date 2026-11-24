// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Renewing a stored session (Self-Hosted-Fleet.md §3.5, CLI/login.md).
//!
//! A REST-backed command authenticating with the session `ah login` stored
//! renews it when the access token is known to be expired, or when the server
//! answers `401`: [`StoredSessionRenewal`] is the
//! [`ah_rest_client::CredentialRenewal`] the command's client is built with.
//! The refresh endpoint depends on how the session was obtained
//! ([`SessionKind`]):
//!
//! - an OSS API-key session (Self-Hosted-Fleet.md §3.1) is renewed through
//!   the `refresh_token` grant, `POST /api/v1/auth/token`
//!   (RFC 6749 §6, <https://www.rfc-editor.org/rfc/rfc6749#section-6>);
//! - a hosted platform session through `POST /api/v1/auth/refresh`;
//! - a session stored before the kind was recorded tries the platform
//!   endpoint and falls back to the OSS grant when the server does not serve
//!   it.
//!
//! The new pair replaces the old one in the session store atomically (the
//! store's write-then-rename) and under the store's lock, re-reading the
//! store first, so concurrent commands neither lose each other's sessions nor
//! spend one refresh token twice. A refused refresh fails with a message that
//! tells the user to run `ah login`.
//!
//! A **user login** (`specs/Hub-User-Login.md` HUL-AREQ4,
//! [`StoredSessionRenewal::for_user_login`]) renews through the same grant;
//! its `ahul_` refresh token rotates on every use. When the hub refuses the
//! refresh because the login ended (`login_revoked`, `login_expired`, or
//! `invalid_grant` for a token it no longer knows), the login is marked
//! ended in the store and the renewal fails with
//! [`ah_rest_client::user_login_ended_message`], which the CLI turns into exit
//! code 3 and the daemon's pool into `login_required`. A marked login is
//! never presented again: renewing it fails at once, without a request.

use std::path::PathBuf;
use std::time::Duration;

use ah_rest_client::{AuthMethod, CredentialRenewal};
use serde::Deserialize;

use crate::login::session::{EndedLogin, SessionEntry, SessionKind, SessionStore};

/// `POST` path of the OSS `refresh_token` grant.
pub const OSS_TOKEN_PATH: &str = "/api/v1/auth/token";

/// The hub's answers to a user login's refresh that mean the login is over
/// (`specs/REST-Service/API.md` § "Hub user login"): revoked, past its
/// lifetime, or a refresh token the hub no longer accepts.
const LOGIN_ENDED_CODES: &[&str] = &["login_revoked", "login_expired", "invalid_grant"];

/// Bound on one refresh request.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

/// Renews the session stored for one server.
#[derive(Clone)]
pub struct StoredSessionRenewal {
    /// The server URL the session is stored under.
    server: String,
    /// The credentials directory holding the session store.
    credentials_dir: PathBuf,
    /// How the user names the server (`--server` value), for the `ah login`
    /// hint of a refusal.
    login_hint: String,
    /// Which stored session this renews: the server's session (`false`) or
    /// its user login (`true`, [`SessionStore::user_login_for_url`]).
    user_login: bool,
}

impl std::fmt::Debug for StoredSessionRenewal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredSessionRenewal")
            .field("server", &self.server)
            .field("user_login", &self.user_login)
            .finish_non_exhaustive()
    }
}

/// The token pair a refresh produced.
struct RenewedPair {
    access_token: String,
    refresh_token: String,
    expires_in: Option<i64>,
}

/// Why a refresh produced no pair.
enum RefreshFailure {
    /// The server refused the refresh token (expired, revoked, unknown):
    /// why, and the server's error code when it named a known one.
    Refused(String, Option<String>),
    /// The server does not serve this refresh endpoint.
    NotServed,
    /// Anything else: transport, a server error, an undecodable answer.
    Failed(String),
}

impl StoredSessionRenewal {
    pub fn new(server: String, credentials_dir: PathBuf, login_hint: String) -> Self {
        Self {
            server,
            credentials_dir,
            login_hint,
            user_login: false,
        }
    }

    /// Renews the **user login** stored for `server` (HUL-AREQ4) rather than
    /// its session.
    pub fn for_user_login(server: String, credentials_dir: PathBuf, login_hint: String) -> Self {
        Self {
            user_login: true,
            ..Self::new(server, credentials_dir, login_hint)
        }
    }

    /// The sentence a failed renewal ends with.
    fn sign_in_again(&self, reason: &str) -> String {
        format!(
            "the stored session for {} could not be renewed ({reason}); run `ah login --server {}` \
             to sign in again",
            self.server, self.login_hint
        )
    }

    /// Renew the stored session and return the new access token.
    ///
    /// `rejected` is the access token the server just refused (or the one
    /// known to be expired): when the store already holds a different,
    /// unexpired token, another command renewed it meanwhile and that token is
    /// returned without spending the refresh token again.
    ///
    /// The refresh and the store write run on a detached task: once the
    /// server has rotated the refresh token, the new pair must reach the
    /// store even if the caller's future is dropped (the attach timeout of
    /// `session view`, a `select!`), or the user would be left holding a spent
    /// refresh token.
    pub async fn renew_access_token(&self, rejected: Option<&str>) -> Result<String, String> {
        let this = self.clone();
        let rejected = rejected.map(str::to_owned);
        tokio::spawn(async move { this.renew_detached(rejected.as_deref()).await })
            .await
            .map_err(|err| self.sign_in_again(&format!("the renewal task failed: {err}")))?
    }

    async fn renew_detached(&self, rejected: Option<&str>) -> Result<String, String> {
        let path = SessionStore::path_in(&self.credentials_dir);
        let lock_path = path.clone();
        let _lock = tokio::task::spawn_blocking(move || SessionStore::lock(&lock_path))
            .await
            .map_err(|err| self.sign_in_again(&format!("the session lock task failed: {err}")))?
            .map_err(|err| self.sign_in_again(&format!("{err:#}")))?;
        let mut store =
            SessionStore::load(&path).map_err(|err| self.sign_in_again(&format!("{err:#}")))?;
        if self.user_login {
            return self.renew_user_login(&path, &mut store, rejected).await;
        }
        let Some(mut entry) = store.find_for_url(&self.server).cloned() else {
            return Err(self.sign_in_again("no session is stored for it"));
        };
        let now = chrono::Utc::now().timestamp();
        if rejected.is_some_and(|token| token != entry.access_token)
            && !entry.is_effectively_expired(now)
        {
            return Ok(entry.access_token);
        }

        let pair = self.refresh(&entry).await.map_err(|failure| match failure {
            RefreshFailure::Refused(reason, _) | RefreshFailure::Failed(reason) => {
                self.sign_in_again(&reason)
            }
            RefreshFailure::NotServed => {
                self.sign_in_again("the server serves no refresh endpoint for this session")
            }
        })?;
        entry.access_token = pair.access_token;
        entry.refresh_token = pair.refresh_token;
        entry.access_token_expires_at = pair.expires_in.map(|ttl| now + ttl);
        let access_token = entry.access_token.clone();
        store.upsert(entry);
        store.save(&path).map_err(|err| {
            self.sign_in_again(&format!("storing the renewed session failed: {err:#}"))
        })?;
        tracing::info!(server = %self.server, "renewed the stored session");
        Ok(access_token)
    }

    /// [`Self::renew_detached`] for the user login, with the store's lock
    /// held by the caller.
    async fn renew_user_login(
        &self,
        path: &std::path::Path,
        store: &mut SessionStore,
        rejected: Option<&str>,
    ) -> Result<String, String> {
        let ended = || ah_rest_client::user_login_ended_message(&self.login_hint);
        let Some(mut login) = store.user_login_for_url(&self.server).cloned() else {
            // `ah logout` removed it while a command ran with it.
            return Err(ended());
        };
        if login.ended.is_some() {
            return Err(ended());
        }
        let now = chrono::Utc::now().timestamp();
        if rejected.is_some_and(|token| token != login.session.access_token)
            && !login.session.is_effectively_expired(now)
        {
            return Ok(login.session.access_token);
        }
        match oss_refresh(&self.server, &login.session.refresh_token).await {
            Ok(pair) => {
                login.session.access_token = pair.access_token;
                login.session.refresh_token = pair.refresh_token;
                login.session.access_token_expires_at = pair.expires_in.map(|ttl| now + ttl);
                let access_token = login.session.access_token.clone();
                store.upsert_user_login(login);
                store.save(path).map_err(|err| {
                    self.sign_in_again(&format!("storing the renewed login failed: {err:#}"))
                })?;
                tracing::info!(server = %self.server, "renewed the stored user login");
                Ok(access_token)
            }
            Err(RefreshFailure::Refused(_, Some(code)))
                if LOGIN_ENDED_CODES.contains(&code.as_str()) =>
            {
                login.ended = Some(EndedLogin {
                    at: now,
                    reason: code.clone(),
                });
                store.upsert_user_login(login);
                if let Err(err) = store.save(path) {
                    tracing::warn!(server = %self.server, error = %format!("{err:#}"), "could not record that the user login ended");
                }
                tracing::warn!(server = %self.server, reason = %code, "the hub ended this host's user login");
                Err(ended())
            }
            Err(RefreshFailure::Refused(reason, _) | RefreshFailure::Failed(reason)) => {
                Err(self.sign_in_again(&reason))
            }
            Err(RefreshFailure::NotServed) => {
                Err(self.sign_in_again("the server serves no refresh endpoint for this login"))
            }
        }
    }

    /// Spend the stored refresh token at the endpoint its kind names.
    async fn refresh(&self, entry: &SessionEntry) -> Result<RenewedPair, RefreshFailure> {
        match entry.effective_kind() {
            Some(SessionKind::OssApiKey | SessionKind::User) => {
                oss_refresh(&self.server, &entry.refresh_token).await
            }
            Some(SessionKind::Platform) => {
                platform_refresh(&self.server, &entry.refresh_token).await
            }
            None => match platform_refresh(&self.server, &entry.refresh_token).await {
                Err(RefreshFailure::NotServed) => {
                    oss_refresh(&self.server, &entry.refresh_token).await
                }
                other => other,
            },
        }
    }
}

#[async_trait::async_trait]
impl CredentialRenewal for StoredSessionRenewal {
    async fn renew(&self, rejected: &AuthMethod) -> Result<AuthMethod, String> {
        let rejected = match rejected {
            AuthMethod::Bearer(token) => Some(token.as_str()),
            _ => None,
        };
        self.renew_access_token(rejected).await.map(AuthMethod::bearer)
    }
}

/// How many refresh clients this process built ([`build_http_client`]). Read by
/// the test that guards the once-per-process build.
#[cfg(test)]
static REFRESH_CLIENT_BUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The refresh client, built once per process ([`http_client`]).
static REFRESH_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();

/// The HTTP client every refresh request is sent with: one per process,
/// cloned (a clone shares its connection pool and TLS configuration).
/// Building one loads the platform's root certificates, which on macOS is an
/// XPC round trip to `trustd` per keychain certificate; a usage stream the
/// hub answers `401` renews on every reconnect (LRC-AREQ1). A build that
/// fails is not kept, so the next refresh tries again; two refreshes racing
/// the first build may both build, and the first one stored is kept.
///
/// The shared client trusts the system roots only. A server that pinned its
/// own CA at first contact (`ca_cert_file`, [`ah_rest_client::trust`]) needs
/// that CA as well, which a client shared by every server cannot hold, so
/// such a server gets a client of its own for each refresh: a hub with an
/// internal CA is the rare case, and a refresh is rare enough that building
/// one costs nothing that matters.
///
/// The client keeps no idle connection: a pooled connection is driven by a
/// task of the runtime that opened it, and this process runs more than one
/// tokio runtime, so a connection kept for later could be dead when another
/// runtime's refresh picks it up. Refreshes are rare enough that each opening
/// its own connection costs nothing that matters.
fn http_client(server: &str) -> Result<reqwest::Client, RefreshFailure> {
    if ah_rest_client::trust::has_server_ca(server) {
        return build_http_client(server);
    }
    if let Some(client) = REFRESH_CLIENT.get() {
        return Ok(client.clone());
    }
    let client = build_http_client(server)?;
    Ok(REFRESH_CLIENT.get_or_init(|| client).clone())
}

fn build_http_client(server: &str) -> Result<reqwest::Client, RefreshFailure> {
    #[cfg(test)]
    REFRESH_CLIENT_BUILDS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // Trusts the CA a hub pinned at first contact (`ca_cert_file`), if any.
    ah_rest_client::trust::client_builder(server)
        .timeout(REFRESH_TIMEOUT)
        // The body carries the refresh token, and reqwest strips only the
        // `Authorization` header when a redirect changes host: never follow.
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|err| RefreshFailure::Failed(format!("build the refresh client: {err}")))
}

fn endpoint(server: &str, path: &str) -> Result<url::Url, RefreshFailure> {
    url::Url::parse(server)
        .and_then(|base| base.join(path))
        .map_err(|_| RefreshFailure::Failed(format!("{server} is not a URL")))
}

/// The OSS `refresh_token` grant (Self-Hosted-Fleet.md §3.1).
async fn oss_refresh(server: &str, refresh_token: &str) -> Result<RenewedPair, RefreshFailure> {
    #[derive(Deserialize)]
    struct Grant {
        access_token: String,
        refresh_token: String,
        #[serde(default)]
        expires_in: Option<i64>,
    }
    let url = endpoint(server, OSS_TOKEN_PATH)?;
    let response = http_client(server)?
        .post(url)
        .json(&serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        }))
        .send()
        .await
        .map_err(|err| RefreshFailure::Failed(format!("POST {OSS_TOKEN_PATH}: {err}")))?;
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if status.is_success() {
        let grant: Grant = serde_json::from_slice(&body).map_err(|_| {
            RefreshFailure::Failed("the refresh answer could not be decoded".to_string())
        })?;
        return Ok(RenewedPair {
            access_token: grant.access_token,
            refresh_token: grant.refresh_token,
            expires_in: grant.expires_in,
        });
    }
    let summary = crate::login::oauth_error_summary(&body);
    Err(match status {
        reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED => {
            RefreshFailure::Refused(
                format!("the server refused the refresh: HTTP {status}, {summary}"),
                refusal_code(&body),
            )
        }
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED => {
            RefreshFailure::NotServed
        }
        _ => RefreshFailure::Failed(format!("the refresh failed: HTTP {status}, {summary}")),
    })
}

/// The error code of a refused refresh (`code`, else `error`), when it is
/// one of the codes a renewal acts on ([`LOGIN_ENDED_CODES`]).
fn refusal_code(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    ["code", "error"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(serde_json::Value::as_str))
        .find(|code| LOGIN_ENDED_CODES.contains(code))
        .map(str::to_string)
}

/// The hosted platform's refresh (`POST /api/v1/auth/refresh`, camelCase).
async fn platform_refresh(
    server: &str,
    refresh_token: &str,
) -> Result<RenewedPair, RefreshFailure> {
    let url = endpoint(server, crate::login::device_flow::REFRESH_PATH)?;
    let response = http_client(server)?
        .post(url)
        .json(&crate::login::device_flow::RefreshRequest {
            refresh_token: refresh_token.to_string(),
        })
        .send()
        .await
        .map_err(|err| {
            RefreshFailure::Failed(format!(
                "POST {}: {err}",
                crate::login::device_flow::REFRESH_PATH
            ))
        })?;
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if status.is_success() {
        let pair: crate::login::device_flow::RefreshResponse = serde_json::from_slice(&body)
            .map_err(|_| {
                RefreshFailure::Failed("the refresh answer could not be decoded".to_string())
            })?;
        // The platform answer carries no lifetime; the token's own `exp`
        // claim decides the next early renewal (`SessionEntry::effective_expiry`).
        return Ok(RenewedPair {
            access_token: pair.access_token,
            refresh_token: pair.refresh_token,
            expires_in: None,
        });
    }
    let summary = crate::login::oauth_error_summary(&body);
    Err(match status {
        reqwest::StatusCode::BAD_REQUEST
        | reqwest::StatusCode::UNAUTHORIZED
        | reqwest::StatusCode::FORBIDDEN => RefreshFailure::Refused(
            format!("the server refused the refresh: HTTP {status}, {summary}"),
            None,
        ),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED => {
            RefreshFailure::NotServed
        }
        _ => RefreshFailure::Failed(format!("the refresh failed: HTTP {status}, {summary}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::post};

    /// A stand-in OSS server: the grant accepts `rt-good` once per call and
    /// answers a fresh pair; anything else is `invalid_grant`. The platform
    /// endpoint is absent (404), as on a real OSS server.
    async fn oss_server() -> String {
        async fn grant(Json(body): Json<serde_json::Value>) -> axum::response::Response {
            if body["grant_type"] == "refresh_token" && body["refresh_token"] == "rt-good" {
                Json(serde_json::json!({
                    "access_token": "at-new",
                    "refresh_token": "rt-new",
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "user_id": "owner",
                }))
                .into_response()
            } else {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({ "error": "invalid_grant" })),
                )
                    .into_response()
            }
        }
        let app = Router::new().route(OSS_TOKEN_PATH, post(grant));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        url
    }

    fn store_session(
        dir: &std::path::Path,
        server: &str,
        refresh: &str,
        kind: Option<SessionKind>,
    ) {
        let mut store = SessionStore::default();
        store.upsert(SessionEntry {
            server: server.to_string(),
            access_token: "at-old".to_string(),
            refresh_token: refresh.to_string(),
            access_token_expires_at: Some(1),
            device_name: None,
            kind,
        });
        store.save(&SessionStore::path_in(dir)).unwrap();
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_oss_session_is_renewed_through_the_refresh_token_grant() {
        let server = oss_server().await;
        for kind in [Some(SessionKind::OssApiKey), None] {
            let dir = tempfile::tempdir().unwrap();
            store_session(dir.path(), &server, "rt-good", kind);
            let renewal =
                StoredSessionRenewal::new(server.clone(), dir.path().to_path_buf(), "hub".into());
            let token = renewal.renew_access_token(Some("at-old")).await.expect("renewed");
            assert_eq!(token, "at-new");
            let store = SessionStore::load(&SessionStore::path_in(dir.path())).unwrap();
            let entry = store.find_for_url(&server).unwrap();
            assert_eq!(entry.access_token, "at-new");
            assert_eq!(
                entry.refresh_token, "rt-new",
                "the pair is replaced together"
            );
            assert!(entry.access_token_expires_at.unwrap() > chrono::Utc::now().timestamp());
            assert_eq!(entry.kind, kind, "the kind is kept");

            // A second renewal of the token another command already replaced
            // returns the replacement and spends nothing.
            let again = renewal.renew_access_token(Some("at-old")).await.expect("reused");
            assert_eq!(again, "at-new");
        }
    }

    /// LRC-AREQ1 (the usage feed's reconnects): a hub that answers the
    /// usage stream `401` makes the stream renew its credential on every
    /// reconnect. Each refresh request reuses the process's one HTTP client;
    /// building one loads the platform's root certificates, which on macOS
    /// is an XPC round trip to `trustd` per keychain certificate.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn refreshes_share_one_http_client() {
        let server = oss_server().await;
        // A session stored before its kind was recorded tries the platform
        // endpoint first, so each renewal sends two refresh requests.
        for _ in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            store_session(dir.path(), &server, "rt-good", None);
            let renewal =
                StoredSessionRenewal::new(server.clone(), dir.path().to_path_buf(), "hub".into());
            // Vacuity guard: each renewal refreshed for real.
            let token = renewal.renew_access_token(Some("at-old")).await.expect("renewed");
            assert_eq!(token, "at-new");
        }
        assert_eq!(
            REFRESH_CLIENT_BUILDS.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "six refresh requests share one client"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_refresh_names_ah_login_and_keeps_the_session() {
        let server = oss_server().await;
        let dir = tempfile::tempdir().unwrap();
        store_session(
            dir.path(),
            &server,
            "rt-revoked",
            Some(SessionKind::OssApiKey),
        );
        let renewal =
            StoredSessionRenewal::new(server.clone(), dir.path().to_path_buf(), "hub".into());
        let err = renewal.renew_access_token(Some("at-old")).await.expect_err("refused");
        assert!(err.contains("ah login --server hub"), "{err}");
        assert!(
            !err.contains("rt-revoked"),
            "no credential in the message: {err}"
        );
        let store = SessionStore::load(&SessionStore::path_in(dir.path())).unwrap();
        assert_eq!(
            store.find_for_url(&server).unwrap().refresh_token,
            "rt-revoked"
        );
    }

    /// A session stored before `kind` existed, against a real-shaped OSS
    /// server: the server's tenant layer answers the hosted
    /// `/api/v1/auth/refresh` with `401` (not `404`), so the renewal must pick
    /// the grant from the refresh token's `token_use` marker, and must never
    /// present that token to the platform endpoint.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_legacy_oss_session_is_renewed_through_the_grant_by_its_token_marker() {
        use base64::Engine as _;
        let encode = |value: serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
        };
        let refresh = format!(
            "{}.{}.signature",
            encode(serde_json::json!({ "alg": "HS256", "typ": "JWT" })),
            encode(serde_json::json!({ "token_use": "oss_refresh", "sub": "owner" }))
        );
        let platform_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let app = {
            let expected = refresh.clone();
            let platform_calls = platform_calls.clone();
            Router::new()
                .route(
                    OSS_TOKEN_PATH,
                    post(move |Json(body): Json<serde_json::Value>| {
                        let expected = expected.clone();
                        async move {
                            if body["refresh_token"] == expected.as_str() {
                                Json(serde_json::json!({
                                    "access_token": "at-new",
                                    "refresh_token": "rt-new",
                                    "expires_in": 3600,
                                }))
                                .into_response()
                            } else {
                                StatusCode::UNAUTHORIZED.into_response()
                            }
                        }
                    }),
                )
                .route(
                    "/api/v1/auth/refresh",
                    post(move || {
                        platform_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        async { StatusCode::UNAUTHORIZED }
                    }),
                )
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        store_session(dir.path(), &server, &refresh, None);
        let renewal =
            StoredSessionRenewal::new(server.clone(), dir.path().to_path_buf(), "hub".into());
        let token = renewal.renew_access_token(Some("at-old")).await.expect("renewed");
        assert_eq!(token, "at-new");
        assert_eq!(
            platform_calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "an OSS refresh token is never presented to the hosted endpoint"
        );
    }

    fn store_user_login(dir: &std::path::Path, server: &str, refresh: &str) {
        let mut store = SessionStore::default();
        store.upsert_user_login(crate::login::session::UserLogin {
            session: SessionEntry {
                server: server.to_string(),
                access_token: "at-old".to_string(),
                refresh_token: refresh.to_string(),
                access_token_expires_at: Some(1),
                device_name: None,
                kind: Some(SessionKind::User),
            },
            login_id: "login-1".to_string(),
            user_id: Some("single-user".to_string()),
            granted_at: 1,
            ended: None,
        });
        store.save(&SessionStore::path_in(dir)).unwrap();
    }

    /// Hub-User-Login.md HUL-AREQ4: a user login renews through the grant
    /// and the rotated pair replaces the old one in its own slot; a refused
    /// refresh marks it ended and fails with the ended-login sentence, and a
    /// marked login is refused at once from then on.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_user_login_rotates_and_a_refused_one_is_marked_ended() {
        let server = oss_server().await;
        let dir = tempfile::tempdir().unwrap();
        store_user_login(dir.path(), &server, "rt-good");
        let renewal = StoredSessionRenewal::for_user_login(
            server.clone(),
            dir.path().to_path_buf(),
            "hub".into(),
        );
        assert_eq!(
            renewal.renew_access_token(Some("at-old")).await.unwrap(),
            "at-new"
        );
        let store = SessionStore::load(&SessionStore::path_in(dir.path())).unwrap();
        let login = store.user_login_for_url(&server).unwrap();
        assert_eq!(login.session.refresh_token, "rt-new");
        assert!(login.is_active());
        assert!(
            store.find_for_url(&server).is_none(),
            "no session slot is written"
        );

        store_user_login(dir.path(), &server, "rt-revoked");
        let err = renewal.renew_access_token(Some("at-old")).await.expect_err("refused");
        assert!(ah_rest_client::is_user_login_ended(&err), "{err}");
        assert_eq!(err, "user login for hub ended: run ah login --server hub");
        let store = SessionStore::load(&SessionStore::path_in(dir.path())).unwrap();
        let login = store.user_login_for_url(&server).unwrap();
        assert_eq!(
            login.ended.as_ref().map(|e| e.reason.as_str()),
            Some("invalid_grant")
        );
        let again = renewal.renew_access_token(None).await.expect_err("still ended");
        assert!(ah_rest_client::is_user_login_ended(&again), "{again}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn no_stored_session_names_ah_login() {
        let dir = tempfile::tempdir().unwrap();
        let renewal = StoredSessionRenewal::new(
            "http://127.0.0.1:9".into(),
            dir.path().to_path_buf(),
            "hub".into(),
        );
        let err = renewal.renew_access_token(None).await.expect_err("nothing stored");
        assert!(err.contains("ah login --server hub"), "{err}");
    }
}
