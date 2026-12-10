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
//! [`registry`] is the embedded `test-accounts.toml` registry, split into
//! `soft_secret_refs` (cached soft credentials) and `hard_secret_refs`
//! (account-takeover factors), and [`live_secret`] resolves the age-decrypted
//! secret directory + evaluates the tiered gates — `AH_LIVE_SOFT_CRED_TESTS` /
//! `AH_LIVE_CRED_TESTS` for the soft Tier 2a, `AH_LIVE_CRED_TESTS` for the hard
//! Tier 2b — so each live suite self-skips cleanly when its secrets are absent.
//! [`soft_probe`] is the hermetic stand-in for an already-logged-in provider
//! (authenticated probe + login-ceremony witness) that Tier 2a's hermetic
//! counterpart verifies against. No secret material is ever written by this
//! crate.

pub mod browser_usage;
pub mod claude_login;
pub mod claude_oauth;
pub mod consent;
pub mod enrollment;
pub mod inference;
pub mod live_secret;
pub mod quarantine;
pub mod registry;
pub mod soft_probe;
pub mod usage;
pub mod vendor;
pub mod webauthn_rp;
pub mod webmail;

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

pub use live_secret::{
    LiveGateDecision, LiveTier, SkipReason, SoftLiveGate, SoftSecretRef, SoftSecrets,
    evaluate_hard_live_gate, evaluate_live_gate, evaluate_soft_live_gate, hard_live_gate_from_env,
    live_gate_from_env, soft_live_gate_from_env,
};
pub use quarantine::{
    FlakeClassifier, ProviderError, QuarantineLedger, RetryOutcome, RetryPolicy,
    run_with_retry_and_quarantine,
};
pub use registry::{SecretTier, SoftSecretKind, TestAccount, TestAccountsRegistry};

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
    /// Attestation-enforcing relying party: refuse to register a non-attested
    /// software passkey (the AH-managed login passkey), forcing the flow to fall
    /// back to human escalation (M3).
    #[serde(default)]
    pub attestation_required: bool,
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
    /// Enrolled TOTP seed (Base32) the `/totp` step verifies against. When
    /// `None`, any code is accepted (M0 back-compat).
    totp_secret: Option<String>,
    /// The relying-party state (registered passkeys, pending challenges) for the
    /// genuine WebAuthn ceremony (M3).
    webauthn: crate::webauthn_rp::WebAuthnRp,
    /// The inference fixture's script and call counts (Account Limits
    /// Dashboard AL2; [`crate::inference`]).
    inference: crate::inference::InferenceState,
    /// The soft-credential acceptance set, probe counts and login-ceremony
    /// witness (Credential-Automation M15 Tier 2a; [`crate::soft_probe`]).
    soft_probe: crate::soft_probe::SoftProbeState,
    /// The usage-endpoint fixtures' script and call counts (Account Limits
    /// Dashboard AL8; [`crate::usage`]).
    usage: crate::usage::UsageState,
    /// The hard-credential enrollment pages' sessions and pending setups
    /// (Credential-Automation M17; [`crate::enrollment`]).
    enrollment: crate::enrollment::EnrollmentState,
}

/// Shared, cheaply-cloneable server state.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Mutex<Inner>>,
    /// The CLI-token consent fixture (kept apart from `Inner` so its state is
    /// independent of the login-page toggles).
    consent: Arc<Mutex<crate::consent::ConsentState>>,
    /// The per-provider vendor login fixtures (Credential-Automation M2;
    /// [`crate::vendor`]).
    vendor: Arc<Mutex<crate::vendor::VendorState>>,
    /// The browser usage-page fixtures (Account Limits Dashboard AL13;
    /// [`crate::browser_usage`]).
    browser_usage: Arc<Mutex<crate::browser_usage::BrowserUsageState>>,
    /// The Claude Code full-login fixture (Cloud Sessions CLD-M1;
    /// [`crate::claude_oauth`]).
    claude_oauth: Arc<Mutex<crate::claude_oauth::ClaudeOauthState>>,
}

impl AppState {
    pub fn new(config: ServerConfig) -> Self {
        Self {
            consent: Arc::new(Mutex::new(crate::consent::ConsentState::default())),
            claude_oauth: Arc::new(Mutex::new(crate::claude_oauth::ClaudeOauthState::default())),
            vendor: crate::vendor::new_state(),
            browser_usage: Arc::new(Mutex::new(
                crate::browser_usage::BrowserUsageState::default(),
            )),
            inner: Arc::new(Mutex::new(Inner {
                config,
                mint_count: 0,
                reset_count: 0,
                totp_secret: None,
                webauthn: crate::webauthn_rp::WebAuthnRp::default(),
                inference: crate::inference::InferenceState::default(),
                soft_probe: crate::soft_probe::SoftProbeState::default(),
                usage: crate::usage::UsageState::default(),
                enrollment: crate::enrollment::EnrollmentState::default(),
            })),
        }
    }

    pub(crate) fn with_consent<R>(
        &self,
        f: impl FnOnce(&mut crate::consent::ConsentState) -> R,
    ) -> R {
        f(&mut self.consent.lock().expect("consent lock"))
    }

    /// Declare the consent fixture's organizations and page variant (in
    /// process; the HTTP form is `POST /api/consent/script`).
    pub fn set_consent_script(&self, script: crate::consent::ConsentScript) {
        self.with_consent(|consent| consent.set_script(script));
    }

    pub(crate) fn with_claude_oauth<R>(
        &self,
        f: impl FnOnce(&mut crate::claude_oauth::ClaudeOauthState) -> R,
    ) -> R {
        f(&mut self.claude_oauth.lock().expect("claude oauth lock"))
    }

    /// Script the Claude Code full-login fixture (signed in or out, granted
    /// scopes, token lifetimes). Issued codes and tokens stay valid.
    pub fn set_claude_oauth_script(&self, script: crate::claude_oauth::ClaudeOauthScript) {
        self.with_claude_oauth(|oauth| oauth.set_script(script));
    }

    /// Decide the full-login fixture's signed-in account at each authorize
    /// request with `oracle` (`None`: the script's `signed_in` again). A test
    /// links it to the email sign-in mock's sessions
    /// ([`crate::claude_login::ClaudeLoginHandle::session_probe`]), because two
    /// browsers cannot share a cookie jar.
    pub fn set_claude_oauth_signed_in_when(
        &self,
        oracle: Option<crate::claude_oauth::SignedInOracle>,
    ) {
        self.with_claude_oauth(|oauth| oauth.set_signed_in_when(oracle));
    }

    /// Revoke every token family of the full-login fixture: the held refresh
    /// token is refused from now on (`invalid_grant`).
    pub fn revoke_claude_oauth_families(&self) {
        self.with_claude_oauth(|oauth| oauth.revoke_families());
    }

    /// What the Claude Code full-login fixture served and issued (counts and
    /// digests, never a token).
    /// Approve the full-login fixture's last consent page as a person's click
    /// would, answering the callback URL the browser would be sent to
    /// ([`crate::claude_oauth`]'s person stand-in).
    pub fn approve_claude_oauth_shown_consent(&self) -> Option<String> {
        self.with_claude_oauth(|oauth| oauth.approve_shown_consent())
    }

    pub fn claude_oauth_report(&self) -> crate::claude_oauth::ClaudeOauthReport {
        self.with_claude_oauth(|oauth| oauth.report_snapshot())
    }

    /// Issue a bearer of `account` with `scopes` and no refresh token, as a
    /// `claude setup-token` grant has ([`crate::claude_oauth::SETUP_TOKEN_SCOPES`]).
    pub fn issue_claude_bare_access_token(
        &self,
        account: crate::claude_oauth::ClaudeOauthAccount,
        scopes: &str,
    ) -> String {
        self.with_claude_oauth(|oauth| oauth.issue_bare_access_token(account, scopes))
    }

    /// What the consent fixture served, approved, issued and probed.
    pub fn consent_report(&self) -> crate::consent::ConsentReport {
        self.with_consent(|consent| consent.report_snapshot())
    }

    fn config(&self) -> ServerConfig {
        self.inner.lock().expect("state lock").config
    }

    fn set_config(&self, config: ServerConfig) {
        self.inner.lock().expect("state lock").config = config;
    }

    fn set_totp_secret(&self, secret: Option<String>) {
        self.inner.lock().expect("state lock").totp_secret = secret;
    }

    fn totp_secret(&self) -> Option<String> {
        self.inner.lock().expect("state lock").totp_secret.clone()
    }

    /// Run a closure with mutable access to the WebAuthn relying-party state.
    fn with_webauthn<R>(&self, f: impl FnOnce(&mut crate::webauthn_rp::WebAuthnRp) -> R) -> R {
        let mut inner = self.inner.lock().expect("state lock");
        f(&mut inner.webauthn)
    }

    /// Run a closure with mutable access to the inference fixture state.
    fn with_inference<R>(&self, f: impl FnOnce(&mut crate::inference::InferenceState) -> R) -> R {
        let mut inner = self.inner.lock().expect("state lock");
        f(&mut inner.inference)
    }

    /// Script the inference endpoints (`POST /v1/messages`,
    /// `POST /v1/chat/completions`) and reset their call counts.
    pub fn set_inference_script(&self, script: crate::inference::InferenceScript) {
        self.with_inference(|inference| {
            inference.script = script;
            inference.calls.clear();
            inference.messages_requests.clear();
        });
    }

    /// How many inference requests each scripted account made.
    pub fn inference_calls(&self) -> std::collections::BTreeMap<String, u64> {
        self.with_inference(|inference| inference.calls.clone())
    }

    /// The shape of every `POST /v1/messages` request since the script was
    /// last set, in arrival order (Account Limits Dashboard AL25): never a
    /// message's content or a credential.
    pub fn messages_requests(&self) -> Vec<crate::inference::MessagesRequestShape> {
        self.with_inference(|inference| inference.messages_requests.clone())
    }

    /// Run a closure with mutable access to the browser usage-page state.
    pub(crate) fn with_browser_usage<R>(
        &self,
        f: impl FnOnce(&mut crate::browser_usage::BrowserUsageState) -> R,
    ) -> R {
        f(&mut self.browser_usage.lock().expect("browser usage lock"))
    }

    /// Run a closure with mutable access to the usage fixture state.
    pub(crate) fn with_usage<R>(&self, f: impl FnOnce(&mut crate::usage::UsageState) -> R) -> R {
        let mut inner = self.inner.lock().expect("state lock");
        f(&mut inner.usage)
    }

    /// Script the usage endpoints (`GET /api/oauth/usage`,
    /// `GET /backend-api/wham/usage`, `POST /v1internal:retrieveUserQuota`,
    /// `POST /v1internal:loadCodeAssist`) and reset their call counts (the
    /// token endpoints' counts too) and recorded requests.
    pub fn set_usage_script(&self, script: crate::usage::UsageScript) {
        self.with_usage(|usage| {
            usage.script = script;
            usage.calls.clear();
            usage.last_headers.clear();
            usage.last_bodies.clear();
        });
    }

    /// The body of the last request `fixture` received, for the endpoints
    /// that take one (the Gemini RPCs): parsed JSON, or a JSON string of the
    /// raw text when it was not JSON. `None` before its first.
    pub fn usage_request_body(
        &self,
        fixture: crate::usage::UsageFixture,
    ) -> Option<serde_json::Value> {
        self.with_usage(|usage| usage.last_bodies.get(fixture.as_str()).cloned())
    }

    /// The headers of the last request `fixture` received (names, and values
    /// only of the non-secret client headers,
    /// [`crate::usage::RECORDED_HEADER_VALUES`]); `None` before its first.
    pub fn usage_request_headers(
        &self,
        fixture: crate::usage::UsageFixture,
    ) -> Option<Vec<crate::usage::RecordedHeader>> {
        self.with_usage(|usage| usage.last_headers.get(fixture.as_str()).cloned())
    }

    /// How many requests each usage endpoint received, by
    /// [`crate::usage::UsageFixture::as_str`].
    pub fn usage_calls(&self) -> std::collections::BTreeMap<String, u64> {
        self.with_usage(|usage| usage.calls.clone())
    }

    /// Run a closure with mutable access to the soft-probe state.
    pub(crate) fn with_soft_probe<R>(
        &self,
        f: impl FnOnce(&mut crate::soft_probe::SoftProbeState) -> R,
    ) -> R {
        let mut inner = self.inner.lock().expect("state lock");
        f(&mut inner.soft_probe)
    }

    /// Declare the soft credentials `GET /api/whoami` accepts (replacing the
    /// previous declaration) and reset the per-account probe counts.
    pub fn set_soft_credentials(&self, acceptance: crate::soft_probe::SoftCredentialAcceptance) {
        self.with_soft_probe(|probe| {
            probe.acceptance = acceptance;
            probe.probe_hits.clear();
            probe.probe_rejections = 0;
        });
    }

    /// Successful `GET /api/whoami` probes per invented account.
    pub fn soft_probe_hits(&self) -> std::collections::BTreeMap<String, u64> {
        self.with_soft_probe(|probe| probe.probe_hits.clone())
    }

    /// How many login ceremonies were reached and tokens minted so far.
    pub fn ceremony_report(&self) -> crate::soft_probe::CeremonyReport {
        let inner = self.inner.lock().expect("state lock");
        crate::soft_probe::CeremonyReport {
            login_ceremonies: inner.soft_probe.login_ceremonies,
            mint_count: inner.mint_count,
            probe_rejections: inner.soft_probe.probe_rejections,
        }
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
        // Genuine WebAuthn ceremony (M3): a browser page that runs
        // navigator.credentials.get, the challenge endpoint it fetches, and the
        // assertion-verification endpoint that mints on a valid assertion.
        .route("/:class/ceremony", get(webauthn_ceremony_page))
        .route("/:class/assert-challenge", get(webauthn_assert_challenge))
        .route("/:class/assert", post(webauthn_assert))
        // Programmatic endpoints consumed by later milestones + Rust tests.
        .route("/api/token", post(api_mint))
        .route("/api/reset", post(api_reset))
        .route("/api/config", get(get_config).post(post_config))
        .route("/api/totp-secret", post(api_set_totp_secret))
        // WebAuthn relying-party enrollment (M3): register a passkey public key,
        // or mint an AH-managed login passkey (keypair) and register its public
        // half in one step.
        .route("/api/webauthn/register", post(api_webauthn_register))
        .route(
            "/api/webauthn/mint-managed-passkey",
            post(api_mint_managed_passkey),
        )
        // Inference fixtures returning provider limit headers (Account Limits
        // Dashboard AL2): scripted per presented credential.
        .route("/v1/messages", post(inference::anthropic_messages))
        .route(
            "/v1/chat/completions",
            post(inference::openai_chat_completions),
        )
        .route("/v1/responses", post(inference::openai_responses))
        .route(
            "/backend-api/codex/responses",
            post(inference::openai_responses),
        )
        .route("/api/inference/script", post(inference::set_script))
        .route("/api/inference/calls", get(inference::calls))
        // CLI-token consent page + organization-identifying probe (M20 CM3).
        .route(
            "/consent/token",
            get(consent::consent_get).post(consent::consent_post),
        )
        .route("/api/consent/script", post(consent::set_script))
        .route("/api/consent/state", get(consent::report))
        // Provider usage endpoints with invented bodies in the real shapes
        // (Account Limits Dashboard AL8).
        .route("/api/oauth/usage", get(usage::anthropic_usage))
        .route("/backend-api/wham/usage", get(usage::chatgpt_usage))
        // GitHub Copilot and OpenRouter (Account Limits Dashboard AL14).
        .route("/copilot_internal/user", get(usage::copilot_user))
        .route("/api/v1/key", get(usage::openrouter_key))
        // DeepSeek, Kimi and Z.ai (Account Limits Dashboard AL20).
        .route("/user/balance", get(usage::deepseek_balance))
        .route("/v1/users/me/balance", get(usage::moonshot_balance))
        .route(
            "/api/monitor/usage/quota/limit",
            get(usage::zai_quota_limit),
        )
        // MiniMax (Account Limits Dashboard AL29).
        .route(
            "/v1/api/openplatform/coding_plan/remains",
            get(usage::minimax_remains),
        )
        // The Code Assist RPCs (`/v1internal:<method>`). The router reads a
        // `:` in a path as the start of a parameter, so one route takes every
        // `/v1internal…` path and `usage::code_assist_rpc` dispatches on the
        // method name.
        .route(
            "/v1internal:rpc",
            post(usage::code_assist_rpc).get(usage::code_assist_rpc_get),
        )
        .route("/api/usage/script", post(usage::set_script))
        .route("/api/usage/calls", get(usage::calls))
        // The providers' OAuth token endpoints, which only count their calls:
        // collectors must never refresh (Account Limits Dashboard AL12 and
        // AL12b).
        .route("/v1/oauth/token", post(usage::anthropic_oauth_token))
        .route("/oauth/token", post(usage::openai_oauth_token))
        .route("/token", post(usage::google_oauth_token))
        // Copilot's token exchange and GitHub's OAuth token endpoint, which
        // only count their calls (AL14).
        .route(
            "/copilot_internal/v2/token",
            get(usage::github_copilot_token).post(usage::github_copilot_token),
        )
        .route("/login/oauth/access_token", post(usage::github_oauth_token))
        // Soft-credential warm-start probe + login-ceremony witness
        // (Credential-Automation M15 Tier 2a hermetic counterpart).
        .route(
            "/api/soft-credentials",
            post(soft_probe::set_soft_credentials),
        )
        .route("/api/whoami", get(soft_probe::whoami))
        .route("/api/ceremonies", get(soft_probe::ceremonies))
        // Hard-credential enrollment pages (Credential-Automation M17).
        .merge(enrollment::routes())
        // Per-provider vendor login fixtures (Credential-Automation M2).
        .merge(vendor::routes())
        // Browser usage pages (Account Limits Dashboard AL13).
        .merge(browser_usage::routes())
        // Claude Code's full login: authorize, token, profile, sessions
        // (Cloud Sessions CLD-M1).
        .merge(claude_oauth::routes())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            soft_probe::count_login_ceremonies,
        ))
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

// The submitted code is verified against the enrolled seed when one is set
// (M3); with no enrolled seed any value is accepted (M0 back-compat).
#[derive(Debug, Deserialize)]
struct TotpForm {
    #[serde(default)]
    code: Option<String>,
}

async fn totp_submit(
    Path(class): Path<String>,
    State(state): State<AppState>,
    Form(form): Form<TotpForm>,
) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    if state.config().failure {
        return error_page(&class, "Invalid two-factor code").into_response();
    }
    // When a seed is enrolled, the submitted code must be a genuine RFC 6238
    // code for it; a wrong / absent code is rejected. This makes an unattended
    // TOTP solve meaningful rather than rubber-stamped.
    if let Some(seed) = state.totp_secret() {
        let code = form.code.unwrap_or_default();
        let now = chrono::Utc::now().timestamp();
        if !crate::webauthn_rp::verify_totp(&seed, &code, now) {
            return error_page(&class, "Invalid two-factor code").into_response();
        }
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

// --- M3: TOTP seed enrollment + genuine WebAuthn ceremony ---

#[derive(Debug, Deserialize)]
struct TotpSecretRequest {
    /// The Base32 (RFC 4648) TOTP seed to verify `/totp` submissions against, or
    /// `null` to clear it (accept any code again).
    #[serde(default)]
    secret_base32: Option<String>,
}

async fn api_set_totp_secret(
    State(state): State<AppState>,
    Json(req): Json<TotpSecretRequest>,
) -> Json<serde_json::Value> {
    state.set_totp_secret(req.secret_base32.filter(|s| !s.is_empty()));
    Json(serde_json::json!({ "enrolled": state.totp_secret().is_some() }))
}

#[derive(Debug, Deserialize)]
struct WebAuthnRegisterRequest {
    /// Opaque credential id (base64url, no padding).
    credential_id: String,
    /// SEC1-uncompressed public key (base64url, no padding).
    public_key_sec1: String,
    /// Relying-party id the assertion binds to (defaults to the mock host).
    #[serde(default)]
    rp_id: Option<String>,
    /// Origin embedded in clientDataJSON (defaults to `https://<rp_id>`).
    #[serde(default)]
    origin: Option<String>,
}

async fn api_webauthn_register(
    State(state): State<AppState>,
    Json(req): Json<WebAuthnRegisterRequest>,
) -> Response {
    // An attestation-enforcing relying party refuses to register a non-attested
    // software passkey at all — the AH-managed login passkey then falls back to
    // human escalation.
    if state.config().attestation_required {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "attestation_required",
                "detail": "this provider rejects non-attested software passkeys"
            })),
        )
            .into_response();
    }
    let public_key = match data_encoding::BASE64URL_NOPAD.decode(req.public_key_sec1.as_bytes()) {
        Ok(bytes) => bytes,
        Err(_) => {
            return (StatusCode::BAD_REQUEST, "invalid public_key_sec1").into_response();
        }
    };
    let rp_id = req.rp_id.unwrap_or_else(|| "ah-cred-mock".to_string());
    let origin = req.origin.unwrap_or_else(|| format!("https://{rp_id}"));
    state.with_webauthn(|rp| {
        rp.register(
            req.credential_id.clone(),
            public_key,
            rp_id.clone(),
            origin.clone(),
        )
    });
    (
        StatusCode::OK,
        Json(serde_json::json!({ "registered": req.credential_id })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct MintManagedPasskeyRequest {
    /// Relying-party id (defaults to the mock host); for a browser ceremony this
    /// must equal `window.location.hostname`.
    #[serde(default)]
    rp_id: Option<String>,
    /// Origin embedded in clientDataJSON (defaults to `https://<rp_id>`); for a
    /// browser ceremony this must equal the page origin.
    #[serde(default)]
    origin: Option<String>,
}

/// Mint an AH-managed login passkey (keypair) and register its public half. The
/// private key + credential id are returned for AH to seal in the vault and load
/// into the driven browser's virtual authenticator. Rejected by an
/// attestation-enforcing provider.
async fn api_mint_managed_passkey(
    State(state): State<AppState>,
    Json(req): Json<MintManagedPasskeyRequest>,
) -> Response {
    if state.config().attestation_required {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "attestation_required",
                "detail": "this provider rejects non-attested software passkeys"
            })),
        )
            .into_response();
    }
    let rp_id = req.rp_id.unwrap_or_else(|| "ah-cred-mock".to_string());
    let origin = req.origin.unwrap_or_else(|| format!("https://{rp_id}"));
    let minted = state.with_webauthn(|rp| rp.mint_and_register_managed_passkey(rp_id, origin));
    match minted {
        Ok(m) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "credential_id": m.credential_id_b64url,
                "private_key_pkcs8": m.private_key_pkcs8_b64url,
                "public_key_sec1": m.public_key_sec1_b64url,
            })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct AssertChallengeQuery {
    /// The credential id to issue a challenge for; defaults to the sole
    /// registered credential when omitted.
    #[serde(default)]
    credential_id: Option<String>,
}

async fn webauthn_assert_challenge(
    Path(class): Path<String>,
    State(state): State<AppState>,
    axum::extract::Query(q): axum::extract::Query<AssertChallengeQuery>,
) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    let result = state.with_webauthn(|rp| {
        let credential_id = q.credential_id.or_else(|| rp.sole_credential_id())?;
        if !rp.is_registered(&credential_id) {
            return None;
        }
        let rp_id = rp.rp_id_for(&credential_id)?;
        let challenge = rp.issue_challenge(&credential_id);
        Some((credential_id, rp_id, challenge))
    });
    match result {
        Some((credential_id, rp_id, challenge)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "credential_id": credential_id,
                "rp_id": rp_id,
                "challenge": challenge,
            })),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "no_registered_credential" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct AssertionRequest {
    #[serde(rename = "credentialId")]
    credential_id: String,
    #[serde(rename = "authenticatorData")]
    authenticator_data: String,
    #[serde(rename = "clientDataJSON")]
    client_data_json: String,
    signature: String,
}

async fn webauthn_assert(
    Path(class): Path<String>,
    State(state): State<AppState>,
    Json(assertion): Json<AssertionRequest>,
) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    if state.config().failure {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "ok": false, "error": "provider_error" })),
        )
            .into_response();
    }
    let verify = state.with_webauthn(|rp| {
        rp.verify_assertion(
            &assertion.credential_id,
            &assertion.authenticator_data,
            &assertion.client_data_json,
            &assertion.signature,
        )
    });
    match verify {
        Ok(()) => match state.mint(&class) {
            Ok(token) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "access_token": token.access_token,
                    "expires_at": token.expires_at,
                    "mint_count": token.mint_count,
                })),
            )
                .into_response(),
            Err(MintError::Failure) => (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "ok": false, "error": "provider_error" })),
            )
                .into_response(),
            Err(MintError::Exhausted) => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({ "ok": false, "error": "usage_exhausted" })),
            )
                .into_response(),
        },
        Err(reason) => (
            StatusCode::UNAUTHORIZED,
            Json(
                serde_json::json!({ "ok": false, "error": "assertion_rejected", "detail": reason }),
            ),
        )
            .into_response(),
    }
}

/// Serve the genuine WebAuthn ceremony page: it fetches a challenge, runs
/// `navigator.credentials.get` (satisfied unattended by a CDP virtual
/// authenticator loaded with the AH-managed passkey), and POSTs the assertion to
/// `/assert`, rendering the same `login-success` / `login-error` testids the
/// other flows use.
async fn webauthn_ceremony_page(Path(class): Path<String>) -> Response {
    if !is_valid_class(&class) {
        return (StatusCode::NOT_FOUND, "unknown provider class").into_response();
    }
    let body = format!(
        r#"<h1 data-testid="login-title">{class} passkey sign-in</h1>
<div data-testid="ceremony-status">starting</div>
<script>
function b64urlToBytes(s) {{
  s = s.replace(/-/g, '+').replace(/_/g, '/');
  while (s.length % 4) s += '=';
  const bin = atob(s);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}}
function bytesToB64url(buf) {{
  const bytes = new Uint8Array(buf);
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}}
function setStatus(t) {{ document.querySelector('[data-testid=ceremony-status]').textContent = t; }}
function showError(msg) {{
  const el = document.createElement('h1');
  el.setAttribute('data-testid', 'login-error');
  el.textContent = msg;
  document.body.appendChild(el);
}}
(async function() {{
  try {{
    setStatus('fetching-challenge');
    const chResp = await fetch('/{class}/assert-challenge');
    if (!chResp.ok) {{ showError('no registered credential'); return; }}
    const ch = await chResp.json();
    setStatus('asserting');
    const assertion = await navigator.credentials.get({{
      publicKey: {{
        challenge: b64urlToBytes(ch.challenge),
        rpId: ch.rp_id,
        timeout: 20000,
        userVerification: 'required',
        allowCredentials: [{{ type: 'public-key', id: b64urlToBytes(ch.credential_id) }}],
      }},
    }});
    if (!assertion) {{ showError('no assertion produced'); return; }}
    const r = assertion.response;
    const payload = {{
      credentialId: bytesToB64url(assertion.rawId),
      authenticatorData: bytesToB64url(r.authenticatorData),
      clientDataJSON: bytesToB64url(r.clientDataJSON),
      signature: bytesToB64url(r.signature),
    }};
    setStatus('verifying');
    const verifyResp = await fetch('/{class}/assert', {{
      method: 'POST',
      headers: {{ 'content-type': 'application/json' }},
      body: JSON.stringify(payload),
    }});
    const body = await verifyResp.json();
    if (verifyResp.ok && body.ok) {{
      const ok = document.createElement('h1');
      ok.setAttribute('data-testid', 'login-success');
      ok.textContent = 'Signed in';
      document.body.appendChild(ok);
      const tok = document.createElement('code');
      tok.setAttribute('data-testid', 'minted-token');
      tok.textContent = body.access_token;
      document.body.appendChild(tok);
      setStatus('done');
    }} else {{
      showError('assertion rejected: ' + (body.detail || body.error || 'unknown'));
    }}
  }} catch (e) {{
    showError('ceremony error: ' + e);
  }}
}})();
</script>"#
    );
    page(&format!("{class} passkey"), &body).into_response()
}
