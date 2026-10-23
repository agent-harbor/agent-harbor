// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic per-provider vendor login fixtures for Credential-Automation M2
//! (browser login-flow automation, all providers).
//!
//! The M0 mock serves one generic page per provider *class* (`/password/login`
//! and friends). Real providers differ in the shape that matters to an
//! automation driver: how many steps their sign-in takes, whether an OAuth
//! consent page follows, where the credential finally appears. This module adds
//! one fixture per provider under `/vendor/<provider>/…`, all with **invented**
//! content and generic markup that carries only the `data-testid` locator
//! contract the driver reads (no vendor branding, copy or HTML):
//!
//! | Provider (`<provider>`) | Fixture | Ends in |
//! | ----------------------- | ------- | ------- |
//! | `openai` | OAuth authorization-code + PKCE; identifier step, then password step, optional second factor, consent | `POST …/oauth/token` -> id/access/refresh tokens |
//! | `xai` | OpenID Connect discovery + authorization-code + PKCE; one-step credentials form, optional second factor, consent | `POST …/oauth/token` |
//! | `google` | Escalation-first: interactive sign-in (`…/signin`), a device-bound session cookie, account chooser + consent for a CLI OAuth client | `POST …/oauth/token` (non-rotating refresh token) |
//! | `github` | Credentials form, optional second factor, "sudo" password re-entry, fine-grained personal-access-token form | a PAT shown once; `GET …/api/copilot` verifies it |
//! | `cursor` | Credentials form, optional second factor; dashboard API-key creation, and the CLI "native login" (browser approval + polled exchange) | an API key shown once, or `GET …/auth/poll` |
//!
//! # What is real and what is scripted
//!
//! The OAuth fixtures are genuine relying-party-side implementations of the
//! parts a driver can get wrong: the authorization request is validated
//! (client id, loopback redirect URI per RFC 8252, `S256` PKCE challenge,
//! `state`), authorization codes are single use, and the token endpoint checks
//! the PKCE verifier against the stored challenge
//! (<https://www.rfc-editor.org/rfc/rfc7636>). A second factor is verified as a
//! genuine RFC 6238 code against the seed set with `POST /api/totp-secret`,
//! exactly as the M0 `/totp` step does. What is scripted are the toggles on
//! [`VendorConfig`] and the global M0 [`crate::ServerConfig`] (`failure`,
//! `require_2fa`).
//!
//! # Automation flagging
//!
//! With [`VendorConfig::flag_automation`] the fixture behaves like a vendor
//! that refuses automated browsers: a sign-in form submitted with
//! `navigator.webdriver === true` (the hidden `signals` field every sign-in
//! form fills from an inline script) or from a user agent carrying a
//! `HeadlessChrome` / `Electron/` token is answered with an
//! `automation-flagged` page and counted in [`VendorReport::flagged_blocks`].
//!
//! Every value is invented; nothing leaves loopback.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Form, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use data_encoding::BASE64URL_NOPAD;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::AppState;

/// The providers this module serves, as `/vendor/<provider>/…` path segments.
pub const VENDOR_PROVIDERS: &[&str] = &["openai", "xai", "google", "github", "cursor"];

/// The invented identity every vendor fixture accepts.
pub const FIXTURE_EMAIL: &str = "subscriber@example.com";
/// The invented password of [`FIXTURE_EMAIL`].
pub const FIXTURE_PASSWORD: &str = "correct horse battery staple";

/// The invented OAuth client ids the fixtures accept (one per OAuth provider).
pub fn oauth_client_id(provider: &str) -> Option<&'static str> {
    match provider {
        "openai" => Some("fixture-codex-cli-client"),
        "xai" => Some("fixture-grok-cli-client"),
        "google" => Some("fixture-gemini-cli-client"),
        _ => None,
    }
}

/// Display name the consent page shows for the requesting client.
fn consent_client_label(provider: &str) -> &'static str {
    match provider {
        "openai" => "Codex CLI",
        "xai" => "Grok CLI",
        "google" => "Gemini CLI",
        "cursor" => "Cursor CLI",
        _ => "CLI",
    }
}

/// The scopes the consent page lists and the token endpoint grants.
fn consent_scopes(provider: &str) -> &'static [&'static str] {
    match provider {
        "openai" => &["openid", "profile", "offline_access"],
        "xai" => &["openid", "profile", "email", "offline_access"],
        "google" => &["cloud-platform", "userinfo.email", "userinfo.profile"],
        "cursor" => &["agent:run"],
        _ => &[],
    }
}

/// Runtime toggles of the vendor fixtures (`POST /api/vendor/config`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VendorConfig {
    /// Refuse sign-in forms submitted by an automated browser.
    pub flag_automation: bool,
    /// The longest personal-access-token lifetime the (invented) organization
    /// policy allows, in days. A longer request is clamped to this.
    pub pat_max_days: u32,
    /// Google issues a device-bound (DBSC-style) session cookie alongside the
    /// ordinary session cookie.
    pub google_device_bound: bool,
}

impl Default for VendorConfig {
    fn default() -> Self {
        Self {
            flag_automation: false,
            pat_max_days: 365,
            google_device_bound: true,
        }
    }
}

/// What the fixtures observed, for tests to assert side effects.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorReport {
    /// Sign-in steps that accepted the identity, per provider.
    pub sign_ins: BTreeMap<String, u64>,
    /// Second-factor challenges that were answered correctly, per provider.
    pub second_factors: BTreeMap<String, u64>,
    /// Consent pages approved, per provider.
    pub consents_approved: BTreeMap<String, u64>,
    /// Consent pages denied, per provider.
    pub consents_denied: BTreeMap<String, u64>,
    /// Tokens, keys and PATs issued, per provider.
    pub credentials_issued: BTreeMap<String, u64>,
    /// Sign-in submissions refused because the browser looked automated.
    pub flagged_blocks: u64,
    /// Authorization codes redeemed twice (replays), per provider.
    pub code_replays: BTreeMap<String, u64>,
}

#[derive(Debug, Clone)]
enum FlowKind {
    /// An OAuth authorization request awaiting sign-in / chooser / consent.
    Oauth {
        client_id: String,
        redirect_uri: String,
        state: String,
        code_challenge: String,
        scopes: Vec<String>,
    },
    /// A plain sign-in that returns to `return_to` afterwards.
    Signin { return_to: String },
    /// Password re-entry ("sudo mode") before a sensitive page.
    Sudo { return_to: String },
    /// The CLI "native login" approval: a browser-side approval of a pending
    /// device that polls for its tokens.
    DeepControl { uuid: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Identifier,
    Password,
    Credentials,
    Challenge,
    Chooser,
    Consent,
}

#[derive(Debug, Clone)]
struct Flow {
    provider: String,
    kind: FlowKind,
    step: Step,
    /// The identifier given at the identifier step (two-step providers).
    email: Option<String>,
    /// The session this flow signed in (or started signed in).
    session: Option<String>,
}

#[derive(Debug, Clone)]
struct Session {
    provider: String,
    email: String,
    /// Sudo mode confirmed (password re-entered).
    sudo: bool,
    /// Per-session anti-forgery token for the state-changing forms.
    csrf: String,
}

#[derive(Debug, Clone)]
struct IssuedCode {
    provider: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    scopes: Vec<String>,
    email: String,
    used: bool,
}

#[derive(Debug, Clone)]
struct Pat {
    permissions: Vec<String>,
    expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
struct DeepControl {
    code_challenge: String,
    approved_for: Option<String>,
}

/// The vendor fixtures' state (kept apart from the M0 login-page toggles).
#[derive(Default)]
pub(crate) struct VendorState {
    config: VendorConfig,
    counter: u64,
    flows: HashMap<String, Flow>,
    sessions: HashMap<String, Session>,
    codes: HashMap<String, IssuedCode>,
    pats: HashMap<String, Pat>,
    api_keys: HashMap<String, String>,
    deep: HashMap<String, DeepControl>,
    report: VendorReport,
}

impl VendorState {
    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        let mut bytes = [0u8; 12];
        OsRng.fill_bytes(&mut bytes);
        format!(
            "{prefix}{}-{}",
            self.counter,
            data_encoding::HEXLOWER.encode(&bytes)
        )
    }

    fn bump(map: &mut BTreeMap<String, u64>, provider: &str) {
        *map.entry(provider.to_string()).or_default() += 1;
    }
}

/// The vendor routes (merged into [`crate::build_router`]).
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/vendor/config", get(get_config).post(set_config))
        .route("/api/vendor/report", get(report))
        .route("/api/vendor/reset", post(reset))
        // OAuth (openai, xai, google).
        .route(
            "/vendor/:p/.well-known/openid-configuration",
            get(discovery),
        )
        .route("/vendor/:p/oauth/authorize", get(authorize))
        .route("/vendor/:p/oauth/token", post(token))
        .route("/vendor/:p/oauth/callback", get(callback_capture))
        // Sign-in (all providers) and its steps.
        .route("/vendor/:p/login", get(login_get).post(login_post))
        .route("/vendor/:p/signin", get(google_signin))
        // GitHub fine-grained PAT.
        .route(
            "/vendor/:p/settings/personal-access-tokens/new",
            get(pat_form),
        )
        .route(
            "/vendor/:p/settings/personal-access-tokens",
            post(pat_create),
        )
        .route("/vendor/:p/api/copilot", get(github_copilot))
        // Cursor dashboard API key + native login.
        .route(
            "/vendor/:p/dashboard/api-keys",
            get(api_keys_page).post(api_key_create),
        )
        .route("/vendor/:p/api/whoami", get(cursor_whoami))
        .route("/vendor/:p/loginDeepControl", get(deep_control))
        .route("/vendor/:p/auth/poll", get(deep_poll))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

impl AppState {
    fn with_vendor<R>(&self, f: impl FnOnce(&mut VendorState) -> R) -> R {
        f(&mut self.vendor.lock().expect("vendor lock"))
    }
}

pub(crate) fn new_state() -> Arc<Mutex<VendorState>> {
    Arc::new(Mutex::new(VendorState::default()))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn html(title: &str, body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>{}</title></head><body>{body}</body></html>",
        escape(title)
    ))
}

fn known(provider: &str) -> bool {
    VENDOR_PROVIDERS.contains(&provider)
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "unknown vendor fixture").into_response()
}

fn session_cookie_name(provider: &str) -> String {
    format!("vendor_{provider}_sid")
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|pair| {
        let (n, v) = pair.trim().split_once('=')?;
        (n == name).then(|| v.to_string())
    })
}

fn set_cookie(response: &mut Response, name: &str, value: &str, provider: &str) {
    let cookie = format!("{name}={value}; Path=/vendor/{provider}; HttpOnly; SameSite=Lax");
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ").map(str::to_string)
}

/// The signed-in session of the request for `provider`, when it has one.
fn session_of(
    state: &VendorState,
    headers: &HeaderMap,
    provider: &str,
) -> Option<(String, Session)> {
    let sid = cookie_value(headers, &session_cookie_name(provider))?;
    let session = state.sessions.get(&sid)?;
    (session.provider == provider).then(|| (sid, session.clone()))
}

/// `true` when `uri` is a loopback redirect URI (RFC 8252 section 7.3).
fn is_loopback_redirect(uri: &str) -> bool {
    let Ok(url) = url::Url::parse(uri) else {
        return false;
    };
    url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && url.fragment().is_none()
}

fn pkce_challenge(verifier: &str) -> String {
    BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()))
}

fn json_error(status: StatusCode, error: &str) -> Response {
    (status, Json(serde_json::json!({ "error": error }))).into_response()
}

// ---------------------------------------------------------------------------
// Config / report
// ---------------------------------------------------------------------------

async fn get_config(State(app): State<AppState>) -> Json<VendorConfig> {
    Json(app.with_vendor(|v| v.config))
}

async fn set_config(
    State(app): State<AppState>,
    Json(config): Json<VendorConfig>,
) -> Json<VendorConfig> {
    app.with_vendor(|v| v.config = config);
    Json(config)
}

async fn report(State(app): State<AppState>) -> Json<VendorReport> {
    Json(app.with_vendor(|v| v.report.clone()))
}

/// Forget every flow, session, code and issued credential, and the report
/// (the toggles stay).
async fn reset(State(app): State<AppState>) -> Json<serde_json::Value> {
    app.with_vendor(|v| {
        let config = v.config;
        *v = VendorState {
            config,
            ..VendorState::default()
        };
    });
    Json(serde_json::json!({ "reset": true }))
}

// ---------------------------------------------------------------------------
// OAuth: discovery, authorize, token
// ---------------------------------------------------------------------------

/// OpenID Connect discovery document (<https://openid.net/specs/openid-connect-discovery-1_0.html>).
/// The issuer is derived from the request `Host`, so it names the fixture itself.
async fn discovery(Path(p): Path<String>, headers: HeaderMap) -> Response {
    if oauth_client_id(&p).is_none() {
        return not_found();
    }
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("127.0.0.1");
    let issuer = format!("http://{host}/vendor/{p}");
    Json(serde_json::json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "code_challenge_methods_supported": ["S256"],
        "response_types_supported": ["code"],
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct AuthorizeQuery {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    scope: Option<String>,
}

async fn authorize(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let Some(expected_client) = oauth_client_id(&p) else {
        return not_found();
    };
    let invalid = |why: &str| {
        (
            StatusCode::BAD_REQUEST,
            html(
                "authorization error",
                &format!("<h1 data-testid=\"login-error\">{}</h1>", escape(why)),
            ),
        )
            .into_response()
    };
    if q.response_type.as_deref() != Some("code") {
        return invalid("unsupported response_type");
    }
    if q.client_id.as_deref() != Some(expected_client) {
        return invalid("unknown client");
    }
    let Some(redirect_uri) = q.redirect_uri.filter(|u| is_loopback_redirect(u)) else {
        return invalid("redirect_uri must be a loopback URI");
    };
    let Some(state_param) = q.state.filter(|s| s.len() >= 8) else {
        return invalid("state is required");
    };
    if q.code_challenge_method.as_deref() != Some("S256") {
        return invalid("PKCE S256 is required");
    }
    let Some(code_challenge) = q.code_challenge.filter(|c| c.len() >= 43) else {
        return invalid("code_challenge is required");
    };
    // The requested scopes must be a subset of what this client may ask for; a
    // client asking for more is refused rather than silently trimmed.
    let allowed = consent_scopes(&p);
    let scopes: Vec<String> = q
        .scope
        .as_deref()
        .map(|s| s.split([' ', '+']).filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_else(|| allowed.iter().map(|s| s.to_string()).collect());
    if scopes.iter().any(|s| !allowed.contains(&s.as_str())) {
        return invalid("scope not permitted for this client");
    }

    let flow_id = app.with_vendor(|v| {
        let existing = session_of(v, &headers, &p);
        let step = match (&existing, p.as_str()) {
            (Some(_), "google") => Step::Chooser,
            (Some(_), _) => Step::Consent,
            (None, "xai") => Step::Credentials,
            (None, _) => Step::Identifier,
        };
        let id = v.next_id("flow-");
        v.flows.insert(
            id.clone(),
            Flow {
                provider: p.clone(),
                kind: FlowKind::Oauth {
                    client_id: expected_client.to_string(),
                    redirect_uri,
                    state: state_param,
                    code_challenge,
                    scopes,
                },
                step,
                email: existing.as_ref().map(|(_, s)| s.email.clone()),
                session: existing.map(|(sid, _)| sid),
            },
        );
        id
    });
    Redirect::to(&format!("/vendor/{p}/login?flow={flow_id}")).into_response()
}

#[derive(Debug, Deserialize)]
struct TokenForm {
    grant_type: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
}

async fn token(
    Path(p): Path<String>,
    State(app): State<AppState>,
    Form(form): Form<TokenForm>,
) -> Response {
    let Some(expected_client) = oauth_client_id(&p) else {
        return not_found();
    };
    if form.grant_type.as_deref() != Some("authorization_code") {
        return json_error(StatusCode::BAD_REQUEST, "unsupported_grant_type");
    }
    let (Some(code), Some(redirect_uri), Some(client_id), Some(verifier)) = (
        form.code,
        form.redirect_uri,
        form.client_id,
        form.code_verifier,
    ) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if client_id != expected_client {
        return json_error(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    let issued = app.with_vendor(|v| {
        let Some(entry) = v.codes.get_mut(&code) else {
            return Err("invalid_grant");
        };
        if entry.provider != p {
            return Err("invalid_grant");
        }
        if entry.used {
            VendorState::bump(&mut v.report.code_replays, &p);
            return Err("invalid_grant");
        }
        // Single use: the code is spent even when the rest of the request is
        // wrong, as a real authorization server spends it on first redemption.
        entry.used = true;
        if entry.client_id != client_id || entry.redirect_uri != redirect_uri {
            return Err("invalid_grant");
        }
        if pkce_challenge(&verifier) != entry.code_challenge {
            return Err("invalid_grant");
        }
        let entry = entry.clone();
        let n = v.counter + 1;
        v.counter = n;
        VendorState::bump(&mut v.report.credentials_issued, &p);
        Ok((entry, n))
    });
    let (entry, n) = match issued {
        Ok(ok) => ok,
        Err(error) => return json_error(StatusCode::BAD_REQUEST, error),
    };
    let expires_in = 3600;
    let body = match p.as_str() {
        "openai" => serde_json::json!({
            "id_token": format!("fixture-openai-id-{n}"),
            "access_token": format!("fixture-openai-access-{n}"),
            "refresh_token": format!("fixture-openai-refresh-{n}"),
            "account_id": "acct-fixture-0001",
            "token_type": "Bearer",
            "expires_in": expires_in,
        }),
        "xai" => serde_json::json!({
            "id_token": format!("fixture-xai-id-{n}"),
            "access_token": format!("fixture-xai-access-{n}"),
            "refresh_token": format!("fixture-xai-refresh-{n}"),
            "token_type": "Bearer",
            "expires_in": expires_in,
            "user_id": "user-fixture-0001",
            "email": entry.email,
        }),
        // Google refresh tokens do not rotate: the same refresh token is issued
        // on every grant for the same account.
        _ => serde_json::json!({
            "id_token": format!("fixture-google-id-{n}"),
            "access_token": format!("fixture-google-access-{n}"),
            "refresh_token": "fixture-google-refresh-stable",
            "token_type": "Bearer",
            "expires_in": expires_in,
            "scope": entry.scopes.join(" "),
        }),
    };
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// A fixture-hosted stand-in for the CLI's loopback listener, for browsers that
/// cannot be told to stop at a loopback redirect. It shows the code and state
/// the redirect carried and nothing else.
async fn callback_capture(Path(p): Path<String>, Query(q): Query<CallbackQuery>) -> Response {
    if oauth_client_id(&p).is_none() {
        return not_found();
    }
    let body = match (q.code, q.error) {
        (Some(code), _) => format!(
            "<h1 data-testid=\"oauth-callback\">Authorization received</h1>\
             <code data-testid=\"oauth-code\">{}</code>\
             <span data-testid=\"oauth-state\">{}</span>",
            escape(&code),
            escape(&q.state.unwrap_or_default())
        ),
        (None, error) => format!(
            "<h1 data-testid=\"oauth-error\">{}</h1>",
            escape(&error.unwrap_or_else(|| "no code".into()))
        ),
    };
    html("callback", &body).into_response()
}

// ---------------------------------------------------------------------------
// Sign-in pages
// ---------------------------------------------------------------------------

/// The inline script every sign-in form carries: it fills the hidden `signals`
/// field with what a vendor's bot defense reads off the browser.
const SIGNALS_SNIPPET: &str = "<input type=\"hidden\" name=\"signals\" id=\"signals\" value=\"\">\
     <script>document.getElementById('signals').value = \
     JSON.stringify({webdriver: navigator.webdriver === true});</script>";

fn page_for(provider: &str, flow_id: &str, flow: &Flow, error: Option<&str>) -> Response {
    let action = format!("/vendor/{provider}/login");
    let hidden = format!(
        "<input type=\"hidden\" name=\"flow\" value=\"{}\">",
        escape(flow_id)
    );
    let error_html = error
        .map(|e| format!("<p data-testid=\"login-error\">{}</p>", escape(e)))
        .unwrap_or_default();
    let form = |inner: &str| {
        format!("<form method=\"post\" action=\"{action}\">{hidden}{inner}{SIGNALS_SNIPPET}</form>")
    };
    let body = match flow.step {
        Step::Identifier => format!(
            "<h1 data-testid=\"identifier-title\">Sign in</h1>{error_html}{}",
            form(
                "<label>Email <input data-testid=\"email\" name=\"email\" type=\"text\"></label>\
                 <button data-testid=\"identifier-continue\" type=\"submit\">Continue</button>"
            )
        ),
        Step::Password => {
            let who = flow.email.as_deref().unwrap_or_default();
            format!(
                "<h1 data-testid=\"password-title\">Enter your password</h1>\
                 <p data-testid=\"password-account\">{}</p>{error_html}{}",
                escape(who),
                form(
                    "<label>Password <input data-testid=\"password\" name=\"password\" \
                     type=\"password\"></label>\
                     <button data-testid=\"password-continue\" type=\"submit\">Continue</button>"
                )
            )
        }
        Step::Credentials => format!(
            "<h1 data-testid=\"signin-title\">Sign in</h1>{error_html}{}",
            form(
                "<label>Email <input data-testid=\"email\" name=\"email\" type=\"text\"></label>\
                 <label>Password <input data-testid=\"password\" name=\"password\" \
                 type=\"password\"></label>\
                 <button data-testid=\"submit\" type=\"submit\">Sign in</button>"
            )
        ),
        Step::Challenge => format!(
            "<h1 data-testid=\"totp-title\">Two-step verification</h1>{error_html}{}",
            form(
                "<label>Code <input data-testid=\"totp-code\" name=\"code\" type=\"text\"></label>\
                 <button data-testid=\"totp-submit\" type=\"submit\">Verify</button>"
            )
        ),
        Step::Chooser => {
            let email = flow.email.as_deref().unwrap_or_default();
            format!(
                "<h1 data-testid=\"chooser-title\">Choose an account</h1>\
                 <ul><li data-testid=\"chooser-account\">{}</li></ul>{}",
                escape(email),
                form(&format!(
                    "<input type=\"hidden\" name=\"account\" value=\"{}\">\
                     <button data-testid=\"chooser-continue\" type=\"submit\">Continue</button>",
                    escape(email)
                ))
            )
        }
        Step::Consent => {
            let client = consent_client_label(provider);
            let scopes: Vec<String> = match &flow.kind {
                FlowKind::Oauth { scopes, .. } => scopes.clone(),
                _ => consent_scopes(provider).iter().map(|s| s.to_string()).collect(),
            };
            let scope_items: String = scopes
                .iter()
                .map(|s| format!("<li data-testid=\"consent-scope\">{}</li>", escape(s)))
                .collect();
            format!(
                "<h1 data-testid=\"consent-title\">Authorize access</h1>\
                 <p>Requesting application: <b data-testid=\"consent-client\">{}</b></p>\
                 <ul>{scope_items}</ul>{}",
                escape(client),
                form(
                    "<button data-testid=\"consent-allow\" name=\"decision\" value=\"allow\" \
                     type=\"submit\">Allow</button>\
                     <button data-testid=\"consent-deny\" name=\"decision\" value=\"deny\" \
                     type=\"submit\">Deny</button>"
                )
            )
        }
    };
    let status = if error.is_some() {
        StatusCode::UNAUTHORIZED
    } else {
        StatusCode::OK
    };
    (status, html(&format!("{provider} sign in"), &body)).into_response()
}

fn flagged_page() -> Response {
    (
        StatusCode::FORBIDDEN,
        html(
            "unusual activity",
            "<h1 data-testid=\"automation-flagged\">This browser could not be verified</h1>",
        ),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct FlowQuery {
    flow: Option<String>,
}

async fn login_get(
    Path(p): Path<String>,
    State(app): State<AppState>,
    Query(q): Query<FlowQuery>,
) -> Response {
    if !known(&p) {
        return not_found();
    }
    let Some(flow_id) = q.flow else {
        return (
            StatusCode::BAD_REQUEST,
            html(
                "sign in",
                "<h1 data-testid=\"login-error\">Missing flow</h1>",
            ),
        )
            .into_response();
    };
    match app.with_vendor(|v| v.flows.get(&flow_id).cloned()) {
        Some(flow) if flow.provider == p => page_for(&p, &flow_id, &flow, None),
        _ => (
            StatusCode::NOT_FOUND,
            html(
                "sign in",
                "<h1 data-testid=\"login-error\">Unknown or expired flow</h1>",
            ),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
struct LoginForm {
    flow: Option<String>,
    email: Option<String>,
    password: Option<String>,
    code: Option<String>,
    decision: Option<String>,
    account: Option<String>,
    signals: Option<String>,
}

/// `true` when the submission looks automated to a vendor that checks.
fn looks_automated(headers: &HeaderMap, signals: Option<&str>) -> bool {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    let ua_flag = ua.contains("HeadlessChrome") || ua.contains("Electron/");
    let webdriver = signals
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.get("webdriver").and_then(|w| w.as_bool()))
        .unwrap_or(false);
    ua_flag || webdriver
}

/// What one sign-in submission resolves to; the response (and the session
/// cookie that rides on it) is built from this outside the state lock.
enum Outcome {
    /// Render the flow's current step, optionally with an error, optionally
    /// setting the freshly authenticated session's cookie.
    Render {
        flow: Flow,
        error: Option<&'static str>,
        sid: Option<String>,
    },
    Flagged,
    Redirect {
        to: String,
        sid: Option<String>,
    },
    Page(Response),
    Unknown,
}

/// Attach the session cookie(s) of an authenticated browser to `response`.
fn attach_session(response: &mut Response, provider: &str, sid: &str, config: VendorConfig) {
    set_cookie(response, &session_cookie_name(provider), sid, provider);
    // Google binds the session to the device (DBSC-style): the extra cookie's
    // name carries the marker the session-migration policy looks for, so a
    // captured session is recognizably not portable.
    if provider == "google" && config.google_device_bound {
        set_cookie(response, "google_dbsc_bound", "1", provider);
    }
}

/// What follows a completed sign-in (and second factor, when required).
fn after_auth(v: &mut VendorState, flow_id: &str, mut flow: Flow, p: &str, sid: String) -> Outcome {
    match flow.kind.clone() {
        FlowKind::Oauth { .. } | FlowKind::DeepControl { .. } => {
            flow.step = if p == "google" && matches!(flow.kind, FlowKind::Oauth { .. }) {
                Step::Chooser
            } else {
                Step::Consent
            };
            v.flows.insert(flow_id.to_string(), flow.clone());
            Outcome::Render {
                flow,
                error: None,
                sid: Some(sid),
            }
        }
        FlowKind::Signin { return_to } | FlowKind::Sudo { return_to } => {
            v.flows.remove(flow_id);
            Outcome::Redirect {
                to: return_to,
                sid: Some(sid),
            }
        }
    }
}

async fn login_post(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    if !known(&p) {
        return not_found();
    }
    let Some(flow_id) = form.flow.clone() else {
        return not_found();
    };
    let cfg = app.config();
    let totp_seed = app.totp_secret();

    let (outcome, vendor_cfg) = app.with_vendor(|v| {
        let vendor_cfg = v.config;
        let outcome = login_step(v, &p, &flow_id, &form, &headers, cfg, totp_seed.as_deref());
        (outcome, vendor_cfg)
    });

    match outcome {
        Outcome::Unknown => (
            StatusCode::NOT_FOUND,
            html(
                "sign in",
                "<h1 data-testid=\"login-error\">Unknown or expired flow</h1>",
            ),
        )
            .into_response(),
        Outcome::Flagged => flagged_page(),
        Outcome::Page(response) => response,
        Outcome::Render { flow, error, sid } => {
            let mut response = page_for(&p, &flow_id, &flow, error);
            if let Some(sid) = sid {
                attach_session(&mut response, &p, &sid, vendor_cfg);
            }
            response
        }
        Outcome::Redirect { to, sid } => {
            let mut response = Redirect::to(&to).into_response();
            if let Some(sid) = sid {
                attach_session(&mut response, &p, &sid, vendor_cfg);
            }
            response
        }
    }
}

/// Advance one flow by one submission (called under the state lock).
fn login_step(
    v: &mut VendorState,
    p: &str,
    flow_id: &str,
    form: &LoginForm,
    headers: &HeaderMap,
    cfg: crate::ServerConfig,
    totp_seed: Option<&str>,
) -> Outcome {
    let Some(mut flow) = v.flows.get(flow_id).cloned().filter(|f| f.provider == p) else {
        return Outcome::Unknown;
    };
    if v.config.flag_automation && looks_automated(headers, form.signals.as_deref()) {
        v.report.flagged_blocks += 1;
        return Outcome::Flagged;
    }
    let render = |flow: Flow, error: Option<&'static str>| Outcome::Render {
        flow,
        error,
        sid: None,
    };
    match flow.step {
        Step::Identifier => {
            flow.email = form.email.clone().filter(|e| !e.is_empty());
            if flow.email.is_none() {
                return render(flow, Some("Enter your email address"));
            }
            flow.step = Step::Password;
            v.flows.insert(flow_id.to_string(), flow.clone());
            render(flow, None)
        }
        Step::Password | Step::Credentials => {
            // A sudo flow re-checks the password of the already signed-in
            // session instead of taking an identifier.
            let sudo_email = match (&flow.kind, &flow.session) {
                (FlowKind::Sudo { .. }, Some(sid)) => v.sessions.get(sid).map(|s| s.email.clone()),
                _ => None,
            };
            let email = sudo_email.or_else(|| {
                if flow.step == Step::Credentials {
                    form.email.clone()
                } else {
                    flow.email.clone()
                }
            });
            let ok = !cfg.failure
                && email.as_deref() == Some(FIXTURE_EMAIL)
                && form.password.as_deref() == Some(FIXTURE_PASSWORD);
            if !ok {
                return render(flow, Some("Incorrect email or password"));
            }
            VendorState::bump(&mut v.report.sign_ins, p);
            flow.email = email.clone();
            if let FlowKind::Sudo { return_to } = flow.kind.clone() {
                if let Some(session) = flow.session.as_ref().and_then(|s| v.sessions.get_mut(s)) {
                    session.sudo = true;
                }
                v.flows.remove(flow_id);
                return Outcome::Redirect {
                    to: return_to,
                    sid: None,
                };
            }
            let sid = match flow.session.clone() {
                Some(sid) => sid,
                None => {
                    let sid = v.next_id("sid-");
                    let csrf = v.next_id("csrf-");
                    v.sessions.insert(
                        sid.clone(),
                        Session {
                            provider: p.to_string(),
                            email: email.unwrap_or_default(),
                            sudo: false,
                            csrf,
                        },
                    );
                    sid
                }
            };
            flow.session = Some(sid.clone());
            if cfg.require_2fa {
                flow.step = Step::Challenge;
                v.flows.insert(flow_id.to_string(), flow.clone());
                return render(flow, None);
            }
            after_auth(v, flow_id, flow, p, sid)
        }
        Step::Challenge => {
            let sid = flow.session.clone().unwrap_or_default();
            let code_ok = match totp_seed {
                Some(seed) => crate::webauthn_rp::verify_totp(
                    seed,
                    form.code.as_deref().unwrap_or_default(),
                    chrono::Utc::now().timestamp(),
                ),
                // M0 back-compat: with no enrolled seed any code passes.
                None => true,
            };
            if cfg.failure || !code_ok {
                return render(flow, Some("Incorrect verification code"));
            }
            VendorState::bump(&mut v.report.second_factors, p);
            after_auth(v, flow_id, flow, p, sid)
        }
        Step::Chooser => {
            let session_email = flow
                .session
                .as_ref()
                .and_then(|sid| v.sessions.get(sid))
                .map(|s| s.email.clone());
            if form.account.is_none() || form.account != session_email {
                return render(flow, Some("Choose the signed-in account"));
            }
            flow.step = Step::Consent;
            v.flows.insert(flow_id.to_string(), flow.clone());
            render(flow, None)
        }
        Step::Consent => consent_step(v, p, flow_id, flow, form),
    }
}

fn consent_step(
    v: &mut VendorState,
    p: &str,
    flow_id: &str,
    flow: Flow,
    form: &LoginForm,
) -> Outcome {
    let allow = form.decision.as_deref() == Some("allow");
    match flow.kind.clone() {
        FlowKind::Oauth {
            client_id,
            redirect_uri,
            state,
            code_challenge,
            scopes,
        } => {
            v.flows.remove(flow_id);
            let sep = if redirect_uri.contains('?') { '&' } else { '?' };
            if !allow {
                VendorState::bump(&mut v.report.consents_denied, p);
                return Outcome::Redirect {
                    to: format!("{redirect_uri}{sep}error=access_denied&state={state}"),
                    sid: None,
                };
            }
            VendorState::bump(&mut v.report.consents_approved, p);
            let code = v.next_id("code-");
            v.codes.insert(
                code.clone(),
                IssuedCode {
                    provider: p.to_string(),
                    client_id,
                    redirect_uri: redirect_uri.clone(),
                    code_challenge,
                    scopes,
                    email: flow.email.clone().unwrap_or_default(),
                    used: false,
                },
            );
            Outcome::Redirect {
                to: format!("{redirect_uri}{sep}code={code}&state={state}"),
                sid: None,
            }
        }
        FlowKind::DeepControl { uuid } => {
            v.flows.remove(flow_id);
            if !allow {
                VendorState::bump(&mut v.report.consents_denied, p);
                return Outcome::Page(
                    html(
                        "denied",
                        "<h1 data-testid=\"approval-denied\">Login denied</h1>",
                    )
                    .into_response(),
                );
            }
            VendorState::bump(&mut v.report.consents_approved, p);
            if let Some(deep) = v.deep.get_mut(&uuid) {
                deep.approved_for = flow.email.clone();
            }
            Outcome::Page(
                html(
                    "approved",
                    "<h1 data-testid=\"approval-done\">You can return to your terminal</h1>",
                )
                .into_response(),
            )
        }
        _ => Outcome::Unknown,
    }
}

// ---------------------------------------------------------------------------
// Google: the interactive sign-in the operator completes in a real browser
// ---------------------------------------------------------------------------

/// The account page. Signed in: the account chip (`account-chip`). Otherwise
/// the sign-in flow starts. A vendor that flags automation refuses even to show
/// the page to an automated browser.
async fn google_signin(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if p != "google" {
        return not_found();
    }
    let outcome = app.with_vendor(|v| {
        if v.config.flag_automation && looks_automated(&headers, None) {
            v.report.flagged_blocks += 1;
            return Err(());
        }
        match session_of(v, &headers, "google") {
            Some((_, session)) => Ok(Ok(session.email)),
            None => {
                let id = v.next_id("flow-");
                v.flows.insert(
                    id.clone(),
                    Flow {
                        provider: "google".into(),
                        kind: FlowKind::Signin {
                            return_to: "/vendor/google/signin".into(),
                        },
                        step: Step::Identifier,
                        email: None,
                        session: None,
                    },
                );
                Ok(Err(id))
            }
        }
    });
    match outcome {
        Err(()) => flagged_page(),
        Ok(Ok(email)) => html(
            "account",
            &format!(
                "<h1 data-testid=\"signed-in-title\">Your account</h1>\
                 <span data-testid=\"account-chip\">{}</span>",
                escape(&email)
            ),
        )
        .into_response(),
        Ok(Err(flow_id)) => {
            Redirect::to(&format!("/vendor/google/login?flow={flow_id}")).into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// GitHub: fine-grained personal access token
// ---------------------------------------------------------------------------

const PAT_FORM_PATH: &str = "/vendor/github/settings/personal-access-tokens/new";

/// Start a sign-in (or sudo) flow that returns to `return_to`, and redirect to it.
fn start_flow(
    v: &mut VendorState,
    provider: &str,
    kind: FlowKind,
    step: Step,
    session: Option<(String, Session)>,
) -> Response {
    let id = v.next_id("flow-");
    v.flows.insert(
        id.clone(),
        Flow {
            provider: provider.to_string(),
            kind,
            step,
            email: session.as_ref().map(|(_, s)| s.email.clone()),
            session: session.map(|(sid, _)| sid),
        },
    );
    Redirect::to(&format!("/vendor/{provider}/login?flow={id}")).into_response()
}

async fn pat_form(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if p != "github" {
        return not_found();
    }
    app.with_vendor(|v| match session_of(v, &headers, "github") {
        None => start_flow(
            v,
            "github",
            FlowKind::Signin {
                return_to: PAT_FORM_PATH.into(),
            },
            Step::Credentials,
            None,
        ),
        Some((sid, session)) if !session.sudo => start_flow(
            v,
            "github",
            FlowKind::Sudo {
                return_to: PAT_FORM_PATH.into(),
            },
            Step::Password,
            Some((sid, session)),
        ),
        Some((_, session)) => html(
            "new token",
            &format!(
                "<h1 data-testid=\"pat-form-title\">New fine-grained personal access token</h1>\
                 <form method=\"post\" action=\"/vendor/github/settings/personal-access-tokens\">\
                 <input type=\"hidden\" name=\"authenticity_token\" value=\"{}\">\
                 <label>Token name <input data-testid=\"pat-name\" name=\"name\" type=\"text\"></label>\
                 <label>Expiration (days) <input data-testid=\"pat-expiration\" \
                 name=\"expiration_days\" type=\"text\" value=\"30\"></label>\
                 <label><input data-testid=\"pat-permission-copilot-requests\" \
                 name=\"permission_copilot_requests\" type=\"checkbox\"> Copilot Requests</label>\
                 <label><input data-testid=\"pat-permission-contents\" \
                 name=\"permission_contents\" type=\"checkbox\"> Contents</label>\
                 <label><input data-testid=\"pat-permission-issues\" \
                 name=\"permission_issues\" type=\"checkbox\"> Issues</label>\
                 <button data-testid=\"pat-generate\" type=\"submit\">Generate token</button>\
                 </form>",
                escape(&session.csrf)
            ),
        )
        .into_response(),
    })
}

#[derive(Debug, Deserialize)]
struct PatForm {
    authenticity_token: Option<String>,
    name: Option<String>,
    expiration_days: Option<String>,
    permission_copilot_requests: Option<String>,
    permission_contents: Option<String>,
    permission_issues: Option<String>,
}

async fn pat_create(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PatForm>,
) -> Response {
    if p != "github" {
        return not_found();
    }
    app.with_vendor(|v| {
        let Some((_, session)) = session_of(v, &headers, "github") else {
            return (StatusCode::UNAUTHORIZED, "sign in first").into_response();
        };
        if !session.sudo || form.authenticity_token.as_deref() != Some(session.csrf.as_str()) {
            return (StatusCode::FORBIDDEN, "stale or forged form").into_response();
        }
        if form.name.as_deref().is_none_or(str::is_empty) {
            return (StatusCode::UNPROCESSABLE_ENTITY, "a token name is required").into_response();
        }
        let requested: u32 = form
            .expiration_days
            .as_deref()
            .and_then(|d| d.trim().parse().ok())
            .unwrap_or(30);
        let days = requested.clamp(1, v.config.pat_max_days);
        let mut permissions = Vec::new();
        for (flag, name) in [
            (&form.permission_copilot_requests, "copilot_requests"),
            (&form.permission_contents, "contents"),
            (&form.permission_issues, "issues"),
        ] {
            if flag.is_some() {
                permissions.push(name.to_string());
            }
        }
        let token = format!("github_pat_FIXTURE_{}", v.next_id(""));
        let expires_at = chrono::Utc::now() + chrono::Duration::days(i64::from(days));
        v.pats.insert(
            token.clone(),
            Pat {
                permissions: permissions.clone(),
                expires_at,
            },
        );
        VendorState::bump(&mut v.report.credentials_issued, "github");
        let items: String = permissions
            .iter()
            .map(|p| format!("<li data-testid=\"pat-permission\">{}</li>", escape(p)))
            .collect();
        html(
            "token created",
            &format!(
                "<h1 data-testid=\"pat-created-title\">Token created</h1>\
                 <code data-testid=\"pat-token\">{}</code>\
                 <span data-testid=\"pat-expiry\">{}</span><ul>{items}</ul>",
                escape(&token),
                expires_at.to_rfc3339()
            ),
        )
        .into_response()
    })
}

/// A Copilot-gated API call: accepted only for a live PAT that holds the
/// `copilot_requests` permission.
async fn github_copilot(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if p != "github" {
        return not_found();
    }
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "missing_token");
    };
    app.with_vendor(|v| match v.pats.get(&token) {
        None => json_error(StatusCode::UNAUTHORIZED, "bad_credentials"),
        Some(pat) if pat.expires_at <= chrono::Utc::now() => {
            json_error(StatusCode::UNAUTHORIZED, "token_expired")
        }
        Some(pat) if !pat.permissions.iter().any(|p| p == "copilot_requests") => {
            json_error(StatusCode::FORBIDDEN, "missing_copilot_requests")
        }
        Some(pat) => Json(serde_json::json!({
            "login": "fixture-user",
            "permissions": pat.permissions,
        }))
        .into_response(),
    })
}

// ---------------------------------------------------------------------------
// Cursor: dashboard API key and CLI native login
// ---------------------------------------------------------------------------

const API_KEYS_PATH: &str = "/vendor/cursor/dashboard/api-keys";

async fn api_keys_page(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if p != "cursor" {
        return not_found();
    }
    app.with_vendor(|v| match session_of(v, &headers, "cursor") {
        None => start_flow(
            v,
            "cursor",
            FlowKind::Signin {
                return_to: API_KEYS_PATH.into(),
            },
            Step::Credentials,
            None,
        ),
        Some((_, session)) => html(
            "api keys",
            &format!(
                "<h1 data-testid=\"api-keys-title\">API keys</h1>\
                 <form method=\"post\" action=\"{API_KEYS_PATH}\">\
                 <input type=\"hidden\" name=\"authenticity_token\" value=\"{}\">\
                 <label>Key name <input data-testid=\"api-key-name\" name=\"name\" type=\"text\"></label>\
                 <button data-testid=\"api-key-create\" type=\"submit\">Create key</button></form>",
                escape(&session.csrf)
            ),
        )
        .into_response(),
    })
}

#[derive(Debug, Deserialize)]
struct ApiKeyForm {
    authenticity_token: Option<String>,
    name: Option<String>,
}

async fn api_key_create(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<ApiKeyForm>,
) -> Response {
    if p != "cursor" {
        return not_found();
    }
    app.with_vendor(|v| {
        let Some((_, session)) = session_of(v, &headers, "cursor") else {
            return (StatusCode::UNAUTHORIZED, "sign in first").into_response();
        };
        if form.authenticity_token.as_deref() != Some(session.csrf.as_str()) {
            return (StatusCode::FORBIDDEN, "stale or forged form").into_response();
        }
        if form.name.as_deref().is_none_or(str::is_empty) {
            return (StatusCode::UNPROCESSABLE_ENTITY, "a key name is required").into_response();
        }
        let key = format!("crsr_fixture_{}", v.next_id(""));
        v.api_keys.insert(key.clone(), session.email);
        VendorState::bump(&mut v.report.credentials_issued, "cursor");
        html(
            "key created",
            &format!(
                "<h1 data-testid=\"api-key-created-title\">Key created</h1>\
                 <code data-testid=\"api-key-token\">{}</code>",
                escape(&key)
            ),
        )
        .into_response()
    })
}

async fn cursor_whoami(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if p != "cursor" {
        return not_found();
    }
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "missing_token");
    };
    app.with_vendor(|v| match v.api_keys.get(&token) {
        Some(email) => Json(serde_json::json!({ "email": email })).into_response(),
        None => json_error(StatusCode::UNAUTHORIZED, "bad_key"),
    })
}

#[derive(Debug, Deserialize)]
struct DeepQuery {
    challenge: Option<String>,
    uuid: Option<String>,
    mode: Option<String>,
}

/// The browser half of the CLI native login: the CLI opens this URL with a PKCE
/// challenge and a device uuid, the signed-in user approves, and the CLI polls
/// [`deep_poll`] with the verifier.
async fn deep_control(
    Path(p): Path<String>,
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DeepQuery>,
) -> Response {
    if p != "cursor" {
        return not_found();
    }
    let (Some(challenge), Some(uuid)) = (q.challenge, q.uuid) else {
        return (StatusCode::BAD_REQUEST, "challenge and uuid are required").into_response();
    };
    if q.mode.as_deref() != Some("login") || challenge.len() < 43 || uuid.len() < 8 {
        return (StatusCode::BAD_REQUEST, "malformed native-login request").into_response();
    }
    app.with_vendor(|v| {
        v.deep.insert(
            uuid.clone(),
            DeepControl {
                code_challenge: challenge,
                approved_for: None,
            },
        );
        let session = session_of(v, &headers, "cursor");
        let step = if session.is_some() {
            Step::Consent
        } else {
            Step::Credentials
        };
        start_flow(v, "cursor", FlowKind::DeepControl { uuid }, step, session)
    })
}

#[derive(Debug, Deserialize)]
struct PollQuery {
    uuid: Option<String>,
    verifier: Option<String>,
}

async fn deep_poll(
    Path(p): Path<String>,
    State(app): State<AppState>,
    Query(q): Query<PollQuery>,
) -> Response {
    if p != "cursor" {
        return not_found();
    }
    let (Some(uuid), Some(verifier)) = (q.uuid, q.verifier) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    app.with_vendor(|v| {
        let Some(deep) = v.deep.get(&uuid).cloned() else {
            return json_error(StatusCode::NOT_FOUND, "unknown_login");
        };
        if pkce_challenge(&verifier) != deep.code_challenge {
            return json_error(StatusCode::NOT_FOUND, "unknown_login");
        }
        if deep.approved_for.is_none() {
            return json_error(StatusCode::NOT_FOUND, "pending");
        }
        v.deep.remove(&uuid);
        let n = v.counter + 1;
        v.counter = n;
        VendorState::bump(&mut v.report.credentials_issued, "cursor");
        Json(serde_json::json!({
            "accessToken": format!("fixture-cursor-access-{n}"),
            "refreshToken": format!("fixture-cursor-refresh-{n}"),
            "authId": "auth-fixture-0001",
        }))
        .into_response()
    })
}
