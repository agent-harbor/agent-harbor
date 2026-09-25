// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-cred-test-server` — a hermetic mock credential-provider server plus the
//! live-account secret plumbing for the Credential-Automation test harness
//! (milestone M0).
//!
//! # Tier 1 — hermetic mock provider (CI default)
//!
//! [`build_router`] serves scriptable per-provider-class login pages —
//! `password` (username/password), `totp`, `webauthn`, `oauth` (loopback), and
//! `email` (verification link) — plus a programmatic token-mint endpoint and a
//! reset simulation. Runtime toggles ([`ServerConfig`]) flip behavior for
//! **expiry**, **2FA-required**, **drift** (rotating token), **failure**, and
//! **usage-exhausted** (reset simulation). Everything runs offline against
//! `127.0.0.1`; no network and no real provider are ever contacted.
//!
//! The login pages carry stable `data-testid` hooks so a real Chromium driven
//! by Playwright can complete navigate → submit → token deterministically.
//!
//! # Tier 2 — gated live accounts
//!
//! [`registry`] is the embedded `test-accounts.toml` registry, and
//! [`live_secret`] resolves the age-decrypted secret directory + evaluates the
//! `AH_LIVE_CRED_TESTS` gate so the live suite self-skips cleanly when secrets
//! are absent. No secret material is ever written by this crate.

pub mod live_secret;
pub mod registry;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Form, Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

pub use live_secret::{LiveGateDecision, SkipReason, evaluate_live_gate, live_gate_from_env};
pub use registry::{TestAccount, TestAccountsRegistry};

/// The provider-class login shapes the mock can serve.
pub const PROVIDER_CLASSES: &[&str] = &["password", "totp", "webauthn", "oauth", "email"];

/// Runtime toggles that script the mock provider's behavior.
///
/// All toggles default to `false` (a valid, non-expired, single-factor
/// provider that always mints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Minted tokens carry an `expires_at` in the past.
    #[serde(default)]
    pub expired: bool,
    /// `password` login demands a TOTP second step before minting.
    #[serde(default)]
    pub require_2fa: bool,
    /// Rotating-token behavior: each mint yields a fresh, distinct token.
    #[serde(default)]
    pub drift: bool,
    /// Login and mint fail (invalid-credentials / provider error).
    #[serde(default)]
    pub failure: bool,
    /// Weekly-limit style exhaustion: mint returns 429 until `/api/reset`.
    #[serde(default)]
    pub usage_exhausted: bool,
}

/// A minted credential returned by the token-mint endpoint / success pages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MintedToken {
    pub access_token: String,
    pub token_type: String,
    /// RFC 3339 timestamp; in the past when `expired` is toggled.
    pub expires_at: String,
    pub issued_at: String,
    /// Monotonic mint count (observability; proves drift-induced re-mints).
    pub mint_count: u64,
}

#[derive(Debug, Clone, Copy)]
enum MintError {
    Failure,
    Exhausted,
}

struct Inner {
    config: ServerConfig,
    mint_count: u64,
    reset_count: u64,
}

/// Shared, cheaply-cloneable server state.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Mutex<Inner>>,
}

impl AppState {
    pub fn new(config: ServerConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                config,
                mint_count: 0,
                reset_count: 0,
            })),
        }
    }

    fn config(&self) -> ServerConfig {
        self.inner.lock().expect("state lock").config
    }

    fn set_config(&self, config: ServerConfig) {
        self.inner.lock().expect("state lock").config = config;
    }

    /// Mint a token for `class`, honoring the current toggles.
    fn mint(&self, class: &str) -> Result<MintedToken, MintError> {
        let mut inner = self.inner.lock().expect("state lock");
        if inner.config.failure {
            return Err(MintError::Failure);
        }
        if inner.config.usage_exhausted {
            return Err(MintError::Exhausted);
        }
        inner.mint_count += 1;
        let count = inner.mint_count;
        // With drift on, the token id follows the mint count (each mint differs);
        // otherwise it is stable across mints (a non-rotating credential).
        let token_id = if inner.config.drift { count } else { 1 };
        let now = chrono::Utc::now();
        let expires = if inner.config.expired {
            now - chrono::Duration::hours(1)
        } else {
            now + chrono::Duration::hours(1)
        };
        Ok(MintedToken {
            access_token: format!("mock-{class}-token-{token_id}"),
            token_type: "Bearer".to_string(),
            expires_at: expires.to_rfc3339(),
            issued_at: now.to_rfc3339(),
            mint_count: count,
        })
    }

    fn reset(&self) -> u64 {
        let mut inner = self.inner.lock().expect("state lock");
        inner.config.usage_exhausted = false;
        inner.reset_count += 1;
        inner.reset_count
    }
}

/// Build the mock provider's axum router over the given state.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/healthz", get(|| async { "ok" }))
        // Scriptable per-provider-class login pages.
        .route("/:class/login", get(login_page).post(login_submit))
        .route("/:class/totp", get(totp_page).post(totp_submit))
        .route("/:class/email-sent", get(email_sent_page))
        .route("/:class/verify", get(email_verify))
        .route("/:class/webauthn", post(webauthn_submit))
        .route("/:class/oauth/callback", get(oauth_callback))
        .route("/:class/success", get(success_query))
        // Programmatic endpoints consumed by later milestones + Rust tests.
        .route("/api/token", post(api_mint))
        .route("/api/reset", post(api_reset))
        .route("/api/config", get(get_config).post(post_config))
        .with_state(state)
}

/// Bind + serve on `addr`, returning the bound address and a shutdown handle.
///
/// Serves forever until the returned [`tokio::task::JoinHandle`] is aborted.
pub async fn serve(
    addr: SocketAddr,
    state: AppState,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let router = build_router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((local, handle))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn is_valid_class(class: &str) -> bool {
    PROVIDER_CLASSES.contains(&class)
}

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>{title}</title></head><body>{body}</body></html>"
    ))
}

async fn index() -> Html<String> {
    let mut items = String::new();
    for class in PROVIDER_CLASSES {
        items.push_str(&format!(
            "<li><a data-testid=\"class-{class}\" href=\"/{class}/login\">{class}</a></li>"
        ));
    }
    page(
        "ah-cred-test-server",
        &format!("<h1 data-testid=\"mock-index\">ah-cred-test-server</h1><ul>{items}</ul>"),
    )
}

async fn login_page(Path(class): Path<String>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    let body = match class.as_str() {
        "webauthn" => format!(
            "<h1 data-testid=\"login-title\">{class} passkey</h1>\
             <form method=\"post\" action=\"/{class}/webauthn\">\
             <button data-testid=\"webauthn-submit\" type=\"submit\">Use passkey</button></form>"
        ),
        "oauth" => format!(
            "<h1 data-testid=\"login-title\">{class} authorize</h1>\
             <form method=\"post\" action=\"/{class}/login\">\
             <input type=\"hidden\" name=\"redirect_uri\" value=\"/{class}/oauth/callback\">\
             <button data-testid=\"oauth-authorize\" type=\"submit\">Authorize</button></form>"
        ),
        _ => format!(
            "<h1 data-testid=\"login-title\">{class} sign in</h1>\
             <form method=\"post\" action=\"/{class}/login\">\
             <label>Username <input data-testid=\"username\" name=\"username\" type=\"text\"></label>\
             <label>Password <input data-testid=\"password\" name=\"password\" type=\"password\"></label>\
             <button data-testid=\"submit\" type=\"submit\">Sign in</button></form>"
        ),
    };
    page(&format!("{class} login"), &body).into_response()
}

// Fields exist to accept + validate the posted form shape; the mock does not
// authenticate against them (any credentials are accepted unless a toggle says
// otherwise), so they are intentionally not read.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct LoginForm {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
}

async fn login_submit(
    Path(class): Path<String>,
    State(state): State<AppState>,
    Form(_form): Form<LoginForm>,
) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    let cfg = state.config();
    if cfg.failure {
        return error_page(&class, "Invalid credentials").into_response();
    }
    match class.as_str() {
        // Anthropic-shaped: passwordless -> email verification link.
        "email" => Redirect::to(&format!("/{class}/email-sent")).into_response(),
        // OAuth loopback: hand back a code to the (in-mock) callback.
        "oauth" => {
            Redirect::to(&format!("/{class}/oauth/callback?code=mock-auth-code")).into_response()
        }
        // Password shape: optional TOTP second factor.
        _ if cfg.require_2fa => Redirect::to(&format!("/{class}/totp")).into_response(),
        _ => finish(&state, &class),
    }
}

async fn totp_page(Path(class): Path<String>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    page(
        &format!("{class} 2FA"),
        &format!(
            "<h1 data-testid=\"totp-title\">{class} two-factor</h1>\
             <form method=\"post\" action=\"/{class}/totp\">\
             <label>Code <input data-testid=\"totp-code\" name=\"code\" type=\"text\"></label>\
             <button data-testid=\"totp-submit\" type=\"submit\">Verify</button></form>"
        ),
    )
    .into_response()
}

// The submitted code is accepted (any value) unless the failure toggle is set.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct TotpForm {
    #[serde(default)]
    code: Option<String>,
}

async fn totp_submit(
    Path(class): Path<String>,
    State(state): State<AppState>,
    Form(_form): Form<TotpForm>,
) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    if state.config().failure {
        return error_page(&class, "Invalid two-factor code").into_response();
    }
    finish(&state, &class)
}

async fn email_sent_page(Path(class): Path<String>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    page(
        &format!("{class} check email"),
        &format!(
            "<h1 data-testid=\"email-sent\">Check your email</h1>\
             <a data-testid=\"verify-link\" href=\"/{class}/verify?token=mock-email-token\">\
             Verify sign in</a>"
        ),
    )
    .into_response()
}

async fn email_verify(Path(class): Path<String>, State(state): State<AppState>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    if state.config().failure {
        return error_page(&class, "Verification link expired").into_response();
    }
    finish(&state, &class)
}

async fn webauthn_submit(Path(class): Path<String>, State(state): State<AppState>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    if state.config().failure {
        return error_page(&class, "Passkey assertion rejected").into_response();
    }
    finish(&state, &class)
}

async fn oauth_callback(Path(class): Path<String>, State(state): State<AppState>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    if state.config().failure {
        return error_page(&class, "OAuth code exchange failed").into_response();
    }
    finish(&state, &class)
}

async fn success_query(Path(class): Path<String>, State(state): State<AppState>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    finish(&state, &class)
}

/// Mint a token and render the success page (or the exhausted page).
fn finish(state: &AppState, class: &str) -> Response {
    match state.mint(class) {
        Ok(token) => success_page(class, &token).into_response(),
        Err(MintError::Failure) => error_page(class, "Provider error").into_response(),
        Err(MintError::Exhausted) => exhausted_page(class).into_response(),
    }
}

fn success_page(class: &str, token: &MintedToken) -> Html<String> {
    page(
        &format!("{class} success"),
        &format!(
            "<h1 data-testid=\"login-success\">Signed in</h1>\
             <code data-testid=\"minted-token\">{}</code>\
             <span data-testid=\"token-expiry\">{}</span>\
             <span data-testid=\"mint-count\">{}</span>",
            token.access_token, token.expires_at, token.mint_count
        ),
    )
}

fn error_page(class: &str, msg: &str) -> (StatusCode, Html<String>) {
    (
        StatusCode::UNAUTHORIZED,
        page(
            &format!("{class} error"),
            &format!("<h1 data-testid=\"login-error\">{msg}</h1>"),
        ),
    )
}

fn exhausted_page(class: &str) -> (StatusCode, Html<String>) {
    (
        StatusCode::TOO_MANY_REQUESTS,
        page(
            &format!("{class} limit"),
            "<h1 data-testid=\"usage-exhausted\">Usage limit reached</h1>",
        ),
    )
}

// --- Programmatic API ---

#[derive(Debug, Deserialize)]
struct MintRequest {
    #[serde(default = "default_class")]
    class: String,
}

fn default_class() -> String {
    "password".to_string()
}

async fn api_mint(State(state): State<AppState>, body: Option<Json<MintRequest>>) -> Response {
    let class = body.map(|Json(b)| b.class).unwrap_or_else(default_class);
    if !is_valid_class(&class) {
        return (StatusCode::BAD_REQUEST, "unknown provider class").into_response();
    }
    match state.mint(&class) {
        Ok(token) => (StatusCode::OK, Json(token)).into_response(),
        Err(MintError::Failure) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "provider_error"})),
        )
            .into_response(),
        Err(MintError::Exhausted) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({"error": "usage_exhausted"})),
        )
            .into_response(),
    }
}

async fn api_reset(State(state): State<AppState>) -> Json<serde_json::Value> {
    let count = state.reset();
    Json(serde_json::json!({"reset": true, "reset_count": count}))
}

async fn get_config(State(state): State<AppState>) -> Json<ServerConfig> {
    Json(state.config())
}

async fn post_config(
    State(state): State<AppState>,
    Json(config): Json<ServerConfig>,
) -> Json<ServerConfig> {
    state.set_config(config);
    Json(state.config())
}
