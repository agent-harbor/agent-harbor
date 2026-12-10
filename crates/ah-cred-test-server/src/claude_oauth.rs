// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mock provider's Claude Code full login (Cloud Sessions CLD-M1, the
//! hermetic counterpart of `specs/Credential-Minting-and-Sync.md` §
//! "Full-Login Consent Mint and Custody (CLD-M1)").
//!
//! Claude Code's `claude auth login --claudeai` is an OAuth 2.0
//! authorization-code grant with PKCE (RFC 7636, `S256`) against
//! `claude.com/cai/oauth/authorize` and `platform.claude.com/v1/oauth/token`,
//! followed by `GET api.anthropic.com/api/oauth/profile`. This module plays
//! all three hosts under one prefix, [`PREFIX`], so a test points the three
//! endpoints at `http://127.0.0.1:<port>/claude-oauth/...` and the held-login
//! refresher's `platform.claude.com` override at `.../claude-oauth`:
//!
//! * `GET {PREFIX}/cai/oauth/authorize`: validates the request as Claude's
//!   authorize endpoint must (client id, `response_type=code`, a loopback
//!   `http://localhost:<port>/callback` redirect, an `S256` challenge, a
//!   `state`). Signed in ([`ClaudeOauthScript::signed_in`]) it renders the
//!   consent page as seen live on 2026-12-10: the text "Claude Code would
//!   like to connect to your Claude chat account" in a paragraph (not a
//!   heading), one button named "Authorize" inside a real `<form
//!   method=post>`, a "Decline" button and "Logged in as <email>". Signed out it renders a claude.ai-like
//!   sign-in page (an "Email" field and a "Continue with email" button).
//! * With [`ClaudeOauthScript::redirect_to_origin`] set, `GET
//!   {PREFIX}/cai/oauth/authorize` answers `307` to
//!   `<origin>{PREFIX}/oauth/authorize?<the same query>`, as
//!   `claude.com/cai/oauth/authorize` answers `307` to
//!   `claude.ai/oauth/authorize` (measured 2026-12-10). `{PREFIX}/oauth/authorize`
//!   serves the same page and approval; a test names the second origin as
//!   another spelling of the loopback host (`http://localhost:<port>`), so
//!   the browser sees a real cross-origin hop.
//! * With [`ClaudeOauthScript::reauth`] set, the authorize page answers `307`
//!   to `{PREFIX}/login?reauth=1&from=logout&returnTo=…`, claude.ai's
//!   "Log in — Continue with your Claude.ai account to authenticate
//!   connections" page, rendered with the buttons seen live on 2026-12-10.
//! * `POST {PREFIX}/cai/oauth/authorize`: the approval. Issues a single-use
//!   authorization code bound to the request and answers `303` to
//!   `redirect_uri?code=…&state=…`; [`ClaudeOauthScript::refuse`] renders an
//!   "Authorization failed" page instead.
//! * `POST {PREFIX}/v1/oauth/token`: JSON grants. `authorization_code` checks
//!   the code, client, redirect and verifier and starts a token family;
//!   `refresh_token` (which must carry a `scope` within the family's grant,
//!   as Claude Code's refresh does and RFC 6749 §6 bounds) rotates the
//!   family's refresh token (single use) and answers a new access token. Presenting a retired refresh token revokes
//!   the whole family (reuse detection, RFC 9700 §4.14.2) and answers
//!   `400 invalid_grant`.
//! * `GET {PREFIX}/api/oauth/profile`: the account and organization of a live
//!   access token holding `user:profile`.
//! * `GET {PREFIX}/v1/code/sessions`: Claude Code's cloud-session list. `200`
//!   only for a live bearer whose grant holds both `user:sessions:claude_code`
//!   and `user:profile`; `403` for any other live bearer (what a
//!   `setup-token`, an inference-only grant, gets); `401` for an unknown,
//!   expired or revoked one.
//!
//! [`crate::AppState::claude_oauth_report`] reports counts and SHA-256
//! digests only, never a token. Every identity and token is invented.

use std::collections::BTreeMap;

use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use chrono::{DateTime, Duration, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::AppState;

/// The path prefix every endpoint of this fixture is served under.
pub const PREFIX: &str = "/claude-oauth";
/// Claude Code's OAuth client id (the only client the fixture accepts).
pub const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// The scope a full login is granted when the script names none: what a Max
/// login recorded on 2026-11-16 (every requested scope but
/// `org:create_api_key`).
pub const DEFAULT_GRANTED_SCOPES: &str = "user:profile user:inference user:sessions:claude_code \
                                          user:mcp_servers user:file_upload user:plugins";
/// The scope of a `claude setup-token` grant (inference only).
pub const SETUP_TOKEN_SCOPES: &str = "user:inference";

/// An invented claude.ai account the browser is signed in to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeOauthAccount {
    /// `account.uuid`.
    pub account_uuid: String,
    /// `account.email` (invented).
    pub email: String,
    /// `organization.uuid`.
    pub organization_uuid: String,
    /// `organization.organization_type` (`claude_max`, `claude_pro`, ...).
    pub organization_type: String,
    /// `organization.rate_limit_tier`.
    pub rate_limit_tier: String,
}

/// How the fixture behaves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeOauthScript {
    /// The account the browser is signed in to; `None` is signed out.
    #[serde(default)]
    pub signed_in: Option<ClaudeOauthAccount>,
    /// The scope granted (space-separated); `None` is
    /// [`DEFAULT_GRANTED_SCOPES`].
    #[serde(default)]
    pub granted_scopes: Option<String>,
    /// Lifetime of each access token issued, in seconds.
    #[serde(default = "default_access_ttl")]
    pub access_ttl_secs: u64,
    /// When set, token answers carry `refresh_token_expires_in`.
    #[serde(default)]
    pub refresh_ttl_secs: Option<u64>,
    /// The approval is refused ("Authorization failed").
    #[serde(default)]
    pub refuse: bool,
    /// The origin (`http://localhost:<port>`) the claude.com authorize path
    /// redirects to (module docs); `None` serves the page directly.
    #[serde(default)]
    pub redirect_to_origin: Option<String>,
    /// The authorize page sends the browser to claude.ai's reauth login page
    /// whether or not it is signed in (module docs).
    #[serde(default)]
    pub reauth: bool,
}

fn default_access_ttl() -> u64 {
    8 * 3600
}

impl Default for ClaudeOauthScript {
    fn default() -> Self {
        Self {
            signed_in: None,
            granted_scopes: None,
            access_ttl_secs: default_access_ttl(),
            refresh_ttl_secs: None,
            refuse: false,
            redirect_to_origin: None,
            reauth: false,
        }
    }
}

/// What the fixture saw. Counts and digests only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeOauthReport {
    /// Consent pages rendered to a signed-in browser.
    pub consent_pages: u64,
    /// Sign-in pages rendered (signed out).
    pub sign_in_pages: u64,
    /// `307` answers of the claude.com authorize path to the second origin.
    pub origin_redirects: u64,
    /// claude.ai reauth login pages rendered.
    pub reauth_pages: u64,
    /// Authorize requests refused as invalid.
    pub invalid_authorize_requests: u64,
    /// Approvals that issued a code.
    pub codes_issued: u64,
    /// Codes redeemed.
    pub code_exchanges: u64,
    /// Refresh grants answered with a new pair.
    pub refreshes: u64,
    /// Retired refresh tokens presented (each revoked its family).
    pub reuse_detected: u64,
    /// Token requests refused for any other reason.
    pub token_rejections: u64,
    /// Profile requests answered `200`.
    pub profile_ok: u64,
    /// `GET /v1/code/sessions` answers by status code.
    pub sessions: BTreeMap<u16, u64>,
    /// SHA-256 (hex) of every refresh token issued, in order.
    pub refresh_tokens_issued_sha256: Vec<String>,
    /// SHA-256 (hex) of every access token issued, in order.
    pub access_tokens_issued_sha256: Vec<String>,
}

#[derive(Debug, Clone)]
struct PendingCode {
    redirect_uri: String,
    challenge: String,
    state: String,
    scopes: String,
    account: ClaudeOauthAccount,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct Family {
    account: ClaudeOauthAccount,
    scopes: String,
    current_refresh: String,
    revoked: bool,
}

#[derive(Debug, Clone)]
struct AccessGrant {
    family: Option<u64>,
    account: ClaudeOauthAccount,
    scopes: String,
    expires_at: DateTime<Utc>,
}

/// Who the browser is signed in to, asked at each authorize request instead
/// of [`ClaudeOauthScript::signed_in`] ([`crate::AppState::set_claude_oauth_signed_in_when`]).
pub type SignedInOracle = std::sync::Arc<dyn Fn() -> Option<ClaudeOauthAccount> + Send + Sync>;

#[derive(Default)]
struct Oracle(Option<SignedInOracle>);

impl std::fmt::Debug for Oracle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Oracle(set)"
        } else {
            "Oracle(none)"
        })
    }
}

/// The fixture's state.
#[derive(Debug, Default)]
pub(crate) struct ClaudeOauthState {
    script: ClaudeOauthScript,
    signed_in_when: Oracle,
    codes: BTreeMap<String, PendingCode>,
    families: BTreeMap<u64, Family>,
    /// Every refresh token ever issued → its family.
    refresh_tokens: BTreeMap<String, u64>,
    access: BTreeMap<String, AccessGrant>,
    next_family: u64,
    report: ClaudeOauthReport,
    /// The request of the last consent page rendered, which
    /// [`ClaudeOauthState::approve_shown_consent`] approves as a person's
    /// click would.
    shown_consent: Option<AuthorizeParams>,
}

impl ClaudeOauthState {
    /// Issue a code for `params` as the approval does: `None` when the
    /// browser is signed out, `Some(None)` when the script refuses.
    fn issue_code(&mut self, params: &AuthorizeParams) -> Option<Option<String>> {
        let account = self.signed_in()?;
        if self.script.refuse {
            return Some(None);
        }
        let code = random_token("mock-code-");
        let scopes = self
            .script
            .granted_scopes
            .clone()
            .unwrap_or_else(|| DEFAULT_GRANTED_SCOPES.to_string());
        self.codes.insert(
            code.clone(),
            PendingCode {
                redirect_uri: params.redirect_uri.clone(),
                challenge: params.code_challenge.clone(),
                state: params.state.clone(),
                scopes,
                account,
                expires_at: Utc::now() + Duration::minutes(10),
            },
        );
        self.report.codes_issued += 1;
        Some(Some(code))
    }

    /// Approve the last consent page rendered, as a person clicking
    /// Authorize in that window would, and answer the callback URL the
    /// browser would be redirected to (`None` when no consent page was shown
    /// or the approval issues no code). A test that hands the consent page
    /// to a person plays that person with it: the real page's Authorize
    /// needs an hCaptcha attestation automation does not get.
    pub(crate) fn approve_shown_consent(&mut self) -> Option<String> {
        let params = self.shown_consent.take()?;
        let code = self.issue_code(&params)??;
        let mut target = url::Url::parse(&params.redirect_uri).ok()?;
        target
            .query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &params.state);
        Some(target.to_string())
    }

    pub(crate) fn set_script(&mut self, script: ClaudeOauthScript) {
        self.script = script;
    }

    pub(crate) fn set_signed_in_when(&mut self, oracle: Option<SignedInOracle>) {
        self.signed_in_when = Oracle(oracle);
    }

    /// The account the browser is signed in to: the oracle's answer when one
    /// is set, else the script's.
    fn signed_in(&self) -> Option<ClaudeOauthAccount> {
        match &self.signed_in_when.0 {
            Some(oracle) => oracle(),
            None => self.script.signed_in.clone(),
        }
    }

    /// Revoke every token family: each refresh token issued so far answers
    /// `invalid_grant` and each access token of a family `401`, as when the
    /// provider ends an account's sessions.
    pub(crate) fn revoke_families(&mut self) {
        for family in self.families.values_mut() {
            family.revoked = true;
        }
    }

    pub(crate) fn report_snapshot(&self) -> ClaudeOauthReport {
        self.report.clone()
    }

    /// Issue a bearer outside any grant flow: a `setup-token`-shaped access
    /// token of `account` with `scopes` and no refresh token.
    pub(crate) fn issue_bare_access_token(
        &mut self,
        account: ClaudeOauthAccount,
        scopes: &str,
    ) -> String {
        let token = random_token("sk-ant-oat01-mocksetup-");
        self.access.insert(
            token.clone(),
            AccessGrant {
                family: None,
                account,
                scopes: scopes.to_string(),
                expires_at: Utc::now() + Duration::days(365),
            },
        );
        token
    }

    /// Start or continue `family` with a fresh pair; the token answer.
    fn issue_pair(&mut self, family_id: u64) -> serde_json::Value {
        let access = random_token("sk-ant-oat01-mockfl-");
        let refresh = random_token("sk-ant-ort01-mockfl-");
        let family = self.families.get_mut(&family_id).expect("family exists");
        family.current_refresh = refresh.clone();
        let account = family.account.clone();
        let scopes = family.scopes.clone();
        let ttl = self.script.access_ttl_secs;
        self.refresh_tokens.insert(refresh.clone(), family_id);
        self.access.insert(
            access.clone(),
            AccessGrant {
                family: Some(family_id),
                account: account.clone(),
                scopes: scopes.clone(),
                expires_at: Utc::now() + Duration::seconds(i64::try_from(ttl).unwrap_or(0)),
            },
        );
        self.report.refresh_tokens_issued_sha256.push(digest_hex(&refresh));
        self.report.access_tokens_issued_sha256.push(digest_hex(&access));
        let mut answer = json!({
            "token_type": "Bearer",
            "access_token": access,
            "refresh_token": refresh,
            "expires_in": ttl,
            "scope": scopes,
            "account": { "uuid": account.account_uuid, "email_address": account.email },
            "organization": { "uuid": account.organization_uuid },
        });
        if let Some(seconds) = self.script.refresh_ttl_secs {
            answer["refresh_token_expires_in"] = json!(seconds);
        }
        answer
    }

    /// The live grant `bearer` authenticates, if any.
    fn live_grant(&self, bearer: &str) -> Option<&AccessGrant> {
        let grant = self.access.get(bearer)?;
        if grant.expires_at <= Utc::now() {
            return None;
        }
        if let Some(family) = grant.family {
            if self.families.get(&family).is_none_or(|f| f.revoked) {
                return None;
            }
        }
        Some(grant)
    }
}

fn random_token(prefix: &str) -> String {
    let mut bytes = [0u8; 24];
    OsRng.fill_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}

fn digest_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn s256(verifier: &str) -> String {
    data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()))
}

/// The fixture's routes, under [`PREFIX`].
pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            &format!("{PREFIX}/cai/oauth/authorize"),
            get(claude_com_authorize_get).post(authorize_post),
        )
        .route(
            &format!("{PREFIX}/oauth/authorize"),
            get(authorize_get).post(authorize_post),
        )
        .route(&format!("{PREFIX}/login"), get(login_page))
        .route(&format!("{PREFIX}/login-state"), get(login_state))
        .route(
            &format!("{PREFIX}/v1/oauth/token"),
            axum::routing::post(token),
        )
        .route(&format!("{PREFIX}/api/oauth/profile"), get(profile))
        .route(&format!("{PREFIX}/v1/code/sessions"), get(sessions))
}

fn page(title: &str, body: &str) -> Response {
    Html(format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>{title}</title></head><body>{body}</body></html>"
    ))
    .into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The authorization request's parameters (query of the `GET`, hidden
/// fields of the `POST`).
#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct AuthorizeParams {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    #[serde(default)]
    state: String,
}

/// `http://localhost:<port>/callback`, as Claude Code registers its loopback
/// redirect.
fn loopback_callback(redirect_uri: &str) -> bool {
    url::Url::parse(redirect_uri).is_ok_and(|url| {
        url.scheme() == "http"
            && url.host_str() == Some("localhost")
            && url.port().is_some()
            && url.path() == "/callback"
            && url.query().is_none()
    })
}

fn validate(params: &AuthorizeParams) -> Result<(), &'static str> {
    if params.code.as_deref() != Some("true") {
        return Err("missing code=true");
    }
    if params.client_id != CLIENT_ID {
        return Err("unknown client");
    }
    if params.response_type != "code" {
        return Err("unsupported response_type");
    }
    if !loopback_callback(&params.redirect_uri) {
        return Err("unregistered redirect_uri");
    }
    if params.code_challenge_method != "S256" || params.code_challenge.len() < 43 {
        return Err("PKCE S256 challenge required");
    }
    if params.state.len() < 16 {
        return Err("state required");
    }
    for required in [
        "user:profile",
        "user:sessions:claude_code",
        "user:inference",
    ] {
        if !params.scope.split_ascii_whitespace().any(|s| s == required) {
            return Err("scope incomplete");
        }
    }
    Ok(())
}

fn invalid_request(state: &AppState, why: &str) -> Response {
    state.with_claude_oauth(|oauth| oauth.report.invalid_authorize_requests += 1);
    (
        StatusCode::BAD_REQUEST,
        page(
            "Invalid request",
            &format!(
                "<h1>Invalid authorization request</h1><p>{}</p>",
                escape(why)
            ),
        ),
    )
        .into_response()
}

fn sign_in_page() -> Response {
    page(
        "Sign in - Claude",
        "<h1>Welcome back</h1>\
         <form><label for=\"email\">Email</label>\
         <input id=\"email\" name=\"email\" type=\"email\">\
         <button type=\"button\">Continue with email</button></form>",
    )
}

/// claude.ai's login page after a logged-out authorize request (seen live on
/// 2026-12-10): offers every sign-in route and the remembered accounts, and
/// no consent.
fn reauth_login_page() -> Response {
    page(
        "Log in - Claude",
        &"<h1>Log in</h1>\
         <p>Continue with your Claude.ai account to authenticate connections</p>\
         <button type=\"button\">Continue with Google</button>\
         <button type=\"button\">Continue with Apple</button>\
         <form><label for=\"email\">Email</label>\
         <input id=\"email\" name=\"email\" type=\"email\">\
         <button type=\"button\">Continue with email</button></form>\
         <button type=\"button\">Continue with SSO</button>\
         <button type=\"button\">Use another account</button>\
         <button type=\"button\">All accounts</button>\
         <script>\
         const back = new URLSearchParams(location.search).get('returnTo');\
         setInterval(async () => {\
           const r = await fetch('LOGIN_STATE');\
           if ((await r.text()) === 'signed-in' && back) { location.href = back; }\
         }, 500);\
         </script>"
            .replace("LOGIN_STATE", &format!("{PREFIX}/login-state")),
    )
}

/// `GET {PREFIX}/login-state`: `signed-in` once the script no longer asks
/// for a reauth (a test's person stand-in has signed in), else `pending`.
/// The reauth page polls it and then returns to its `returnTo`, as claude.ai
/// does after a sign-in.
async fn login_state(State(state): State<AppState>) -> Response {
    let reauth = state.with_claude_oauth(|oauth| oauth.script.reauth);
    (if reauth { "pending" } else { "signed-in" }).into_response()
}

/// `GET {PREFIX}/login`.
async fn login_page(State(state): State<AppState>) -> Response {
    state.with_claude_oauth(|oauth| oauth.report.reauth_pages += 1);
    reauth_login_page()
}

/// `GET {PREFIX}/cai/oauth/authorize`: the claude.com path, which hops to
/// the second origin when the script names one.
async fn claude_com_authorize_get(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    params: Query<AuthorizeParams>,
) -> Response {
    let target = state.with_claude_oauth(|oauth| {
        let origin = oauth.script.redirect_to_origin.clone()?;
        oauth.report.origin_redirects += 1;
        Some(origin)
    });
    match target {
        Some(origin) => {
            let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
            Redirect::temporary(&format!(
                "{}{PREFIX}/oauth/authorize{query}",
                origin.trim_end_matches('/')
            ))
            .into_response()
        }
        None => authorize_get(State(state), uri, params).await,
    }
}

/// `GET {PREFIX}/oauth/authorize` (and the claude.com path without a hop).
async fn authorize_get(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    Query(params): Query<AuthorizeParams>,
) -> Response {
    if let Err(why) = validate(&params) {
        return invalid_request(&state, why);
    }
    if state.with_claude_oauth(|oauth| oauth.script.reauth) {
        let return_to = format!("{}?{}", uri.path(), uri.query().unwrap_or_default());
        let mut target = url::Url::parse("http://placeholder.invalid/").expect("static URL");
        target
            .query_pairs_mut()
            .append_pair("reauth", "1")
            .append_pair("from", "logout")
            .append_pair("returnTo", &return_to);
        return Redirect::temporary(&format!(
            "{PREFIX}/login?{}",
            target.query().unwrap_or_default()
        ))
        .into_response();
    }
    let signed_in = state.with_claude_oauth(|oauth| {
        let account = oauth.signed_in();
        if account.is_some() {
            oauth.report.consent_pages += 1;
            oauth.shown_consent = Some(params.clone());
        } else {
            oauth.report.sign_in_pages += 1;
        }
        account
    });
    let Some(account) = signed_in else {
        return sign_in_page();
    };
    let hidden: String = [
        ("code", params.code.clone().unwrap_or_default()),
        ("client_id", params.client_id.clone()),
        ("response_type", params.response_type.clone()),
        ("redirect_uri", params.redirect_uri.clone()),
        ("scope", params.scope.clone()),
        ("code_challenge", params.code_challenge.clone()),
        (
            "code_challenge_method",
            params.code_challenge_method.clone(),
        ),
        ("state", params.state.clone()),
    ]
    .iter()
    .map(|(name, value)| {
        format!(
            "<input type=\"hidden\" name=\"{name}\" value=\"{}\">",
            escape(value)
        )
    })
    .collect();
    page(
        "Authorize - Claude",
        &format!(
            "<p>Claude Code would like to connect to your Claude chat account.</p>\
             <p>Your account will be used to: Access your Anthropic profile information</p>\
             <form method=\"post\" action=\"{action}\">{hidden}\
             <button type=\"submit\">Authorize</button></form>\
             <button type=\"button\">Decline</button>\
             <p>Logged in as {}</p>",
            escape(&account.email),
            action = escape(uri.path()),
        ),
    )
}

/// `POST {PREFIX}/cai/oauth/authorize`.
async fn authorize_post(
    State(state): State<AppState>,
    Form(params): Form<AuthorizeParams>,
) -> Response {
    if let Err(why) = validate(&params) {
        return invalid_request(&state, why);
    }
    let outcome = state.with_claude_oauth(|oauth| {
        oauth.shown_consent = None;
        oauth.issue_code(&params)
    });
    match outcome {
        None => sign_in_page(),
        Some(None) => page(
            "Authorization failed - Claude",
            "<h1>Authorization failed</h1><p>The request was declined.</p>",
        ),
        Some(Some(code)) => {
            let mut target = url::Url::parse(&params.redirect_uri).expect("validated above");
            target
                .query_pairs_mut()
                .append_pair("code", &code)
                .append_pair("state", &params.state);
            Redirect::to(target.as_str()).into_response()
        }
    }
}

fn token_error(state: &AppState, status: StatusCode, code: &str) -> Response {
    state.with_claude_oauth(|oauth| oauth.report.token_rejections += 1);
    (
        status,
        Json(json!({ "error": code, "error_description": "refused by the mock provider" })),
    )
        .into_response()
}

/// `POST {PREFIX}/v1/oauth/token`.
async fn token(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    let Ok(request) = serde_json::from_str::<serde_json::Value>(&body) else {
        return token_error(&state, StatusCode::BAD_REQUEST, "invalid_request");
    };
    if !is_json {
        return token_error(&state, StatusCode::BAD_REQUEST, "invalid_request");
    }
    let field = |name: &str| request.get(name).and_then(|v| v.as_str()).unwrap_or_default();
    if field("client_id") != CLIENT_ID {
        return token_error(&state, StatusCode::UNAUTHORIZED, "invalid_client");
    }
    match field("grant_type") {
        "authorization_code" => {
            let answer = state.with_claude_oauth(|oauth| {
                let pending = oauth.codes.remove(field("code"))?;
                if pending.expires_at <= Utc::now()
                    || pending.redirect_uri != field("redirect_uri")
                    || pending.state != field("state")
                    || s256(field("code_verifier")) != pending.challenge
                {
                    return None;
                }
                oauth.next_family += 1;
                let id = oauth.next_family;
                oauth.families.insert(
                    id,
                    Family {
                        account: pending.account,
                        scopes: pending.scopes,
                        current_refresh: String::new(),
                        revoked: false,
                    },
                );
                oauth.report.code_exchanges += 1;
                Some(oauth.issue_pair(id))
            });
            match answer {
                Some(answer) => Json(answer).into_response(),
                None => token_error(&state, StatusCode::BAD_REQUEST, "invalid_grant"),
            }
        }
        "refresh_token" => {
            let presented = field("refresh_token").to_string();
            let requested = field("scope").to_string();
            enum Outcome {
                Pair(serde_json::Value),
                Reuse,
                Unknown,
                BadScope,
            }
            let outcome = state.with_claude_oauth(|oauth| {
                let Some(&family_id) = oauth.refresh_tokens.get(&presented) else {
                    return Outcome::Unknown;
                };
                let family = oauth.families.get_mut(&family_id).expect("family exists");
                if family.revoked {
                    return Outcome::Unknown;
                }
                if family.current_refresh != presented {
                    family.revoked = true;
                    oauth.report.reuse_detected += 1;
                    return Outcome::Reuse;
                }
                // The refresh names the scopes it wants, none beyond the
                // grant's; a refused scope leaves the token unused.
                if requested.split_ascii_whitespace().next().is_none()
                    || !requested
                        .split_ascii_whitespace()
                        .all(|wanted| has_scope(&family.scopes, wanted))
                {
                    return Outcome::BadScope;
                }
                oauth.report.refreshes += 1;
                Outcome::Pair(oauth.issue_pair(family_id))
            });
            match outcome {
                Outcome::Pair(answer) => Json(answer).into_response(),
                Outcome::Reuse | Outcome::Unknown => {
                    token_error(&state, StatusCode::BAD_REQUEST, "invalid_grant")
                }
                Outcome::BadScope => token_error(&state, StatusCode::BAD_REQUEST, "invalid_scope"),
            }
        }
        _ => token_error(&state, StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_string())
}

fn has_scope(scopes: &str, wanted: &str) -> bool {
    scopes.split_ascii_whitespace().any(|s| s == wanted)
}

fn api_error(status: StatusCode, kind: &str) -> Response {
    (
        status,
        Json(json!({ "type": "error", "error": { "type": kind, "message": "mock provider" } })),
    )
        .into_response()
}

/// `GET {PREFIX}/api/oauth/profile`.
async fn profile(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let token = bearer(&headers).unwrap_or_default();
    let grant = state.with_claude_oauth(|oauth| {
        let grant = oauth.live_grant(&token).cloned();
        if grant.as_ref().is_some_and(|g| has_scope(&g.scopes, "user:profile")) {
            oauth.report.profile_ok += 1;
        }
        grant
    });
    let Some(grant) = grant else {
        return api_error(StatusCode::UNAUTHORIZED, "authentication_error");
    };
    if !has_scope(&grant.scopes, "user:profile") {
        return api_error(StatusCode::FORBIDDEN, "permission_error");
    }
    let account = grant.account;
    Json(json!({
        "account": {
            "uuid": account.account_uuid,
            "email": account.email,
            "full_name": "Invented Test User",
            "display_name": "Invented",
        },
        "organization": {
            "uuid": account.organization_uuid,
            "name": "Invented Org",
            "organization_type": account.organization_type,
            "rate_limit_tier": account.rate_limit_tier,
        },
    }))
    .into_response()
}

/// `GET {PREFIX}/v1/code/sessions`.
async fn sessions(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let token = bearer(&headers).unwrap_or_default();
    let status = state.with_claude_oauth(|oauth| {
        let status = match oauth.live_grant(&token) {
            None => StatusCode::UNAUTHORIZED,
            Some(grant)
                if has_scope(&grant.scopes, "user:sessions:claude_code")
                    && has_scope(&grant.scopes, "user:profile") =>
            {
                StatusCode::OK
            }
            Some(_) => StatusCode::FORBIDDEN,
        };
        *oauth.report.sessions.entry(status.as_u16()).or_default() += 1;
        status
    });
    match status {
        StatusCode::OK => Json(json!({ "data": [], "has_more": false })).into_response(),
        StatusCode::FORBIDDEN => api_error(status, "permission_error"),
        _ => api_error(status, "authentication_error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_codes_loopback_callback_is_accepted() {
        assert!(loopback_callback("http://localhost:4321/callback"));
        assert!(!loopback_callback("http://localhost/callback"));
        assert!(!loopback_callback("http://127.0.0.1:4321/callback"));
        assert!(!loopback_callback("https://localhost:4321/callback"));
        assert!(!loopback_callback("http://localhost:4321/elsewhere"));
        assert!(!loopback_callback("http://localhost:4321/callback?x=1"));
    }

    #[test]
    fn s256_matches_rfc7636_appendix_b() {
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
