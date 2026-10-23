// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser login-flow automation (M2), Claude-first.
//!
//! This module generalizes the credential *refresh* adapter in [`crate::claude`]
//! (which exchanges a rotating refresh token over HTTP) into a reusable
//! **login-driver** that completes a provider's interactive login and captures
//! the credential it mints. The pipeline is `navigate → login → (challenge hook,
//! stubbed for M3) → capture`.
//!
//! The driver is transport-agnostic so the *same* flow can run under these
//! backends:
//!
//! * a real Chromium driven over CDP by [`crate::cdp_login::CdpLoginTransport`]
//!   (the vendor-facing browser `ah credentials login` starts);
//! * a real GUI Chromium via the Playwright cred-harness
//!   (`webui/e2e-tests/cred-harness/`); and
//! * an in-process [`HttpLoginTransport`] (reqwest) that performs the exact
//!   navigate → submit → follow-redirect → scrape a browser performs, used for
//!   hermetic Rust tests against the M0 mock (`ah-cred-test-server`).
//!
//! # Claude — the first concrete adapter
//!
//! [`ClaudeSetupTokenAdapter`] drives the ONE-time interactive login that mints
//! a ~1-year `CLAUDE_CODE_OAUTH_TOKEN` (`claude setup-token`). The captured
//! token is stored as a **shared** [`CredentialKind::LongLivedIssuedToken`]
//! (one fleet-wide vault object, exempt from per-executor lineage; see M1
//! [`crate::kind`]/[`crate::storage`]) via [`store_shared_setup_token`], and is
//! decryptable on any other executor via [`read_shared_setup_token`]. Re-running
//! the flow ([`login_and_store`] / [`relogin_recover`]) is the canonical recovery
//! action on expiry / 401.
//!
//! Non-Claude providers (Codex/Grok/Copilot/Cursor/Gemini) and the hardened
//! real-Chrome anti-detection posture are **deferred** to a later M2 pass — the
//! abstraction is intentionally provider-generic so they slot in without a
//! rewrite.

use std::future::Future;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::config::CredentialsConfig;
use crate::crypto::{decrypt_credential_data, encrypt_credential_data};
use crate::error::{Error, Result};
use crate::kind::{CredentialKind, ExecutorId};
use crate::storage;
use crate::types::AgentSoftware;

/// The environment variable Claude Code reads for a headless setup-token.
pub const CLAUDE_SETUP_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// The conflicting API-key variable that takes precedence over the setup-token
/// and must therefore be unset when the setup-token is projected.
pub const CLAUDE_CONFLICTING_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// A single fetched page: its final URL (after redirects) and its HTML body.
///
/// Both transports return this so the adapter logic (locating a challenge or a
/// minted token) is identical whether a GUI browser or an in-process HTTP client
/// produced the bytes.
#[derive(Debug, Clone)]
pub struct PageDocument {
    /// The URL the transport ended on after following any redirects.
    pub final_url: String,
    /// The HTML body of the resulting page.
    pub html: String,
}

impl PageDocument {
    /// Extract the inner text of the first element carrying
    /// `data-testid="<id>"`.
    ///
    /// The mock's login pages expose stable `data-testid` hooks (the same ones
    /// the Playwright harness clicks), so this is the shared, minimal "locator"
    /// both transports resolve against — no HTML parser dependency required.
    pub fn testid(&self, id: &str) -> Option<String> {
        let needle = format!("data-testid=\"{id}\"");
        let start = self.html.find(&needle)?;
        // Advance to the end of the opening tag that carries the attribute.
        let after_attr = start + needle.len();
        let gt = self.html[after_attr..].find('>')? + after_attr + 1;
        let close = self.html[gt..].find('<')? + gt;
        Some(self.html[gt..close].trim().to_string())
    }

    /// Does the page carry an element with this `data-testid`?
    pub fn has_testid(&self, id: &str) -> bool {
        self.html.contains(&format!("data-testid=\"{id}\""))
    }

    /// The inner text of EVERY element carrying `data-testid="<id>"`, in
    /// document order (a consent page lists its scopes this way).
    pub fn testids(&self, id: &str) -> Vec<String> {
        let needle = format!("data-testid=\"{id}\"");
        let mut found = Vec::new();
        let mut from = 0;
        while let Some(rel) = self.html[from..].find(&needle) {
            let after_attr = from + rel + needle.len();
            let Some(gt) = self.html[after_attr..].find('>').map(|i| i + after_attr + 1) else {
                break;
            };
            let Some(close) = self.html[gt..].find('<').map(|i| i + gt) else {
                break;
            };
            found.push(html_unescape(self.html[gt..close].trim()));
            from = close;
        }
        found
    }

    /// A query parameter of the page's final URL (an OAuth redirect carries its
    /// `code` and `state` this way).
    pub fn query_param(&self, name: &str) -> Option<String> {
        let url = url::Url::parse(&self.final_url).ok()?;
        url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
    }

    /// The absolute URL the page's first `<form>` posts to (its `action`,
    /// resolved against the page URL; the page URL itself when it has none).
    pub fn form_action(&self) -> Option<String> {
        let start = self.html.find("<form")?;
        let end = self.html[start..].find('>')? + start;
        let base = url::Url::parse(&self.final_url).ok()?;
        match html_attr(&self.html[start..end], "action") {
            Some(action) if !action.is_empty() => base.join(&action).ok().map(String::from),
            _ => Some(base.into()),
        }
    }

    /// The `name`/`value` pairs of the page's hidden inputs (flow ids, anti-forgery
    /// tokens): what a browser submits along with the visible fields.
    pub fn hidden_fields(&self) -> Vec<(String, String)> {
        let mut fields = Vec::new();
        let mut from = 0;
        while let Some(rel) = self.html[from..].find("<input") {
            let start = from + rel;
            let Some(end) = self.html[start..].find('>').map(|i| i + start) else {
                break;
            };
            let tag = &self.html[start..end];
            if html_attr(tag, "type").as_deref() == Some("hidden") {
                if let Some(name) = html_attr(tag, "name") {
                    fields.push((name, html_attr(tag, "value").unwrap_or_default()));
                }
            }
            from = end;
        }
        fields
    }
}

/// The value of attribute `name` inside one opening tag, entity-decoded.
fn html_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(html_unescape(&tag[start..end]))
}

/// Decode the five entities HTML escaping produces.
fn html_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&amp;", "&")
}

/// One cookie held by a [`LoginTransport`]'s browser context.
///
/// Cookie values are session credentials: `Debug` redacts the value and nothing
/// in this crate logs one.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionCookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value (a session credential).
    pub value: String,
    /// The host the cookie belongs to.
    pub domain: String,
    /// The path scope.
    pub path: String,
    /// Sent over HTTPS only.
    pub secure: bool,
    /// Hidden from page scripts.
    pub http_only: bool,
    /// Absolute expiry; `None` for a session cookie.
    pub expires: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for SessionCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCookie")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("expires", &self.expires)
            .finish()
    }
}

/// The abstract browser the login driver runs against.
///
/// A GUI Chromium (Playwright) and an in-process HTTP client are both valid
/// implementations. Implementations MUST follow redirects (the mock uses a
/// 303-style redirect from `POST /{class}/login` to the success/challenge page),
/// exactly as a browser does.
pub trait LoginTransport {
    /// Navigate to `url` (an HTTP GET) and return the resulting page.
    fn navigate(&self, url: &str) -> impl Future<Output = Result<PageDocument>> + Send;

    /// Submit `form` fields to `url` (an HTTP POST), following redirects, and
    /// return the resulting page.
    fn submit_form(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> impl Future<Output = Result<PageDocument>> + Send;

    /// The cookies the browser context currently holds.
    ///
    /// Used to capture a signed-in browser session after an operator-driven
    /// login (M2 Gemini). The default is an empty jar for transports that do
    /// not expose one.
    fn session_cookies(&self) -> Vec<SessionCookie> {
        Vec::new()
    }
}

/// A reqwest-backed [`LoginTransport`] that performs the same navigate → submit
/// → follow-redirect → scrape a browser performs, against a loopback mock.
///
/// It keeps a cookie jar across requests (a sign-in sets a session cookie the
/// next navigation presents, as in a browser) and follows redirects itself so
/// the cookies a redirect sets are kept and a redirect to a registered capture
/// prefix (see [`HttpLoginTransport::with_redirect_capture`]) can be stopped at.
/// Clones share the jar, which is how a test stands in for "the same browser
/// profile" being driven by two actors.
///
/// This is the hermetic Rust-test transport. It is NOT a browser: the
/// vendor-facing, anti-detection real-Chromium path is
/// [`crate::cdp_login::CdpLoginTransport`] (and the Playwright cred-harness).
#[derive(Clone)]
pub struct HttpLoginTransport {
    client: reqwest::Client,
    jar: std::sync::Arc<std::sync::Mutex<Vec<SessionCookie>>>,
    capture_prefixes: Vec<String>,
}

/// How many redirects one navigation may follow before the transport gives up.
const MAX_REDIRECTS: usize = 10;

impl HttpLoginTransport {
    /// Build a transport that follows redirects like a browser.
    pub fn new() -> Result<Self> {
        // Redirects are followed by hand (see `fetch`), so reqwest must not.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| Error::LoginFlow(format!("failed to build HTTP login transport: {e}")))?;
        Ok(Self {
            client,
            jar: Default::default(),
            capture_prefixes: Vec::new(),
        })
    }

    /// Present `user_agent` on every request, as a browser build would.
    pub fn with_user_agent(mut self, user_agent: &str) -> Result<Self> {
        self.client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(user_agent)
            .build()
            .map_err(|e| Error::LoginFlow(format!("failed to build HTTP login transport: {e}")))?;
        Ok(self)
    }

    /// Stop at a redirect whose target starts with `prefix` instead of
    /// following it, and report that target as the final URL with an empty body.
    ///
    /// An OAuth CLI receives its authorization code on a loopback listener it
    /// opened itself; there is nothing for a driver to fetch there, only the
    /// URL the browser was sent to. This models that landing.
    pub fn with_redirect_capture(mut self, prefix: impl Into<String>) -> Self {
        self.capture_prefixes.push(prefix.into());
        self
    }

    fn cookie_header(&self, url: &url::Url) -> Option<String> {
        let host = url.host_str()?;
        let now = Utc::now();
        let jar = self.jar.lock().expect("cookie jar lock");
        let pairs: Vec<String> = jar
            .iter()
            .filter(|c| c.domain == host && path_matches(url.path(), &c.path))
            .filter(|c| c.expires.is_none_or(|e| e > now))
            .filter(|c| !c.secure || url.scheme() == "https")
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    fn store_cookies(&self, url: &url::Url, response: &reqwest::Response) {
        let Some(host) = url.host_str() else { return };
        let mut jar = self.jar.lock().expect("cookie jar lock");
        for raw in response.headers().get_all(reqwest::header::SET_COOKIE) {
            let Ok(raw) = raw.to_str() else { continue };
            if let Some(cookie) = parse_set_cookie(raw, host, url.path()) {
                jar.retain(|c| {
                    !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path)
                });
                // A cookie already expired on arrival is the server deleting it.
                if cookie.expires.is_none_or(|e| e > Utc::now()) {
                    jar.push(cookie);
                }
            }
        }
    }

    /// Issue one request and follow its redirects, keeping cookies.
    async fn fetch(&self, url: &str, form: Option<&[(&str, &str)]>) -> Result<PageDocument> {
        let mut current = url::Url::parse(url)
            .map_err(|e| Error::LoginFlow(format!("invalid login URL: {e}")))?;
        let mut form = form;
        for _ in 0..=MAX_REDIRECTS {
            let mut request = match form {
                Some(fields) => self.client.post(current.clone()).form(fields),
                None => self.client.get(current.clone()),
            };
            if let Some(cookies) = self.cookie_header(&current) {
                request = request.header(reqwest::header::COOKIE, cookies);
            }
            let response = request
                .send()
                .await
                .map_err(|e| Error::LoginFlow(format!("login request failed: {e}")))?;
            self.store_cookies(&current, &response);

            if response.status().is_redirection() {
                let Some(location) =
                    response.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
                else {
                    return page_from_response(response).await;
                };
                let next = current
                    .join(location)
                    .map_err(|e| Error::LoginFlow(format!("invalid redirect target: {e}")))?;
                if self.capture_prefixes.iter().any(|p| next.as_str().starts_with(p)) {
                    return Ok(PageDocument {
                        final_url: next.into(),
                        html: String::new(),
                    });
                }
                // 301/302/303 turn the follow-up into a GET; 307/308 repeat the
                // method and body (RFC 9110 section 15.4).
                if matches!(response.status().as_u16(), 307 | 308) {
                    // A form body carries credentials. Browsers repeat it on
                    // any origin; this transport does not, so a redirect
                    // cannot move a password to a host the page never named.
                    if form.is_some() && next.origin() != current.origin() {
                        return Err(Error::LoginFlow(
                            "a form submission was redirected to another origin; \
                             not repeating it there"
                                .to_string(),
                        ));
                    }
                } else {
                    form = None;
                }
                current = next;
                continue;
            }
            return page_from_response(response).await;
        }
        Err(Error::LoginFlow(format!(
            "login flow redirected more than {MAX_REDIRECTS} times"
        )))
    }
}

/// RFC 6265 section 5.1.4 path-match: `cookie_path` is the request path, or a
/// prefix of it that ends at a `/` boundary (`/vendor/x` does not cover
/// `/vendor/xyz`).
fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    request_path == cookie_path
        || (request_path.starts_with(cookie_path)
            && (cookie_path.ends_with('/') || request_path[cookie_path.len()..].starts_with('/')))
}

/// Parse one `Set-Cookie` header (RFC 6265 section 5.2) into a cookie for `host`.
fn parse_set_cookie(raw: &str, host: &str, request_path: &str) -> Option<SessionCookie> {
    let mut parts = raw.split(';');
    let (name, value) = parts.next()?.trim().split_once('=')?;
    if name.is_empty() {
        return None;
    }
    let mut cookie = SessionCookie {
        name: name.to_string(),
        value: value.to_string(),
        domain: host.to_string(),
        path: request_path
            .rsplit_once('/')
            .map(|(dir, _)| if dir.is_empty() { "/" } else { dir })
            .unwrap_or("/")
            .to_string(),
        secure: false,
        http_only: false,
        expires: None,
    };
    for attr in parts {
        let attr = attr.trim();
        let (key, val) = attr.split_once('=').unwrap_or((attr, ""));
        match key.to_ascii_lowercase().as_str() {
            "path" if val.starts_with('/') => cookie.path = val.to_string(),
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "max-age" => {
                if let Ok(secs) = val.parse::<i64>() {
                    cookie.expires = Some(Utc::now() + chrono::Duration::seconds(secs));
                }
            }
            "expires" if cookie.expires.is_none() => {
                if let Ok(at) = DateTime::parse_from_rfc2822(val) {
                    cookie.expires = Some(at.with_timezone(&Utc));
                }
            }
            _ => {}
        }
    }
    Some(cookie)
}

impl LoginTransport for HttpLoginTransport {
    async fn navigate(&self, url: &str) -> Result<PageDocument> {
        self.fetch(url, None).await
    }

    async fn submit_form(&self, url: &str, form: &[(&str, &str)]) -> Result<PageDocument> {
        self.fetch(url, Some(form)).await
    }

    fn session_cookies(&self) -> Vec<SessionCookie> {
        self.jar.lock().expect("cookie jar lock").clone()
    }
}

async fn page_from_response(response: reqwest::Response) -> Result<PageDocument> {
    let final_url = response.url().to_string();
    let status = response.status();
    let html = response
        .text()
        .await
        .map_err(|e| Error::LoginFlow(format!("failed to read login page body: {e}")))?;
    if status.is_server_error() {
        return Err(Error::LoginFlow(format!(
            "login page returned server error {}",
            status.as_u16()
        )));
    }
    Ok(PageDocument { final_url, html })
}

/// A login challenge the flow encountered mid-login (e.g. a TOTP second factor).
///
/// M2 detects the challenge but does not satisfy it: wiring the
/// `AuthenticatorRegistry` in is M3's deliverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginChallenge {
    /// A stable kind tag for the challenge (e.g. `"totp"`).
    pub kind: String,
    /// The URL the challenge must be answered against.
    pub answer_url: String,
}

/// The hook the driver calls when it detects a [`LoginChallenge`].
///
/// The M2 default ([`DeferredChallengeHook`]) fails closed with a clear
/// "handled in M3" error, so a flow that unexpectedly hits a challenge does not
/// silently succeed or hang. M3 replaces it with an authenticator-backed hook.
pub trait ChallengeHook {
    /// Satisfy `challenge`, returning the form fields to submit to its
    /// `answer_url`.
    fn on_challenge(
        &self,
        challenge: &LoginChallenge,
    ) -> impl Future<Output = Result<Vec<(String, String)>>> + Send;
}

/// The M2 challenge hook: records that a challenge was seen and fails closed.
///
/// Deferred to M3 (`AuthenticatorRegistry` wiring). It never fabricates a factor.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeferredChallengeHook;

impl ChallengeHook for DeferredChallengeHook {
    async fn on_challenge(&self, challenge: &LoginChallenge) -> Result<Vec<(String, String)>> {
        Err(Error::LoginFlow(format!(
            "login challenge '{}' detected; unattended-factor handling is deferred to M3",
            challenge.kind
        )))
    }
}

/// A credential captured at the end of a successful login flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCredential {
    /// The provider/agent this credential authenticates.
    pub provider: String,
    /// The captured access/setup token.
    pub access_token: String,
    /// The provider's stated expiry (RFC 3339), when present.
    pub expires_at: Option<String>,
    /// The mock's monotonic mint count (observability; proves a genuine re-mint).
    pub mint_count: Option<u64>,
}

impl CapturedCredential {
    /// Whether this credential is expired relative to `now`.
    ///
    /// A credential with no parseable expiry is treated as **not** expired (a
    /// long-lived issued token legitimately carries a far-future or absent
    /// expiry); callers that require an expiry should check [`Self::expires_at`].
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        match self.parsed_expiry() {
            Some(expiry) => expiry <= now,
            None => false,
        }
    }

    /// The parsed expiry timestamp, when the provider supplied a valid one.
    pub fn parsed_expiry(&self) -> Option<DateTime<Utc>> {
        let raw = self.expires_at.as_deref()?;
        DateTime::parse_from_rfc3339(raw).ok().map(|dt| dt.with_timezone(&Utc))
    }
}

/// The login-page shape for one provider: the mock class it drives and the
/// `data-testid` hooks that locate its form, challenge, and minted token.
///
/// This is the maintainable per-provider contract the milestone calls for; a new
/// provider is a new [`LoginPageContract`] value, not new flow code.
#[derive(Debug, Clone)]
pub struct LoginPageContract {
    /// The mock provider-class path segment (`password`, `oauth`, ...).
    pub class: &'static str,
    /// `data-testid` of the username field, when the class has one.
    pub username_field: Option<&'static str>,
    /// `data-testid` of the password field, when the class has one.
    pub password_field: Option<&'static str>,
    /// `data-testid` of the primary submit control.
    pub submit: &'static str,
    /// `data-testid` that, when present on the post-submit page, signals a
    /// second-factor challenge (M3).
    pub challenge_marker: &'static str,
    /// `data-testid` carrying the minted token on the success page.
    pub token_marker: &'static str,
    /// `data-testid` carrying the token expiry on the success page.
    pub expiry_marker: &'static str,
    /// `data-testid` carrying the mint count on the success page.
    pub mint_count_marker: &'static str,
    /// `data-testid` shown when the provider rejects the login.
    pub error_marker: &'static str,
}

/// A concrete provider login flow.
pub trait LoginAdapter {
    /// The provider/agent name (used to label the captured credential).
    fn provider(&self) -> &'static str;

    /// The login-page contract this adapter drives.
    fn contract(&self) -> &LoginPageContract;

    /// Drive the full flow against `base_url` and return the captured credential.
    fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> impl Future<Output = Result<CapturedCredential>> + Send;
}

/// Claude `setup-token` login adapter — the M2 reference (and first) provider.
///
/// It drives the interactive password login the mock serves for Claude's
/// subscription account, then captures the minted `CLAUDE_CODE_OAUTH_TOKEN`.
#[derive(Debug, Clone)]
pub struct ClaudeSetupTokenAdapter {
    contract: LoginPageContract,
    username: String,
    password: String,
}

impl Default for ClaudeSetupTokenAdapter {
    fn default() -> Self {
        Self::new("subscriber@example.com", "correct horse battery staple")
    }
}

impl ClaudeSetupTokenAdapter {
    /// Construct the adapter with the identity credentials to present.
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            contract: LoginPageContract {
                class: "password",
                username_field: Some("username"),
                password_field: Some("password"),
                submit: "submit",
                challenge_marker: "totp-title",
                token_marker: "minted-token",
                expiry_marker: "token-expiry",
                mint_count_marker: "mint-count",
                error_marker: "login-error",
            },
            username: username.into(),
            password: password.into(),
        }
    }
}

impl LoginAdapter for ClaudeSetupTokenAdapter {
    fn provider(&self) -> &'static str {
        "claude"
    }

    fn contract(&self) -> &LoginPageContract {
        &self.contract
    }

    async fn drive<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
        &self,
        transport: &T,
        base_url: &str,
        hook: &H,
    ) -> Result<CapturedCredential> {
        let contract = &self.contract;
        let base = base_url.trim_end_matches('/');
        let login_url = format!("{base}/{}/login", contract.class);

        // 1. navigate to the login page.
        let page = transport.navigate(&login_url).await?;
        if !page.has_testid("login-title") {
            return Err(Error::LoginFlow(
                "login page did not render the expected sign-in form".to_string(),
            ));
        }

        // 2. login — submit the identity credentials.
        let mut form: Vec<(&str, &str)> = Vec::new();
        if contract.username_field.is_some() {
            form.push(("username", self.username.as_str()));
        }
        if contract.password_field.is_some() {
            form.push(("password", self.password.as_str()));
        }
        let mut page = transport.submit_form(&login_url, &form).await?;

        if page.has_testid(contract.error_marker) {
            return Err(Error::LoginFlow(
                "provider rejected the interactive login".to_string(),
            ));
        }

        // 3. challenge hook (stubbed for M3): if a second factor appears, hand
        //    it to the hook rather than guessing.
        if page.has_testid(contract.challenge_marker) {
            let answer_url = format!("{base}/{}/totp", contract.class);
            let challenge = LoginChallenge {
                kind: "totp".to_string(),
                answer_url: answer_url.clone(),
            };
            let answer = hook.on_challenge(&challenge).await?;
            let answer_refs: Vec<(&str, &str)> =
                answer.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            page = transport.submit_form(&answer_url, &answer_refs).await?;
            if page.has_testid(contract.error_marker) {
                return Err(Error::LoginFlow(
                    "provider rejected the second-factor challenge".to_string(),
                ));
            }
        }

        // 4. capture the minted token.
        let access_token = page.testid(contract.token_marker).ok_or_else(|| {
            Error::LoginFlow("login succeeded but no token was captured".to_string())
        })?;
        if access_token.is_empty() {
            return Err(Error::LoginFlow(
                "login succeeded but the captured token was empty".to_string(),
            ));
        }
        Ok(CapturedCredential {
            provider: self.provider().to_string(),
            access_token,
            expires_at: page.testid(contract.expiry_marker).filter(|s| !s.is_empty()),
            mint_count: page.testid(contract.mint_count_marker).and_then(|s| s.parse().ok()),
        })
    }
}

/// Drive the Claude `setup-token` login and capture the minted token.
///
/// A thin convenience over [`ClaudeSetupTokenAdapter::drive`] with the default
/// identity; call the adapter directly for non-default credentials.
pub async fn capture_setup_token<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
    transport: &T,
    base_url: &str,
    hook: &H,
) -> Result<CapturedCredential> {
    ClaudeSetupTokenAdapter::default().drive(transport, base_url, hook).await
}

/// Build the vault JSON for a captured Claude setup-token.
///
/// The shape (`CLAUDE_CODE_OAUTH_TOKEN` + `token_kind: "setup-token"`) is exactly
/// what M1's [`CredentialKind::classify`] recognizes as a shared
/// [`CredentialKind::LongLivedIssuedToken`], so classification and storage agree.
pub fn setup_token_credential_json(captured: &CapturedCredential) -> Value {
    let mut obj = json!({
        CLAUDE_SETUP_TOKEN_ENV: captured.access_token,
        "token_kind": "setup-token",
    });
    if let Some(expires_at) = &captured.expires_at {
        obj["expires_at"] = Value::String(expires_at.clone());
    }
    if let Some(mint_count) = captured.mint_count {
        obj["mint_count"] = Value::Number(mint_count.into());
    }
    obj
}

/// The environment projection for a captured setup-token.
///
/// Per spec the setup-token is model-requests-only and a set `ANTHROPIC_API_KEY`
/// **takes precedence**, so it must be unset when the token is projected. Each
/// entry is `(var, Some(value))` to set or `(var, None)` to unset.
pub fn setup_token_projection(access_token: &str) -> Vec<(&'static str, Option<String>)> {
    vec![
        (CLAUDE_SETUP_TOKEN_ENV, Some(access_token.to_string())),
        (CLAUDE_CONFLICTING_API_KEY_ENV, None),
    ]
}

/// Encrypt and store a captured setup-token as a SHARED long-lived vault object.
///
/// This is the M1-taxonomy enforcement point for the shareable property: the
/// credential is written as a [`CredentialKind::LongLivedIssuedToken`] with no
/// executor, so [`storage::scoped_credential_file_path`] resolves it to a single
/// fleet-wide path (`keys/{account}/{agent}.enc`) — one object every executor
/// shares, never a per-executor file. The bytes are real AES-256-GCM ciphertext
/// so any executor holding the fleet passphrase decrypts the identical object.
pub async fn store_shared_setup_token(
    config: &CredentialsConfig,
    account: &str,
    captured: &CapturedCredential,
    passphrase: &str,
) -> Result<std::path::PathBuf> {
    // Fail closed if this kind is ever reclassified as executor-scoped: this
    // path exists precisely to keep the setup-token a shared fleet object.
    debug_assert!(
        CredentialKind::LongLivedIssuedToken.is_shared(),
        "the setup-token must be a shared credential kind"
    );
    let json = setup_token_credential_json(captured);
    let ciphertext = encrypt_credential_data(&json, passphrase, None)?;
    storage::write_scoped_credential(
        config,
        account,
        &AgentSoftware::Claude,
        CredentialKind::LongLivedIssuedToken,
        None,
        true,
        &ciphertext,
    )
    .await
}

/// Read and decrypt the SHARED setup-token, as any executor would.
///
/// `executor` is accepted for call-site symmetry but is deliberately IGNORED by
/// the storage path for a shared kind: every executor resolves the SAME object.
/// This is how a "second executor" reads the identical fleet-wide credential.
pub async fn read_shared_setup_token(
    config: &CredentialsConfig,
    account: &str,
    executor: Option<&ExecutorId>,
    passphrase: &str,
) -> Result<Value> {
    let ciphertext = storage::read_scoped_credential(
        config,
        account,
        &AgentSoftware::Claude,
        CredentialKind::LongLivedIssuedToken,
        executor,
        true,
    )
    .await?;
    decrypt_credential_data(&ciphertext, passphrase)
}

/// Resolve the SHARED setup-token vault path for `executor` (shared → identical
/// for every executor). Exposed so callers/tests can assert the one-object
/// property directly.
pub fn shared_setup_token_path(
    config: &CredentialsConfig,
    account: &str,
    executor: Option<&ExecutorId>,
) -> Result<std::path::PathBuf> {
    storage::scoped_credential_file_path(
        config,
        account,
        &AgentSoftware::Claude,
        CredentialKind::LongLivedIssuedToken,
        executor,
        true,
    )
}

/// Run the login flow and store the captured setup-token as a shared credential.
///
/// This is the **canonical action** the milestone calls for: it is used
/// identically for the first mint, for re-minting on expiry/401, and as the
/// re-login recovery action ([`relogin_recover`]). No human input is required
/// beyond the durable identity session the transport already holds.
pub async fn login_and_store<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
    transport: &T,
    base_url: &str,
    hook: &H,
    config: &CredentialsConfig,
    account: &str,
    passphrase: &str,
) -> Result<(std::path::PathBuf, CapturedCredential)> {
    let captured = capture_setup_token(transport, base_url, hook).await?;
    let path = store_shared_setup_token(config, account, &captured, passphrase).await?;
    Ok((path, captured))
}

/// The canonical recovery action: re-run the login flow against the durable
/// identity session and store the freshly minted credential.
///
/// Used to recover from an expired setup-token or a 401-invalidated credential
/// without any human input.
pub async fn relogin_recover<T: LoginTransport + Sync, H: ChallengeHook + Sync>(
    transport: &T,
    base_url: &str,
    hook: &H,
    config: &CredentialsConfig,
    account: &str,
    passphrase: &str,
) -> Result<(std::path::PathBuf, CapturedCredential)> {
    login_and_store(transport, base_url, hook, config, account, passphrase).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn testid_extraction_reads_inner_text() {
        let doc = PageDocument {
            final_url: "http://localhost/x".to_string(),
            html: "<code data-testid=\"minted-token\">mock-password-token-1</code>\
                   <span data-testid=\"token-expiry\">2027-01-01T00:00:00+00:00</span>"
                .to_string(),
        };
        assert_eq!(
            doc.testid("minted-token").as_deref(),
            Some("mock-password-token-1")
        );
        assert_eq!(
            doc.testid("token-expiry").as_deref(),
            Some("2027-01-01T00:00:00+00:00")
        );
        assert!(doc.has_testid("minted-token"));
        assert!(doc.testid("absent").is_none());
    }

    #[test]
    fn setup_token_json_classifies_as_shared_long_lived() {
        let captured = CapturedCredential {
            provider: "claude".to_string(),
            access_token: "mock-password-token-1".to_string(),
            expires_at: Some("2027-01-01T00:00:00+00:00".to_string()),
            mint_count: Some(1),
        };
        let json = setup_token_credential_json(&captured);
        assert_eq!(json[CLAUDE_SETUP_TOKEN_ENV], "mock-password-token-1");
        // The stored shape must classify as a SHARED long-lived issued token so
        // the storage path treats it as one fleet-wide object.
        let kind = CredentialKind::classify(&AgentSoftware::Claude, &json);
        assert_eq!(kind, CredentialKind::LongLivedIssuedToken);
        assert!(kind.is_shared());
    }

    #[test]
    fn projection_unsets_conflicting_api_key() {
        let projection = setup_token_projection("mock-password-token-1");
        assert_eq!(
            projection,
            vec![
                (
                    CLAUDE_SETUP_TOKEN_ENV,
                    Some("mock-password-token-1".to_string())
                ),
                (CLAUDE_CONFLICTING_API_KEY_ENV, None),
            ]
        );
    }

    #[test]
    fn expiry_detection_handles_past_future_and_absent() {
        let now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let expired = CapturedCredential {
            provider: "claude".to_string(),
            access_token: "t".to_string(),
            expires_at: Some("2026-05-31T23:00:00+00:00".to_string()),
            mint_count: None,
        };
        assert!(expired.is_expired(now));
        let fresh = CapturedCredential {
            expires_at: Some("2026-06-01T01:00:00+00:00".to_string()),
            ..expired.clone()
        };
        assert!(!fresh.is_expired(now));
        let no_expiry = CapturedCredential {
            expires_at: None,
            ..expired
        };
        assert!(!no_expiry.is_expired(now));
    }

    #[test]
    fn set_cookie_parsing_keeps_scope_flags_and_expiry() {
        let cookie = parse_set_cookie(
            "sid=abc; Path=/vendor/x; HttpOnly; Secure; Max-Age=60; SameSite=Lax",
            "127.0.0.1",
            "/vendor/x/login",
        )
        .unwrap();
        assert_eq!(
            (cookie.name.as_str(), cookie.value.as_str()),
            ("sid", "abc")
        );
        assert_eq!(cookie.path, "/vendor/x");
        assert!(cookie.secure && cookie.http_only);
        assert!(cookie.expires.unwrap() > Utc::now());
        // No Path attribute: the directory of the request path (RFC 6265 5.1.4).
        let default = parse_set_cookie("a=b", "h", "/vendor/x/login").unwrap();
        assert_eq!(default.path, "/vendor/x");
        // A zero Max-Age is the server deleting the cookie.
        let gone = parse_set_cookie("sid=; Max-Age=0", "h", "/").unwrap();
        assert!(gone.expires.unwrap() <= Utc::now());
        assert!(parse_set_cookie("=novalue", "h", "/").is_none());
        // The value never reaches Debug output.
        assert!(!format!("{cookie:?}").contains("abc"));
    }
}

/// Transport behaviour that decides where cookies and form bodies may travel.
///
/// These tests use a minimal raw HTTP/1.1 server on loopback rather than a mock
/// of the transport: the properties under test (which cookies a request carries,
/// whether a redirect is followed, whether a form body is repeated) live in the
/// bytes on the wire, and `localhost` versus `127.0.0.1` are two distinct hosts
/// for cookie purposes while reaching the same socket.
#[cfg(test)]
mod wire_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// What the raw server saw: `(request line, Cookie header, body)` per request.
    type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

    async fn raw_server(
        respond: impl Fn(&str, u16) -> String + Send + Sync + 'static,
    ) -> (u16, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Default::default();
        let log = seen.clone();
        let respond = Arc::new(respond);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let (log, respond) = (log.clone(), respond.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 2048];
                    let head_end = loop {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    while buf.len() < head_end + length {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
                    let request_line = head.lines().next().unwrap_or_default().to_string();
                    let cookie = head
                        .lines()
                        .find_map(|l| l.strip_prefix("cookie: ").or(l.strip_prefix("Cookie: ")))
                        .unwrap_or_default()
                        .to_string();
                    let port = socket.local_addr().map(|a| a.port()).unwrap_or(0);
                    let path = request_line.split(' ').nth(1).unwrap_or("/").to_string();
                    log.lock().unwrap().push((request_line, cookie, body));
                    let _ = socket.write_all(respond(&path, port).as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (port, seen)
    }

    fn ok(extra_headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\
             connection: close\r\n{extra_headers}\r\n{body}",
            body.len()
        )
    }

    fn redirect(status: u16, location: &str) -> String {
        format!(
            "HTTP/1.1 {status} Redirect\r\nlocation: {location}\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n"
        )
    }

    #[tokio::test]
    async fn cookies_are_sent_only_to_the_host_that_set_them() {
        let (port, seen) = raw_server(|path, _| match path {
            "/set" => ok("set-cookie: sid=abc123; Path=/\r\n", "set"),
            _ => ok("", "echo"),
        })
        .await;
        let transport = HttpLoginTransport::new().unwrap();
        transport.navigate(&format!("http://127.0.0.1:{port}/set")).await.unwrap();

        transport.navigate(&format!("http://127.0.0.1:{port}/echo")).await.unwrap();
        // `localhost` reaches the same socket but is another host: no cookie.
        transport.navigate(&format!("http://localhost:{port}/echo")).await.unwrap();

        let seen = seen.lock().unwrap();
        let cookie_of = |n: usize| seen[n].1.clone();
        assert_eq!(
            cookie_of(1),
            "sid=abc123",
            "the setting host gets its cookie"
        );
        assert_eq!(
            cookie_of(2),
            "",
            "another host must not get it: {:?}",
            seen[2]
        );
    }

    #[tokio::test]
    async fn a_cookie_does_not_follow_a_redirect_to_another_host() {
        let (port, seen) = raw_server(move |path, port| match path {
            "/set" => ok("set-cookie: sid=abc123; Path=/\r\n", "set"),
            "/away" => redirect(302, &format!("http://localhost:{port}/echo")),
            _ => ok("", "echo"),
        })
        .await;
        let transport = HttpLoginTransport::new().unwrap();
        transport.navigate(&format!("http://127.0.0.1:{port}/set")).await.unwrap();
        let landed = transport.navigate(&format!("http://127.0.0.1:{port}/away")).await.unwrap();
        assert!(
            landed.final_url.starts_with("http://localhost:"),
            "{}",
            landed.final_url
        );
        let seen = seen.lock().unwrap();
        let echo = seen.last().unwrap();
        assert!(echo.0.contains("/echo"));
        assert_eq!(echo.1, "", "the cookie crossed the redirect: {echo:?}");
    }

    #[tokio::test]
    async fn a_cookie_path_covers_only_its_own_subtree() {
        let (port, seen) = raw_server(|path, _| match path {
            "/vendor/x/set" => ok("set-cookie: sid=abc123; Path=/vendor/x\r\n", "set"),
            _ => ok("", "echo"),
        })
        .await;
        let transport = HttpLoginTransport::new().unwrap();
        transport
            .navigate(&format!("http://127.0.0.1:{port}/vendor/x/set"))
            .await
            .unwrap();
        for path in ["/vendor/x/page", "/vendor/x", "/vendor/xyz", "/other"] {
            transport.navigate(&format!("http://127.0.0.1:{port}{path}")).await.unwrap();
        }
        let seen = seen.lock().unwrap();
        let carried: Vec<bool> = seen[1..].iter().map(|r| !r.1.is_empty()).collect();
        assert_eq!(carried, [true, true, false, false], "{seen:?}");
    }

    #[tokio::test]
    async fn a_redirect_loop_stops_at_the_bound() {
        let (port, seen) = raw_server(|_, _| redirect(302, "/again")).await;
        let transport = HttpLoginTransport::new().unwrap();
        let error =
            transport.navigate(&format!("http://127.0.0.1:{port}/again")).await.unwrap_err();
        assert!(
            error.to_string().contains("redirected more than"),
            "{error}"
        );
        assert_eq!(seen.lock().unwrap().len(), MAX_REDIRECTS + 1);
    }

    #[tokio::test]
    async fn a_form_body_is_not_repeated_on_another_origin_but_is_on_the_same_one() {
        let (port, seen) = raw_server(move |path, port| match path {
            "/cross" => redirect(307, &format!("http://localhost:{port}/sink")),
            "/same" => redirect(307, "/sink"),
            "/see-other" => redirect(303, &format!("http://localhost:{port}/sink")),
            _ => ok("", "sink"),
        })
        .await;
        let transport = HttpLoginTransport::new().unwrap();
        let form = [("password", "hunter2")];
        let base = format!("http://127.0.0.1:{port}");

        let error = transport.submit_form(&format!("{base}/cross"), &form).await.unwrap_err();
        assert!(error.to_string().contains("another origin"), "{error}");
        assert!(
            !error.to_string().contains("hunter2"),
            "the body never reaches an error"
        );
        assert!(
            seen.lock().unwrap().iter().all(|r| !r.0.contains("/sink")),
            "nothing was sent to the other origin"
        );

        // Same origin: a 307 repeats method and body, as RFC 9110 15.4.8 says.
        transport.submit_form(&format!("{base}/same"), &form).await.unwrap();
        // 303 turns the follow-up into a GET without the body, on any origin.
        transport.submit_form(&format!("{base}/see-other"), &form).await.unwrap();

        let seen = seen.lock().unwrap();
        let sinks: Vec<_> = seen.iter().filter(|r| r.0.contains("/sink")).collect();
        assert_eq!(sinks.len(), 2, "{seen:?}");
        assert!(sinks[0].0.starts_with("POST") && sinks[0].2 == "password=hunter2");
        assert!(sinks[1].0.starts_with("GET") && sinks[1].2.is_empty());
    }
}
