// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code's full claude.ai login, minted by Agent Harbor, held in custody
//! and materialized for one launch (Cloud Sessions CLD-M1; spec
//! `specs/Credential-Minting-and-Sync.md` § "Full-Login Consent Mint and
//! Custody (CLD-M1)").
//!
//! A `setup-token` is inference-only; Claude Code's cloud sessions need the
//! full login (`claudeAiOauth` with `user:profile` and
//! `user:sessions:claude_code`, `HeldLoginShape::ClaudeAiOauth`, decision
//! Q40). Agent Harbor runs Claude Code's own grant itself, so no Claude Code
//! configuration directory ever holds the refresh token:
//!
//! - [`mint_full_login`]: the OAuth 2.0 authorization-code grant with PKCE
//!   (RFC 7636, `S256`): a loopback listener on `127.0.0.1` that accepts
//!   exactly one request, the `/callback` with the generated `state` (RFC 6749
//!   §10.12); the consent page driven through a [`ConsentTransport`] (in
//!   production [`CdpConsentTransport`], the CDP driver of
//!   [`crate::cdp_mint`]); the back-channel JSON code exchange; the profile
//!   fetch; the account check ([`FullLoginError::WrongAccount`]); the
//!   payload assembled as Claude Code stores `claudeAiOauth`.
//! - [`store_full_login`]: custody. A new account becomes a held
//!   `rotating-token` entry with a holder record of this vault device
//!   ([`crate::custody::commit_custody`]); an account that already holds a
//!   login is re-authenticated in place under its credential-file lock (the
//!   login replaced, the refresh journal removed, `last_refresh_error`
//!   cleared), as `ah credentials reauth` does.
//! - [`materialize`]: under the held-login lock, refresh through the existing
//!   held refresh ([`crate::held::refresh_held_login_while_locked`]) when the
//!   access token expires within the launch margin, then write
//!   `<dir>/.credentials.json` with the placeholder refresh token
//!   [`REFRESH_TOKEN_PLACEHOLDER`], and seed `.claude.json`.
//!
//! # Secrets
//!
//! The authorization code, the PKCE verifier, the tokens and the assembled
//! payload live in zeroizing wrappers with redacted `Debug`. No error, log
//! line or report carries one; accounts are reported by the short SHA-256
//! fingerprint of their uuid.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::Instant;
use url::Url;
use zeroize::{Zeroize as _, Zeroizing};

use crate::cdp_mint::{BrowserLaunch, Cdp, CdpMintError, LaunchedBrowser};
use crate::config::CredentialsConfig;
use crate::held::{
    HeldFailure, HeldLoginShape, RefreshEndpoints, RefreshRequest, TokenResponse,
    refresh_held_login_while_locked, remove_journal, sha256_hex, this_host_device_id,
};
use crate::provider_login::Pkce;
use crate::storage::{
    atomic_write_private_file, load_registry, lock_account_credentials, read_account_credentials,
    save_registry, write_account_credentials_while_locked,
};
use crate::types::{Account, AccountStatus, AgentSoftware};

/// Claude Code's authorize endpoint (2.1.322).
pub const CLAUDE_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
/// The claude.ai origin Claude Code 2.1.322 declares beside the authorize URL
/// (`CLAUDE_AI_ORIGIN`). The authorize endpoint answers `307` to
/// `https://claude.ai/oauth/authorize?…` (measured on 2026-12-10), so the
/// consent page is served from this origin.
pub const CLAUDE_AI_ORIGIN: &str = "https://claude.ai";
/// Claude Code's profile endpoint (2.1.322).
pub const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// The token endpoint's path, which a test override of
/// [`crate::claude::CLAUDE_OAUTH_TOKEN_URL`] must keep so the held refresh
/// reaches the same simulated host.
pub const TOKEN_PATH: &str = "/v1/oauth/token";
/// The scope `claude auth login --claudeai` requests (2.1.322).
pub const FULL_LOGIN_SCOPES: &str = "org:create_api_key user:profile user:inference \
                                     user:sessions:claude_code user:mcp_servers user:file_upload \
                                     user:plugins";
/// The scopes a grant must hold to run Claude Code's cloud sessions.
pub const REQUIRED_SCOPES: [&str; 2] = ["user:profile", "user:sessions:claude_code"];

/// Overrides the authorize endpoint (a loopback address only).
pub const AUTHORIZE_URL_ENV: &str = "AH_CLAUDE_OAUTH_AUTHORIZE_URL";
/// Overrides the claude.ai origin the authorize endpoint redirects to (a
/// loopback address only).
pub const CLAUDE_AI_ORIGIN_ENV: &str = "AH_CLAUDE_AI_ORIGIN";
/// Overrides the token endpoint (a loopback address only).
pub const TOKEN_URL_ENV: &str = "AH_CLAUDE_OAUTH_TOKEN_URL";
/// Overrides the profile endpoint (a loopback address only).
pub const PROFILE_URL_ENV: &str = "AH_CLAUDE_OAUTH_PROFILE_URL";

/// The refresh token a materialized `.credentials.json` carries. The provider
/// refuses it, so a Claude Code process can never rotate the held login.
pub const REFRESH_TOKEN_PLACEHOLDER: &str = "ah-vault-managed";
/// The default launch margin: an access token expiring sooner is refreshed
/// before it is materialized.
pub const DEFAULT_LAUNCH_MARGIN: Duration = Duration::from_secs(30 * 60);
/// Claude Code refreshes its login when `expiresAt` is at most this far away
/// (Claude-Code.md § Refresh, "Trigger"), which with a materialized login
/// means presenting [`REFRESH_TOKEN_PLACEHOLDER`].
pub const CLAUDE_REFRESH_TRIGGER: Duration = Duration::from_secs(5 * 60);
/// The smallest launch margin: a smaller one is raised to it, so a launch
/// has at least five minutes before Claude Code would try to refresh.
pub const MIN_LAUNCH_MARGIN: Duration = Duration::from_secs(10 * 60);
/// The variables a launcher removes from the Claude Code child environment, so
/// that nothing shadows or replaces the materialized login, reads another
/// login store, or sends the access token to another host.
pub const CHILD_ENV_REMOVALS: [&str; 9] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "CLAUDE_CODE_OAUTH_CLIENT_ID",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "ANTHROPIC_BASE_URL",
];
/// The top-level key of a stored full login that records which account it
/// belongs to (SHA-256 of the account and organization uuids, never the
/// uuids). Claude Code's own `claudeAiOauth` carries no identity.
pub const ACCOUNT_RECORD_KEY: &str = "ahFullLogin";
/// Claude Code's login file in its configuration directory.
pub const CREDENTIALS_FILE: &str = ".credentials.json";
/// Claude Code's state file in its configuration directory.
pub const STATE_FILE: &str = ".claude.json";

/// How long one provider HTTP call may take.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a loopback connection may take to send its request line.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// The most bytes of a callback request the listener reads.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// What to do when a full-login mint fails: the manual path.
pub const FULL_LOGIN_FALLBACK_HINT: &str = "Manual fallback: sign in with `claude auth login \
     --claudeai` in a throw-away CLAUDE_CONFIG_DIR and import that login with `ah credentials \
     import claude`.";

/// Why a full-login mint, custody or materialization stopped. No variant
/// carries a token, a code or an account identifier.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FullLoginError {
    /// An endpoint or option is not acceptable.
    #[error("invalid configuration: {0}")]
    Config(String),
    /// The browser could not be started or exited.
    #[error("browser: {0}")]
    Browser(String),
    /// The DevTools connection failed.
    #[error("DevTools protocol: {0}")]
    Protocol(String),
    /// The browser profile is not signed in to claude.ai (the re-login
    /// answers this).
    #[error("the browser profile is not signed in to Claude: {0}")]
    NotSignedIn(String),
    /// The authorize step landed on claude.ai's sign-in page (`/login`,
    /// e.g. `/login?reauth=1&from=logout&returnTo=/oauth/authorize…`) on a
    /// consent origin: claude.ai wants the account to sign in again before it
    /// shows the consent page, even where its home page looks signed in.
    /// The re-login answers it with a forced email sign-in. The detail names
    /// the page kind only, never its query (which carries the address and
    /// the PKCE state).
    #[error(
        "Claude asks the browser profile to sign in again before it shows the consent page \
         ({0}); sign it in by the email link (`ah credentials relogin`)"
    )]
    ReauthRequired(String),
    /// The consent page is not one the provisional locators recognise.
    #[error("the consent page is not in the expected state: {0}")]
    UnexpectedPage(String),
    /// The provider refused the grant.
    #[error("Claude refused the authorization")]
    ConsentRefused,
    /// The loopback listener received something other than exactly one
    /// `/callback` with the generated `state`.
    #[error("the authorization redirect was refused: {0}")]
    UnexpectedRedirect(String),
    /// Nobody approved the consent page in the visible window in time
    /// ([`ConsentApprover::Person`]).
    #[error(
        "nobody approved the Claude consent page within {0} minutes; run the mint again and \
         click Authorize in its browser window"
    )]
    ConsentNotGiven(u64),
    /// No redirect reached the loopback listener in time.
    #[error("no authorization redirect reached the loopback listener in time")]
    NoCallback,
    /// The token endpoint refused the code or could not be reached.
    #[error("the code exchange failed: {0}")]
    ExchangeFailed(String),
    /// A token or profile answer lacks a required field.
    #[error("the provider's answer is malformed: {0}")]
    MalformedAnswer(String),
    /// The grant lacks a scope cloud sessions need.
    #[error("the grant lacks the scopes cloud sessions need ({0})")]
    InsufficientScope(String),
    /// The profile request failed.
    #[error("the profile request failed: {0}")]
    ProfileFailed(String),
    /// Claude refused this host as an untrusted device (`untrusted_device`,
    /// `no_device_proof`). Not an expired login: a new login does not repair
    /// it, and Agent Harbor enrolls no trusted device.
    #[error(
        "Claude refused this host as an untrusted device ({0}); this is not an expired login, \
         and a new login does not repair it"
    )]
    TrustedDeviceRequired(String),
    /// The login belongs to another account than the one expected.
    #[error(
        "the browser profile is signed in to another Claude account ({found}, expected {expected}); nothing was stored"
    )]
    WrongAccount {
        /// Short fingerprint of the expected account (or why none is known).
        expected: String,
        /// Short fingerprint of the account the login belongs to.
        found: String,
    },
    /// This host does not hold the login.
    #[error("{0}")]
    NotHeld(String),
    /// This host is not an enrolled vault device, so it cannot hold a login.
    #[error(
        "this host is not an enrolled vault device, so it cannot hold a Claude full login; \
         create the vault with `ah credentials init`"
    )]
    NoVaultDevice,
    /// Reading or writing the credential store or the configuration
    /// directory failed.
    #[error("credential store: {0}")]
    Store(String),
    /// The held refresh failed.
    #[error("the held login's refresh failed: {} ({})", .0.code(), .0.reason())]
    Refresh(HeldFailure),
    /// The target account holds a `claude setup-token` (the proxy's
    /// inference-only login). A full login is never minted over it; it goes
    /// under a parallel label linked to the setup-token account.
    #[error(
        "claude:{account} holds a setup token, which a full login never replaces; mint the \
         full login under `{account}-cloud` (`--account {account}-cloud`) and link it with \
         `cloud.accounts.{account}-cloud.limits-account = \"claude:{account}\"`"
    )]
    SetupTokenAccount {
        /// The account named by the mint.
        account: String,
    },
    /// The launch directory already holds a Claude login with a real refresh
    /// token (someone ran `/login` there): a second holder of the account.
    /// It is not overwritten, so the operator sees it.
    #[error(
        "{0} holds a Claude login that the vault does not hold (a `/login` in that directory?); \
         nothing was overwritten. Log that login out or remove the file, then materialize again"
    )]
    ForeignLogin(String),
}

impl FullLoginError {
    /// A stable, secret-free code for reports.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Browser(_) => "browser",
            Self::Protocol(_) => "protocol",
            Self::NotSignedIn(_) => "not-signed-in",
            Self::ReauthRequired(_) => "reauth-required",
            Self::UnexpectedPage(_) => "unexpected-page",
            Self::ConsentRefused => "consent-refused",
            Self::ConsentNotGiven(_) => "consent-not-given",
            Self::UnexpectedRedirect(_) => "unexpected-redirect",
            Self::NoCallback => "no-callback",
            Self::ExchangeFailed(_) => "exchange-failed",
            Self::MalformedAnswer(_) => "malformed-answer",
            Self::InsufficientScope(_) => "insufficient-scope",
            Self::ProfileFailed(_) => "profile-failed",
            Self::TrustedDeviceRequired(_) => "trusted-device-required",
            Self::WrongAccount { .. } => "wrong-account",
            Self::NotHeld(_) => "not-held",
            Self::NoVaultDevice => "no-vault-device",
            Self::Store(_) => "store",
            Self::Refresh(_) => "refresh",
            Self::ForeignLogin(_) => "foreign-login",
            Self::SetupTokenAccount { .. } => "setup-token-account",
        }
    }

    pub(crate) fn store(error: impl std::fmt::Display) -> Self {
        Self::Store(error.to_string())
    }
}

impl From<CdpMintError> for FullLoginError {
    fn from(error: CdpMintError) -> Self {
        match error {
            CdpMintError::Browser(why) => Self::Browser(why),
            CdpMintError::Protocol(why) => Self::Protocol(why),
            CdpMintError::NotSignedIn(why) => Self::NotSignedIn(why),
            CdpMintError::UnexpectedPage(why) => Self::UnexpectedPage(why),
            CdpMintError::ConsentRefused => Self::ConsentRefused,
            other => Self::UnexpectedPage(other.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// Fingerprints and secret wrappers
// ---------------------------------------------------------------------------

/// SHA-256 (lowercase hex) of a Claude account or organization uuid.
pub fn account_fingerprint(uuid: &str) -> String {
    sha256_hex(uuid.trim())
}

/// The 12-character form of a fingerprint that reports show.
pub fn short_fingerprint(fingerprint: &str) -> String {
    fingerprint.chars().take(12).collect()
}

/// Whether `expected` is an acceptable expected fingerprint: at least 12 and
/// at most 64 hex characters (any case).
pub fn valid_fingerprint_prefix(expected: &str) -> bool {
    let expected = expected.trim();
    (12..=64).contains(&expected.len()) && expected.chars().all(|c| c.is_ascii_hexdigit())
}

/// Whether `expected` (at least 12 hex characters of a fingerprint, any case)
/// names `fingerprint`.
pub fn fingerprint_matches(expected: &str, fingerprint: &str) -> bool {
    valid_fingerprint_prefix(expected)
        && fingerprint.starts_with(&expected.trim().to_ascii_lowercase())
}

/// Overwrite every string of `value` before it is dropped.
fn zeroize_value(value: &mut Value) {
    match value {
        Value::String(text) => text.zeroize(),
        Value::Array(items) => items.iter_mut().for_each(zeroize_value),
        Value::Object(map) => map.values_mut().for_each(zeroize_value),
        _ => {}
    }
}

/// A stored login: redacted `Debug`, its strings zeroed on drop.
pub struct SecretPayload(Value);

impl SecretPayload {
    /// Wrap `value`.
    pub fn new(value: Value) -> Self {
        Self(value)
    }

    /// The payload. Callers must not log it.
    pub fn expose(&self) -> &Value {
        &self.0
    }
}

impl std::fmt::Debug for SecretPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretPayload(<redacted>)")
    }
}

impl Drop for SecretPayload {
    fn drop(&mut self) {
        zeroize_value(&mut self.0);
    }
}

/// A freshly minted full login.
pub struct MintedFullLogin {
    /// The payload as it is stored (`claudeAiOauth` plus
    /// [`ACCOUNT_RECORD_KEY`]).
    pub payload: SecretPayload,
    /// SHA-256 of the account uuid.
    pub account_fingerprint: String,
    /// SHA-256 of the organization uuid, when the profile names one.
    pub organization_fingerprint: Option<String>,
    /// `subscriptionType` (`max`, `pro`, ...), when the organization type
    /// maps to one.
    pub subscription_type: Option<String>,
    /// The granted scopes.
    pub scopes: Vec<String>,
    /// When the access token expires.
    pub expires_at: DateTime<Utc>,
}

impl std::fmt::Debug for MintedFullLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MintedFullLogin")
            .field("account", &short_fingerprint(&self.account_fingerprint))
            .field("subscription_type", &self.subscription_type)
            .field("scopes", &self.scopes)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------

/// The three provider endpoints of a mint, and the origin the authorize
/// page may redirect to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullLoginEndpoints {
    /// The authorize page.
    pub authorize: Url,
    /// The second origin the consent page may be served from: the
    /// authorize endpoint redirects there ([`CLAUDE_AI_ORIGIN`]).
    pub claude_ai: Url,
    /// The token endpoint.
    pub token: Url,
    /// The profile endpoint.
    pub profile: Url,
}

fn endpoint(label: &str, value: &str) -> Result<Url, FullLoginError> {
    let url = Url::parse(value.trim())
        .map_err(|_| FullLoginError::Config(format!("{label} is not a valid URL")))?;
    if url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(FullLoginError::Config(format!(
            "{label} must name a host and no user"
        )));
    }
    // Loopback only: the overrides exist for simulated providers, and the
    // token endpoint receives the held refresh token on every refresh, so a
    // stray variable (a repository's `.envrc`) must not send it to another
    // host. Claude Code pins its own OAuth hosts the same way.
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    };
    if !loopback || !matches!(url.scheme(), "http" | "https") {
        return Err(FullLoginError::Config(format!(
            "{label} must be an http or https URL on a loopback address; the production \
             endpoints are not overridden"
        )));
    }
    Ok(url)
}

impl FullLoginEndpoints {
    /// Claude Code's production endpoints.
    pub fn production() -> Self {
        Self {
            authorize: Url::parse(CLAUDE_AUTHORIZE_URL).expect("pinned URL parses"),
            claude_ai: Url::parse(CLAUDE_AI_ORIGIN).expect("pinned URL parses"),
            token: Url::parse(crate::claude::CLAUDE_OAUTH_TOKEN_URL).expect("pinned URL parses"),
            profile: Url::parse(CLAUDE_PROFILE_URL).expect("pinned URL parses"),
        }
    }

    /// The production endpoints with the given overrides. Each must be on a
    /// loopback address (`http` or `https`). An overridden authorize
    /// endpoint also replaces the claude.ai origin with its own origin, so a
    /// simulated provider is never paired with the live claude.ai;
    /// [`Self::with_claude_ai_origin`] names a second simulated origin.
    pub fn with_overrides(
        authorize: Option<&str>,
        token: Option<&str>,
        profile: Option<&str>,
    ) -> Result<Self, FullLoginError> {
        let mut endpoints = Self::production();
        if let Some(value) = authorize {
            endpoints.authorize = endpoint(AUTHORIZE_URL_ENV, value)?;
            endpoints.claude_ai = endpoints.authorize.clone();
        }
        if let Some(value) = token {
            endpoints.token = endpoint(TOKEN_URL_ENV, value)?;
        }
        if let Some(value) = profile {
            endpoints.profile = endpoint(PROFILE_URL_ENV, value)?;
        }
        Ok(endpoints)
    }

    /// These endpoints with the claude.ai origin replaced by `origin` (a
    /// loopback address only; `None` keeps it).
    pub fn with_claude_ai_origin(mut self, origin: Option<&str>) -> Result<Self, FullLoginError> {
        if let Some(value) = origin {
            self.claude_ai = endpoint(CLAUDE_AI_ORIGIN_ENV, value)?;
        }
        Ok(self)
    }

    /// The production endpoints with the overrides of [`AUTHORIZE_URL_ENV`],
    /// [`CLAUDE_AI_ORIGIN_ENV`], [`TOKEN_URL_ENV`] and [`PROFILE_URL_ENV`].
    pub fn from_env() -> Result<Self, FullLoginError> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self::with_overrides(
            var(AUTHORIZE_URL_ENV).as_deref(),
            var(TOKEN_URL_ENV).as_deref(),
            var(PROFILE_URL_ENV).as_deref(),
        )?
        .with_claude_ai_origin(var(CLAUDE_AI_ORIGIN_ENV).as_deref())
    }

    /// The origins the consent page may be served from: the authorize
    /// endpoint's and the claude.ai origin it redirects to (one entry when
    /// they are the same). Any other origin is not the consent page.
    pub fn consent_origins(&self) -> Vec<String> {
        let mut origins = vec![self.authorize.origin().ascii_serialization()];
        let second = self.claude_ai.origin().ascii_serialization();
        if !origins.contains(&second) {
            origins.push(second);
        }
        origins
    }

    /// The authorize URL of one request, with the parameters in Claude Code's
    /// order.
    pub fn authorize_url(&self, redirect_uri: &str, pkce: &Pkce) -> Url {
        let mut url = self.authorize.clone();
        url.query_pairs_mut()
            .append_pair("code", "true")
            .append_pair("client_id", crate::claude::CLAUDE_OAUTH_CLIENT_ID)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", FULL_LOGIN_SCOPES)
            .append_pair("code_challenge", pkce.challenge())
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", pkce.state());
        url
    }

    /// The held-login refresher for logins minted here: the production token
    /// host, or the overridden token endpoint's base (the URL without
    /// [`TOKEN_PATH`]). `extra_root_ca_pem` as [`RefreshEndpoints::new`].
    pub fn refresh_endpoints(
        &self,
        extra_root_ca_pem: Option<&[u8]>,
    ) -> Result<RefreshEndpoints, FullLoginError> {
        let endpoints = RefreshEndpoints::new(extra_root_ca_pem).map_err(FullLoginError::store)?;
        if self.token.as_str() == crate::claude::CLAUDE_OAUTH_TOKEN_URL {
            return Ok(endpoints);
        }
        let path = self.token.path();
        let Some(base_path) = path.strip_suffix(TOKEN_PATH) else {
            return Err(FullLoginError::Config(format!(
                "{TOKEN_URL_ENV} must end with {TOKEN_PATH}, the path the held refresh uses"
            )));
        };
        let mut base = self.token.clone();
        base.set_path(base_path);
        base.set_query(None);
        let host = Url::parse(crate::claude::CLAUDE_OAUTH_TOKEN_URL)
            .expect("pinned URL parses")
            .host_str()
            .expect("pinned URL has a host")
            .to_string();
        endpoints
            .with_override(&host, base.as_str().trim_end_matches('/'))
            .map_err(FullLoginError::store)
    }
}

// ---------------------------------------------------------------------------
// The loopback listener
// ---------------------------------------------------------------------------

/// The loopback listener of one mint: `127.0.0.1` on an ephemeral port, and
/// `[::1]` on the same port where the host has IPv6 loopback. The redirect
/// URI says `localhost`, which a browser may resolve to `::1` first: holding
/// both means no other local user can bind the other family's port and
/// receive the redirect.
pub struct CallbackListener {
    listener: TcpListener,
    listener_v6: Option<TcpListener>,
    port: u16,
}

/// The most loopback connections read at once; more are closed unread.
const MAX_PENDING_CONNECTIONS: usize = 16;
/// How many ports are tried for a port free on both loopback families.
const BIND_ATTEMPTS: usize = 16;

/// Accept on `listener`, or never when there is none.
async fn accept_on(
    listener: Option<&TcpListener>,
) -> std::io::Result<(TcpStream, std::net::SocketAddr)> {
    match listener {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

/// Whether a request is for the callback at all. Anything else (a favicon,
/// a probe, another local user's junk) is answered `404` and ignored, so it
/// cannot end the mint; only a `/callback` decides it.
fn is_callback_request(method: &str, target: &str) -> bool {
    method == "GET"
        && Url::parse("http://localhost/")
            .and_then(|base| base.join(target))
            .is_ok_and(|url| url.path() == "/callback")
}

/// Answer an ignored request `404` and close it.
async fn refuse_request(mut stream: TcpStream) {
    let body = "Not found.";
    let response = format!(
        "HTTP/1.1 404 Not Found\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: \
         {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// The first request line of one loopback connection.
struct ReceivedRequest {
    stream: TcpStream,
    method: String,
    target: String,
}

/// Read one request's head from `stream`; `None` when the connection sent
/// nothing (a browser's speculative preconnect) before closing or timing out.
async fn read_request(mut stream: TcpStream) -> Option<ReceivedRequest> {
    let mut buffer = Zeroizing::new(Vec::with_capacity(1024));
    let read = async {
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..n]);
            chunk.zeroize();
            if buffer.windows(4).any(|w| w == b"\r\n\r\n") || buffer.len() >= MAX_REQUEST_BYTES {
                break;
            }
        }
        Some(())
    };
    tokio::time::timeout(REQUEST_READ_TIMEOUT, read).await.ok()??;
    if buffer.is_empty() {
        return None;
    }
    let head = String::from_utf8_lossy(&buffer);
    let line = head.lines().next().unwrap_or_default();
    let mut parts = line.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    Some(ReceivedRequest {
        stream,
        method,
        target,
    })
}

/// What one callback request carries, checked against `state`.
fn check_callback(
    method: &str,
    target: &str,
    state: &str,
) -> Result<Zeroizing<String>, FullLoginError> {
    if method != "GET" {
        return Err(FullLoginError::UnexpectedRedirect(
            "the request was not a GET".into(),
        ));
    }
    let url = Url::parse("http://localhost/")
        .and_then(|base| base.join(target))
        .map_err(|_| FullLoginError::UnexpectedRedirect("the request target is invalid".into()))?;
    if url.path() != "/callback" {
        return Err(FullLoginError::UnexpectedRedirect(
            "the request was not for /callback".into(),
        ));
    }
    let mut states = Vec::new();
    let mut codes = Vec::new();
    let mut error = false;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "state" => states.push(Zeroizing::new(value.into_owned())),
            "code" => codes.push(Zeroizing::new(value.into_owned())),
            "error" => error = true,
            _ => {}
        }
    }
    if states.len() != 1 || states[0].as_str() != state {
        return Err(FullLoginError::UnexpectedRedirect(
            "the callback did not carry the state of this request".into(),
        ));
    }
    if error {
        return Err(FullLoginError::ConsentRefused);
    }
    match codes.len() {
        1 if !codes[0].is_empty() => Ok(codes.remove(0)),
        _ => Err(FullLoginError::UnexpectedRedirect(
            "the callback did not carry exactly one code".into(),
        )),
    }
}

impl CallbackListener {
    /// Bind `127.0.0.1` on an ephemeral port, and `[::1]` on the same port.
    /// A port already taken on `[::1]` (possibly by another local user) is
    /// given up for another; a host without IPv6 loopback gets `127.0.0.1`
    /// alone.
    pub async fn bind() -> Result<Self, FullLoginError> {
        Self::bind_with(|port| async move { TcpListener::bind(("::1", port)).await }).await
    }

    async fn bind_with<F, Fut>(bind_v6: F) -> Result<Self, FullLoginError>
    where
        F: Fn(u16) -> Fut,
        Fut: std::future::Future<Output = std::io::Result<TcpListener>>,
    {
        for _ in 0..BIND_ATTEMPTS {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| {
                FullLoginError::Store(format!("cannot bind the loopback listener: {e}"))
            })?;
            let port = listener
                .local_addr()
                .map_err(|e| {
                    FullLoginError::Store(format!("cannot read the listener's port: {e}"))
                })?
                .port();
            match bind_v6(port).await {
                Ok(listener_v6) => {
                    return Ok(Self {
                        listener,
                        listener_v6: Some(listener_v6),
                        port,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                // No IPv6 loopback on this host: nobody can bind it either.
                Err(_) => {
                    return Ok(Self {
                        listener,
                        listener_v6: None,
                        port,
                    });
                }
            }
        }
        Err(FullLoginError::Store(
            "no loopback port is free on both 127.0.0.1 and [::1]".into(),
        ))
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// `http://localhost:<port>/callback`, as Claude Code registers it.
    pub fn redirect_uri(&self) -> String {
        format!("http://localhost:{}/callback", self.port)
    }

    /// Accept exactly one `/callback` request: with `state` it yields its
    /// code; with another state, or no code, it fails the mint
    /// ([`FullLoginError::UnexpectedRedirect`]). Requests for other paths are
    /// answered `404` and ignored. `arrived` is set once the callback is
    /// decided. The listeners are closed before the answer is written, so no
    /// second callback is ever accepted.
    pub async fn accept_one(
        self,
        state: &str,
        arrived: watch::Sender<bool>,
        timeout: Duration,
    ) -> Result<Zeroizing<String>, FullLoginError> {
        let deadline = Instant::now() + timeout;
        let mut pending = tokio::task::JoinSet::new();
        let received = loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        if pending.len() < MAX_PENDING_CONNECTIONS {
                            pending.spawn(read_request(stream));
                        }
                    }
                }
                accepted = accept_on(self.listener_v6.as_ref()) => {
                    if let Ok((stream, _)) = accepted {
                        if pending.len() < MAX_PENDING_CONNECTIONS {
                            pending.spawn(read_request(stream));
                        }
                    }
                }
                Some(done) = pending.join_next(), if !pending.is_empty() => {
                    if let Ok(Some(mut request)) = done {
                        if is_callback_request(&request.method, &request.target) {
                            break request;
                        }
                        request.target.zeroize();
                        pending.spawn(async move {
                            refuse_request(request.stream).await;
                            None
                        });
                    }
                }
                () = tokio::time::sleep_until(deadline) => {
                    let _ = arrived.send(true);
                    return Err(FullLoginError::NoCallback);
                }
            }
        };
        drop(self.listener);
        drop(self.listener_v6);
        pending.abort_all();
        let outcome = check_callback(&received.method, &received.target, state);
        let mut target = received.target;
        target.zeroize();
        let (status, body) = match &outcome {
            Ok(_) => (
                "200 OK",
                "Agent Harbor received the authorization. You can close this window.",
            ),
            Err(_) => (
                "400 Bad Request",
                "Agent Harbor refused this request; the sign-in was not completed.",
            ),
        };
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: \
             {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = received.stream;
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
        let _ = arrived.send(true);
        outcome
    }
}

// ---------------------------------------------------------------------------
// Consent transport
// ---------------------------------------------------------------------------

/// How the consent page is driven. Production: [`CdpConsentTransport`].
#[async_trait::async_trait]
pub trait ConsentTransport: Send {
    /// Open `authorize_url`, recognise the consent page (served from one of
    /// `consent_origins`, [`FullLoginEndpoints::consent_origins`]) and
    /// approve it once.
    /// Returns `Ok` once `redirected` turns `true` (the loopback listener
    /// decided a request) or its sender is gone; the mint then reads the
    /// listener's verdict.
    async fn approve(
        &mut self,
        authorize_url: &Url,
        consent_origins: &[String],
        redirected: watch::Receiver<bool>,
    ) -> Result<(), FullLoginError>;

    /// The longest the approval may take, from the browser's start to the
    /// redirect. The loopback listener waits at least this long. Zero: the
    /// request's own `callback_timeout` decides.
    fn approval_window(&self) -> Duration {
        Duration::ZERO
    }
}

/// Which page a person is handed ([`ConsentApprover::Person`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffStep {
    /// A sign-in page on the way to consent: the person signs in in the same
    /// window (claude.ai's email link: "Continue with email", then the link's
    /// "Sign in here instead"), after which the window returns to consent.
    SignIn,
    /// The consent page: the person checks "Logged in as" and clicks
    /// Authorize.
    Consent,
}

/// What a person is told when a page is handed to them
/// ([`ConsentApprover::Person`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentHandoff {
    /// The page handed over.
    pub step: HandoffStep,
    /// The origin the consent page is served from (`https://claude.ai`).
    pub origin: String,
    /// How long the window waits for the click.
    pub wait: Duration,
}

/// Who clicks Authorize on the recognised consent page.
///
/// claude.ai's Authorize handler mints an attestation carrying an hCaptcha
/// token before it calls the authorize endpoint, and hCaptcha withholds the
/// token from automation (seen live on 2026-12-10: the button stays
/// `aria-busy`, a hidden "hCaptcha challenge" frame appears). Agent Harbor
/// does not work around it: no solver, no substituted attestation. So the
/// live consent is a person's click in the visible window, the one
/// interactive step of a login (CLD-AREQ6); everything before it (the
/// sign-in) and after it (the exchange, custody) stays automated.
#[derive(Clone)]
pub enum ConsentApprover {
    /// The driver clicks Authorize with trusted input (CDP
    /// `Input.dispatchMouseEvent`). For a provider page without an
    /// attestation: the hermetic simulated provider.
    Click,
    /// A person clicks Authorize in the visible window: the driver
    /// recognises the page, calls `notify` once, and waits up to `wait` for
    /// the redirect, never clicking itself. The caller keeps the window
    /// visible (the CLI refuses `--headless` with it).
    Person {
        /// How long to wait for the click (and, with `sign_in`, for the
        /// sign-in before it).
        wait: Duration,
        /// A sign-in page on the way to consent (`not-signed-in`,
        /// `reauth-required`) is handed to the person too, and the driver
        /// waits for the window to reach consent, instead of stopping so a
        /// re-login can sign in by itself.
        sign_in: bool,
        /// Tells the person (stderr, an attention item).
        notify: std::sync::Arc<dyn Fn(&ConsentHandoff) + Send + Sync>,
    },
}

impl std::fmt::Debug for ConsentApprover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Click => f.write_str("Click"),
            Self::Person { wait, sign_in, .. } => {
                f.debug_struct("Person").field("wait", wait).field("sign_in", sign_in).finish()
            }
        }
    }
}

/// The labels the CDP driver reads Claude's authorize page by: roles,
/// accessible names and heading text only, as the email-login driver reads
/// claude.ai ([`crate::claude_email_login::ClaudeSignInLocators`]).
/// **Provisional** until the operator's live verification samples the page;
/// a page outside them fails closed.
pub struct ClaudeConsentLocators;

impl ClaudeConsentLocators {
    /// The accessible name of the one button that approves the grant.
    pub const APPROVE_BUTTON: &'static str = "Authorize";
    /// Text of the consent page: "Claude Code would like to connect to your
    /// Claude chat account" (live on 2026-12-10, with the buttons "Authorize"
    /// and "Decline" and "Logged in as <email>"). Matched in a heading or,
    /// since the live page's element is not known to be one, anywhere in the
    /// page's visible text.
    pub const CONSENT_HEADING_MARKER: &'static str = "would like to connect";
    /// The sign-in page's button (the email-login driver's
    /// `continue_button`).
    pub const SIGN_IN_BUTTON: &'static str = "Continue with email";
    /// The sign-in page's field label (the email-login driver's
    /// `email_field`).
    pub const EMAIL_LABEL: &'static str = "Email";
    /// Headings of a refused grant.
    pub const REFUSED_MARKERS: &'static [&'static str] = &["Authorization failed"];
}

/// One read-only look at the authorize page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsentPageState {
    /// `location.origin`.
    pub origin: String,
    /// `location.pathname`.
    pub path: String,
    /// `document.readyState == "complete"`.
    pub complete: bool,
    /// Visible buttons named [`ClaudeConsentLocators::APPROVE_BUTTON`].
    pub approve: u32,
    /// Sign-in buttons and email labels.
    pub sign_in: u32,
    /// Consent headings.
    pub consent: u32,
    /// Refusal headings.
    pub refused: u32,
}

/// What an authorize page state means before the click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsentPage {
    /// Not yet recognised; keep polling.
    Wait,
    /// The consent page with exactly one approve button.
    Ready,
    /// Stop: not signed in.
    NotSignedIn(String),
    /// Stop: claude.ai's sign-in page on a consent origin
    /// ([`FullLoginError::ReauthRequired`]).
    ReauthRequired(String),
    /// Stop: not the expected page.
    Unexpected(String),
    /// Stop: the provider refused.
    Refused,
}

/// Whether `path` is a sign-in page: it has a `login` segment (claude.ai's
/// `/login`, `/login/…`; a prefixed `/…/login` of a simulated provider). After
/// the authorize hop a signed-out or logged-out browser lands on
/// `/login?reauth=1&from=logout&returnTo=/oauth/authorize…` ("Log in —
/// Continue with your Claude.ai account to authenticate connections", seen
/// on 2026-12-10); whatever buttons it shows, it is never the consent page.
fn is_sign_in_path(path: &str) -> bool {
    path.split('/').any(|segment| segment.eq_ignore_ascii_case("login"))
}

/// Classify a pre-click state against the consent origins
/// ([`FullLoginEndpoints::consent_origins`]).
pub fn classify_consent_page(state: &ConsentPageState, origins: &[String]) -> ConsentPage {
    if !state.complete {
        return ConsentPage::Wait;
    }
    if !origins.contains(&state.origin) {
        return ConsentPage::NotSignedIn(format!(
            "the page moved to {} instead of {}",
            state.origin,
            origins.join(" or ")
        ));
    }
    if is_sign_in_path(&state.path) {
        return ConsentPage::ReauthRequired(format!("the sign-in page of {}", state.origin));
    }
    if state.sign_in > 0 {
        return ConsentPage::NotSignedIn("the authorize page asks to sign in".into());
    }
    if state.refused > 0 {
        return ConsentPage::Refused;
    }
    if state.approve > 1 {
        return ConsentPage::Unexpected(format!(
            "{} approve buttons were found, expected exactly one",
            state.approve
        ));
    }
    if state.approve == 1 && state.consent >= 1 {
        return ConsentPage::Ready;
    }
    ConsentPage::Wait
}

/// The JavaScript that finds buttons by role and accessible name. Every label
/// is embedded as a JSON string literal.
fn locator_prelude() -> String {
    let lit = |s: &str| serde_json::to_string(&s.to_lowercase()).expect("string serializes");
    let refused: Vec<String> =
        ClaudeConsentLocators::REFUSED_MARKERS.iter().copied().map(lit).collect();
    format!(
        "const norm = (s) => (s || '').replace(/\\s+/g, ' ').trim().toLowerCase(); \
         const shown = (e) => {{ const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}; \
         const name = (e) => norm(e.getAttribute('aria-label') || (e.tagName === 'INPUT' ? e.value : e.textContent)); \
         const buttons = Array.from(document.querySelectorAll('button, [role=button], input[type=submit], input[type=button]')).filter(shown); \
         const approve = buttons.filter((b) => name(b) === {approve}); \
         const headings = Array.from(document.querySelectorAll('h1, h2, h3, [role=heading]')).map((e) => norm(e.textContent)); \
         const labels = Array.from(document.querySelectorAll('label')).map((e) => norm(e.textContent)); \
         const refusedMarkers = [{refused}];",
        approve = lit(ClaudeConsentLocators::APPROVE_BUTTON),
        refused = refused.join(", "),
    )
}

fn consent_state_script() -> String {
    let lit = |s: &str| serde_json::to_string(&s.to_lowercase()).expect("string serializes");
    format!(
        "(() => {{ {prelude} \
         return {{ origin: location.origin, path: location.pathname, complete: document.readyState === 'complete', \
         approve: approve.length, \
         signIn: buttons.filter((b) => name(b) === {sign_in}).length + labels.filter((l) => l === {email}).length, \
         consent: headings.filter((h) => h.includes({consent})).length \
           || (norm(document.body ? document.body.innerText : '').includes({consent}) ? 1 : 0), \
         refused: headings.filter((h) => refusedMarkers.some((m) => h.includes(m))).length }}; }})()",
        prelude = locator_prelude(),
        sign_in = lit(ClaudeConsentLocators::SIGN_IN_BUTTON),
        email = lit(ClaudeConsentLocators::EMAIL_LABEL),
        consent = lit(ClaudeConsentLocators::CONSENT_HEADING_MARKER),
    )
}

fn approve_finder() -> String {
    format!(
        "(() => {{ {} return approve.length === 1 ? approve[0] : null; }})()",
        locator_prelude()
    )
}

fn parse_consent_state(value: &Value) -> Option<ConsentPageState> {
    let count = |key: &str| value.get(key).and_then(Value::as_u64).map(|n| n as u32);
    Some(ConsentPageState {
        origin: value.get("origin")?.as_str()?.to_string(),
        path: value.get("path").and_then(Value::as_str).unwrap_or_default().to_string(),
        complete: value.get("complete")?.as_bool()?,
        approve: count("approve")?,
        sign_in: count("signIn")?,
        consent: count("consent")?,
        refused: count("refused")?,
    })
}

/// The consent driver over the Chrome DevTools Protocol: the launch, attach,
/// trusted click and "never reads cookies, storage or passwords" rules of
/// [`crate::cdp_mint`], with the locators of [`ClaudeConsentLocators`].
#[derive(Debug, Clone)]
pub struct CdpConsentTransport {
    /// The browser and the signed-in profile.
    pub launch: BrowserLaunch,
    /// How long the authorize page may take to be recognised.
    pub page_timeout: Duration,
    /// How long the redirect may take after the approval.
    pub callback_timeout: Duration,
    /// Who clicks Authorize.
    pub approver: ConsentApprover,
}

impl CdpConsentTransport {
    /// How long a person has for one step (zero for a driver's click).
    fn person_wait(&self) -> Duration {
        match &self.approver {
            ConsentApprover::Click => Duration::ZERO,
            ConsentApprover::Person { wait, .. } => *wait,
        }
    }

    /// A transport for `launch` with 30-second timeouts whose driver clicks
    /// Authorize itself ([`ConsentApprover::Click`]).
    pub fn new(launch: BrowserLaunch) -> Self {
        Self {
            launch,
            page_timeout: Duration::from_secs(30),
            callback_timeout: Duration::from_secs(30),
            approver: ConsentApprover::Click,
        }
    }
}

async fn read_consent_state(cdp: &mut Cdp, session: &str) -> Option<ConsentPageState> {
    let value = cdp.evaluate(session, &consent_state_script()).await.ok()?;
    parse_consent_state(&value)
}

/// Wait up to `wait` for `redirected` to become `true`. `true` also when its
/// sender is gone (the listener has finished either way).
async fn redirect_arrived(redirected: &mut watch::Receiver<bool>, wait: Duration) -> bool {
    if *redirected.borrow() {
        return true;
    }
    match tokio::time::timeout(wait, redirected.changed()).await {
        Ok(Ok(())) => *redirected.borrow(),
        Ok(Err(_)) => true,
        Err(_) => false,
    }
}

impl CdpConsentTransport {
    async fn drive_page(
        &self,
        cdp: &mut Cdp,
        session: &str,
        authorize_url: &Url,
        origins: &[String],
        mut redirected: watch::Receiver<bool>,
    ) -> Result<(), FullLoginError> {
        let navigated = cdp
            .call(
                "Page.navigate",
                json!({ "url": authorize_url.as_str() }),
                Some(session),
            )
            .await?;
        if navigated.get("errorText").is_some() {
            return Err(FullLoginError::UnexpectedPage(
                "the browser could not load the authorize page".into(),
            ));
        }
        let mut deadline = Instant::now() + self.page_timeout;
        let mut last: Option<ConsentPageState> = None;
        // A person signing in (`ConsentApprover::Person` with `sign_in`):
        // when the window was handed over, and when it last sat on a
        // signed-in landing page.
        let mut signing_in = false;
        let mut landed_since: Option<Instant> = None;
        loop {
            if redirect_arrived(&mut redirected, Duration::ZERO).await {
                // The provider redirected without a click (an already
                // approved client); the listener's verdict decides.
                return Ok(());
            }
            if let Some(state) = read_consent_state(cdp, session).await {
                let page = classify_consent_page(&state, origins);
                let person_signs_in = matches!(
                    &self.approver,
                    ConsentApprover::Person { sign_in: true, .. }
                ) && matches!(
                    page,
                    ConsentPage::NotSignedIn(_) | ConsentPage::ReauthRequired(_)
                );
                if person_signs_in || signing_in {
                    if !signing_in && person_signs_in {
                        if let ConsentApprover::Person { wait, notify, .. } = &self.approver {
                            notify(&ConsentHandoff {
                                step: HandoffStep::SignIn,
                                origin: state.origin.clone(),
                                wait: *wait,
                            });
                            deadline = Instant::now() + *wait;
                        }
                        signing_in = true;
                    }
                    if page == ConsentPage::Ready {
                        break;
                    }
                    if page == ConsentPage::Refused {
                        return Err(FullLoginError::ConsentRefused);
                    }
                    // The email link can leave the window on claude.ai's
                    // signed-in landing page (`/new`) rather than back on
                    // the authorize page; after a moment there, open the
                    // authorize page again.
                    let landed = state.complete
                        && origins.contains(&state.origin)
                        && matches!(state.path.as_str(), "/" | "/new");
                    landed_since = match (landed, landed_since) {
                        (true, Some(since)) if since.elapsed() >= Duration::from_secs(3) => {
                            let _ = cdp
                                .call(
                                    "Page.navigate",
                                    json!({ "url": authorize_url.as_str() }),
                                    Some(session),
                                )
                                .await;
                            None
                        }
                        (true, since) => since.or_else(|| Some(Instant::now())),
                        (false, _) => None,
                    };
                    if Instant::now() >= deadline {
                        return Err(FullLoginError::ConsentNotGiven(
                            self.person_wait().as_secs().div_ceil(60),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                match page {
                    ConsentPage::Ready => break,
                    ConsentPage::NotSignedIn(why) => return Err(FullLoginError::NotSignedIn(why)),
                    ConsentPage::ReauthRequired(why) => {
                        return Err(FullLoginError::ReauthRequired(why));
                    }
                    ConsentPage::Unexpected(why) => {
                        return Err(FullLoginError::UnexpectedPage(why));
                    }
                    ConsentPage::Refused => return Err(FullLoginError::ConsentRefused),
                    ConsentPage::Wait => last = Some(state),
                }
            }
            if Instant::now() >= deadline {
                return Err(FullLoginError::UnexpectedPage(match last {
                    Some(s) if s.complete => format!(
                        "none of the expected sign-in or consent elements appeared (approve \
                         buttons: {}, consent headings: {})",
                        s.approve, s.consent
                    ),
                    _ => "the page did not finish loading".into(),
                }));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        let deadline = match &self.approver {
            ConsentApprover::Click => {
                crate::cdp_mint::click_found(
                    cdp,
                    session,
                    &approve_finder(),
                    "the Authorize button",
                )
                .await?;
                Instant::now() + self.callback_timeout
            }
            ConsentApprover::Person { wait, notify, .. } => {
                let origin =
                    read_consent_state(cdp, session).await.map(|s| s.origin).unwrap_or_default();
                notify(&ConsentHandoff {
                    step: HandoffStep::Consent,
                    origin,
                    wait: *wait,
                });
                Instant::now() + *wait
            }
        };
        loop {
            if redirect_arrived(&mut redirected, Duration::from_millis(200)).await {
                return Ok(());
            }
            if let Some(state) = read_consent_state(cdp, session).await {
                if origins.contains(&state.origin) && state.refused > 0 {
                    return Err(FullLoginError::ConsentRefused);
                }
            }
            if Instant::now() >= deadline {
                return Err(match &self.approver {
                    ConsentApprover::Click => FullLoginError::NoCallback,
                    ConsentApprover::Person { wait, .. } => {
                        FullLoginError::ConsentNotGiven(wait.as_secs().div_ceil(60))
                    }
                });
            }
        }
    }
}

#[async_trait::async_trait]
impl ConsentTransport for CdpConsentTransport {
    async fn approve(
        &mut self,
        authorize_url: &Url,
        consent_origins: &[String],
        redirected: watch::Receiver<bool>,
    ) -> Result<(), FullLoginError> {
        let browser = LaunchedBrowser::launch(&self.launch).await?;
        let outcome: Result<(), FullLoginError> = async {
            let mut cdp = browser.devtools().await?;
            let (target_id, session) = crate::cdp_mint::attach_first_page(&mut cdp).await?;
            let result = self
                .drive_page(
                    &mut cdp,
                    &session,
                    authorize_url,
                    consent_origins,
                    redirected,
                )
                .await;
            let _ = cdp.call("Target.closeTarget", json!({ "targetId": target_id }), None).await;
            let _ = cdp.call("Browser.close", json!({}), None).await;
            result
        }
        .await;
        browser.terminate().await;
        outcome
    }

    fn approval_window(&self) -> Duration {
        let approval = match &self.approver {
            ConsentApprover::Click => self.callback_timeout,
            // A sign-in and then the click, each up to `wait`.
            ConsentApprover::Person { wait, sign_in, .. } => {
                if *sign_in {
                    *wait * 2
                } else {
                    *wait
                }
            }
        };
        self.launch.startup_timeout + self.page_timeout + approval
    }
}

// ---------------------------------------------------------------------------
// The mint
// ---------------------------------------------------------------------------

/// What a mint is for.
#[derive(Debug, Clone)]
pub struct FullLoginRequest {
    /// The provider endpoints.
    pub endpoints: FullLoginEndpoints,
    /// The account the login must belong to: at least 12 hex characters of
    /// [`account_fingerprint`] (`--expect-account-fingerprint`).
    pub expected_account: Option<String>,
    /// How long the loopback listener waits for the redirect.
    pub callback_timeout: Duration,
}

impl FullLoginRequest {
    /// A request against `endpoints` with a two-minute listener.
    pub fn new(endpoints: FullLoginEndpoints) -> Self {
        Self {
            endpoints,
            expected_account: None,
            callback_timeout: Duration::from_secs(120),
        }
    }
}

fn http_client() -> Result<reqwest::Client, FullLoginError> {
    crate::outbound_guard::guard(
        reqwest::Client::builder()
            // A redirect could carry the code or a bearer elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT),
    )
    .build()
    .map_err(|e| FullLoginError::Config(format!("cannot build the HTTP client: {e}")))
}

/// A short, secret-free description of a request error.
fn request_error_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else {
        "transport"
    }
}

/// The provider's error code of a refusal, if it is a short identifier.
fn error_label(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error").and_then(|e| {
                e.as_str()
                    .map(str::to_string)
                    .or_else(|| e.get("type")?.as_str().map(str::to_string))
            })
        })
        .filter(|code| {
            code.len() <= 64
                && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .map(|code| format!(" ({code})"))
        .unwrap_or_default()
}

async fn exchange_code(
    client: &reqwest::Client,
    endpoints: &FullLoginEndpoints,
    code: &str,
    redirect_uri: &str,
    pkce: &Pkce,
) -> Result<TokenResponse, FullLoginError> {
    let mut body = json!({
        "grant_type": "authorization_code",
        "code": code,
        "redirect_uri": redirect_uri,
        "client_id": crate::claude::CLAUDE_OAUTH_CLIENT_ID,
        "code_verifier": pkce.verifier(),
        "state": pkce.state(),
    });
    let sent = client
        .post(endpoints.token.clone())
        .header(
            reqwest::header::USER_AGENT,
            crate::claude::CLAUDE_OAUTH_USER_AGENT,
        )
        .json(&body)
        .send()
        .await;
    zeroize_value(&mut body);
    let response = sent.map_err(|e| {
        FullLoginError::ExchangeFailed(format!("the request failed ({})", request_error_kind(&e)))
    })?;
    let status = response.status().as_u16();
    let answer = Zeroizing::new(
        response
            .bytes()
            .await
            .map_err(|_| FullLoginError::ExchangeFailed("the answer was cut off".into()))?
            .to_vec(),
    );
    if !(200..300).contains(&status) {
        if let Some(refusal) = crate::claude::trusted_device_refusal(&answer) {
            return Err(FullLoginError::TrustedDeviceRequired(refusal.to_string()));
        }
        return Err(FullLoginError::ExchangeFailed(format!(
            "the token endpoint answered HTTP {status}{}",
            error_label(&answer)
        )));
    }
    let tokens = TokenResponse::parse(&answer).ok_or_else(|| {
        FullLoginError::MalformedAnswer("the token answer carries no access token".into())
    })?;
    for (present, field) in [
        (tokens.refresh_token.is_some(), "refresh_token"),
        (tokens.expires_in.is_some(), "expires_in"),
        (tokens.scope.is_some(), "scope"),
    ] {
        if !present {
            return Err(FullLoginError::MalformedAnswer(format!(
                "the token answer carries no {field}"
            )));
        }
    }
    Ok(tokens)
}

/// What the profile endpoint says about the login's account.
struct Profile {
    account_uuid: String,
    organization_uuid: Option<String>,
    organization_type: Option<String>,
    rate_limit_tier: Option<String>,
}

async fn fetch_profile(
    client: &reqwest::Client,
    endpoints: &FullLoginEndpoints,
    access_token: &str,
) -> Result<Profile, FullLoginError> {
    let response = client
        .get(endpoints.profile.clone())
        .bearer_auth(access_token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| {
            FullLoginError::ProfileFailed(format!(
                "the request failed ({})",
                request_error_kind(&e)
            ))
        })?;
    let status = response.status().as_u16();
    let body = response
        .bytes()
        .await
        .map_err(|_| FullLoginError::ProfileFailed("the answer was cut off".into()))?;
    if !(200..300).contains(&status) {
        if let Some(refusal) = crate::claude::trusted_device_refusal(&body) {
            return Err(FullLoginError::TrustedDeviceRequired(refusal.to_string()));
        }
        return Err(FullLoginError::ProfileFailed(format!(
            "the profile endpoint answered HTTP {status}{}",
            error_label(&body)
        )));
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| FullLoginError::MalformedAnswer("the profile answer is not JSON".into()))?;
    let text = |path: &[&str]| {
        let mut current = &value;
        for key in path {
            current = current.get(key)?;
        }
        current.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };
    let account_uuid = text(&["account", "uuid"]).ok_or_else(|| {
        FullLoginError::MalformedAnswer("the profile answer names no account".into())
    })?;
    Ok(Profile {
        account_uuid,
        organization_uuid: text(&["organization", "uuid"]),
        organization_type: text(&["organization", "organization_type"]),
        rate_limit_tier: text(&["organization", "rate_limit_tier"]),
    })
}

/// Claude Code's `subscriptionType` for an organization type.
pub fn subscription_type_of(organization_type: &str) -> Option<&'static str> {
    match organization_type {
        "claude_max" => Some("max"),
        "claude_pro" => Some("pro"),
        "claude_enterprise" => Some("enterprise"),
        "claude_team" => Some("team"),
        _ => None,
    }
}

/// The stored payload: `claudeAiOauth` exactly as Claude Code stores it, and
/// the account record.
fn assemble_payload(
    tokens: &TokenResponse,
    profile: &Profile,
    received_at: DateTime<Utc>,
) -> (Value, Vec<String>, DateTime<Utc>) {
    let after = |seconds: u64| {
        received_at
            + chrono::Duration::seconds(i64::try_from(seconds).unwrap_or(i64::MAX / 2_000_000))
    };
    let scopes = crate::claude::parse_response_scope(tokens.scope.as_deref().unwrap_or_default());
    let expires_at = after(tokens.expires_in.unwrap_or_default());
    let subscription = profile.organization_type.as_deref().and_then(subscription_type_of);
    let mut oauth = Map::new();
    oauth.insert(
        "accessToken".into(),
        Value::String(tokens.access_token.clone().unwrap_or_default()),
    );
    oauth.insert(
        "refreshToken".into(),
        Value::String(tokens.refresh_token.clone().unwrap_or_default()),
    );
    oauth.insert(
        "expiresAt".into(),
        Value::from(expires_at.timestamp_millis()),
    );
    oauth.insert(
        "scopes".into(),
        Value::Array(scopes.iter().cloned().map(Value::String).collect()),
    );
    oauth.insert("subscriptionType".into(), json!(subscription));
    oauth.insert("rateLimitTier".into(), json!(profile.rate_limit_tier));
    if let Some(seconds) = tokens.refresh_token_expires_in {
        oauth.insert(
            "refreshTokenExpiresAt".into(),
            Value::from(after(seconds).timestamp_millis()),
        );
    }
    let mut record = Map::new();
    record.insert(
        "accountSha256".into(),
        Value::String(account_fingerprint(&profile.account_uuid)),
    );
    if let Some(organization) = &profile.organization_uuid {
        record.insert(
            "organizationSha256".into(),
            Value::String(account_fingerprint(organization)),
        );
    }
    let mut payload = Map::new();
    payload.insert("claudeAiOauth".into(), Value::Object(oauth));
    payload.insert(ACCOUNT_RECORD_KEY.into(), Value::Object(record));
    (Value::Object(payload), scopes, expires_at)
}

/// A token answer whose token strings are overwritten when it is dropped, on
/// the success path and on every refusal after the exchange alike.
struct ZeroizingTokens(TokenResponse);

impl std::ops::Deref for ZeroizingTokens {
    type Target = TokenResponse;

    fn deref(&self) -> &TokenResponse {
        &self.0
    }
}

impl Drop for ZeroizingTokens {
    fn drop(&mut self) {
        for field in [
            &mut self.0.access_token,
            &mut self.0.refresh_token,
            &mut self.0.id_token,
        ] {
            if let Some(text) = field.as_mut() {
                text.zeroize();
            }
        }
    }
}

/// Mint a full login: the authorization-code grant with PKCE, the consent
/// driven by `transport`, the code exchange, the profile and the account
/// check. Nothing is stored here ([`store_full_login`] does).
pub async fn mint_full_login(
    transport: &mut dyn ConsentTransport,
    request: &FullLoginRequest,
) -> Result<MintedFullLogin, FullLoginError> {
    if let Some(expected) = &request.expected_account {
        if !valid_fingerprint_prefix(expected) {
            return Err(FullLoginError::Config(
                "the expected account fingerprint must be at least 12 hex characters".into(),
            ));
        }
    }
    let client = http_client()?;
    let pkce = Pkce::generate();
    let listener = CallbackListener::bind().await?;
    let redirect_uri = listener.redirect_uri();
    let authorize_url = request.endpoints.authorize_url(&redirect_uri, &pkce);
    let (arrived, redirected) = watch::channel(false);
    let state = Zeroizing::new(pkce.state().to_string());
    let timeout = request.callback_timeout.max(transport.approval_window());
    let callback =
        tokio::spawn(async move { listener.accept_one(state.as_str(), arrived, timeout).await });

    if let Err(error) = transport
        .approve(
            &authorize_url,
            &request.endpoints.consent_origins(),
            redirected,
        )
        .await
    {
        callback.abort();
        return Err(error);
    }
    let code = callback.await.map_err(|_| FullLoginError::NoCallback)??;

    // Zeroed on every return below, the refusals included.
    let tokens = ZeroizingTokens(
        exchange_code(&client, &request.endpoints, &code, &redirect_uri, &pkce).await?,
    );
    drop(code);
    let received_at = Utc::now();
    let granted = crate::claude::parse_response_scope(tokens.scope.as_deref().unwrap_or_default());
    let missing: Vec<&str> = REQUIRED_SCOPES
        .iter()
        .copied()
        .filter(|s| !granted.iter().any(|g| g == s))
        .collect();
    if !missing.is_empty() {
        return Err(FullLoginError::InsufficientScope(missing.join(", ")));
    }
    let access = Zeroizing::new(tokens.access_token.clone().unwrap_or_default());
    let profile = fetch_profile(&client, &request.endpoints, &access).await?;
    let fingerprint = account_fingerprint(&profile.account_uuid);
    if let Some(expected) = &request.expected_account {
        if !fingerprint_matches(expected, &fingerprint) {
            return Err(FullLoginError::WrongAccount {
                expected: short_fingerprint(&expected.trim().to_ascii_lowercase()),
                found: short_fingerprint(&fingerprint),
            });
        }
    }
    let (payload, scopes, expires_at) = assemble_payload(&tokens, &profile, received_at);
    drop(tokens);
    tracing::info!(
        account = %short_fingerprint(&fingerprint),
        scopes = scopes.len(),
        "minted a Claude full login"
    );
    Ok(MintedFullLogin {
        payload: SecretPayload::new(payload),
        account_fingerprint: fingerprint,
        organization_fingerprint: profile.organization_uuid.as_deref().map(account_fingerprint),
        subscription_type: profile
            .organization_type
            .as_deref()
            .and_then(subscription_type_of)
            .map(str::to_string),
        scopes,
        expires_at,
    })
}

// ---------------------------------------------------------------------------
// Custody
// ---------------------------------------------------------------------------

/// What [`store_full_login`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOutcome {
    /// A new held account (or custody of an unheld Claude account) was
    /// committed.
    NewCustody,
    /// The login of an account held here was replaced (a re-authentication:
    /// a new token family).
    Reauthenticated,
}

/// The account fingerprint a stored full login records.
pub fn recorded_account_fingerprint(payload: &Value) -> Option<&str> {
    payload
        .get(ACCOUNT_RECORD_KEY)?
        .get("accountSha256")?
        .as_str()
        .filter(|s| !s.is_empty())
}

/// Why the existing account `existing` cannot receive a full login minted on
/// the vault device `device`: it is encrypted at rest, holds a setup token
/// ([`FullLoginError::SetupTokenAccount`]), or is held by another device.
fn refuse_unholdable_target(existing: &Account, device: &str) -> Result<(), FullLoginError> {
    let account_name = &existing.name;
    if existing.encrypted {
        return Err(FullLoginError::Store(format!(
            "claude:{account_name} is encrypted at rest and cannot be held (`ah credentials \
             decrypt` it first)"
        )));
    }
    if existing.credential_kind == Some(crate::kind::CredentialKind::LongLivedIssuedToken) {
        return Err(FullLoginError::SetupTokenAccount {
            account: account_name.clone(),
        });
    }
    if let Some(holder) = &existing.holder {
        if holder.device != device {
            return Err(FullLoginError::NotHeld(format!(
                "claude:{account_name} is held by another device; re-authenticate it there"
            )));
        }
    }
    Ok(())
}

/// Refuse, before any browser opens, a mint whose login [`store_full_login`]
/// would refuse after consent for a reason the registry already shows: this
/// host is not a vault device ([`FullLoginError::NoVaultDevice`]), or the
/// account `account_name` exists and cannot hold the login (encrypted at
/// rest, a setup token, held by another device). The checks that need the
/// minted login (the account fingerprint) stay in [`store_full_login`].
pub async fn check_full_login_target(
    config: &CredentialsConfig,
    account_name: &str,
) -> Result<(), FullLoginError> {
    let device = this_host_device_id(config).ok_or(FullLoginError::NoVaultDevice)?;
    let registry = load_registry(config).await.map_err(FullLoginError::store)?;
    match registry.find_account_by_name_and_agent(account_name, &AgentSoftware::Claude) {
        Some(existing) => refuse_unholdable_target(existing, &device),
        None => Ok(()),
    }
}

/// Store `minted` as the held Claude login `account_name` of this host.
///
/// A new name becomes a held `rotating-token` entry with a holder record
/// naming this vault device ([`crate::custody::commit_custody`]). For an
/// account that already exists, the login must be the same account: the
/// account fingerprint it records must equal the minted one, or, when it
/// records none, `operator_asserted` must be set (the caller checked
/// `--expect-account-fingerprint`); otherwise [`FullLoginError::WrongAccount`]
/// and nothing changes. An account held here is then re-authenticated under
/// its credential-file lock: the login replaced, the refresh journal removed,
/// the holder record kept with `last_refresh_error` cleared and `status =
/// "active"`.
pub async fn store_full_login(
    config: &CredentialsConfig,
    account_name: &str,
    minted: &MintedFullLogin,
    operator_asserted: bool,
) -> Result<(Account, StoreOutcome), FullLoginError> {
    let device = this_host_device_id(config).ok_or(FullLoginError::NoVaultDevice)?;
    let payload = minted.payload.expose();
    let refresh_sha = crate::custody::refresh_token_sha256(AgentSoftware::Claude, payload)
        .ok_or_else(|| FullLoginError::MalformedAnswer("the login has no refresh token".into()))?;
    let registry = load_registry(config).await.map_err(FullLoginError::store)?;
    let existing = registry
        .find_account_by_name_and_agent(account_name, &AgentSoftware::Claude)
        .cloned();
    let Some(existing) = existing else {
        let account = Account::new(account_name.to_string(), AgentSoftware::Claude);
        let held = crate::custody::commit_custody(config, account, payload, &device)
            .await
            .map_err(FullLoginError::store)?;
        return Ok((held, StoreOutcome::NewCustody));
    };
    refuse_unholdable_target(&existing, &device)?;

    let lock = lock_account_credentials(config, &existing)
        .await
        .map_err(FullLoginError::store)?;
    let stored = read_account_credentials(config, &existing, None).await.ok();
    match stored.as_ref().and_then(recorded_account_fingerprint) {
        Some(recorded) if recorded != minted.account_fingerprint => {
            return Err(FullLoginError::WrongAccount {
                expected: short_fingerprint(recorded),
                found: short_fingerprint(&minted.account_fingerprint),
            });
        }
        Some(_) => {}
        None if operator_asserted => {}
        None => {
            return Err(FullLoginError::WrongAccount {
                expected: "unknown (the account records no Claude account; pass \
                           --expect-account-fingerprint)"
                    .into(),
                found: short_fingerprint(&minted.account_fingerprint),
            });
        }
    }

    if existing.holder.is_none() {
        // An unheld Claude login under this name: custody of the new login.
        drop(lock);
        let held = crate::custody::commit_custody(config, existing, payload, &device)
            .await
            .map_err(FullLoginError::store)?;
        return Ok((held, StoreOutcome::NewCustody));
    }

    write_account_credentials_while_locked(config, &existing, payload, None, None)
        .await
        .map_err(FullLoginError::store)?;
    remove_journal(config, &existing).await.map_err(FullLoginError::store)?;
    let mut registry = load_registry(config).await.map_err(FullLoginError::store)?;
    let entry = registry
        .accounts
        .iter_mut()
        .find(|entry| entry.name == existing.name && entry.agent == existing.agent)
        .ok_or_else(|| FullLoginError::Store(format!("claude:{account_name} vanished")))?;
    entry.status = AccountStatus::Active;
    entry.credential_kind = Some(crate::kind::CredentialKind::RotatingToken);
    if let Some(holder) = entry.holder.as_mut() {
        holder.last_refresh_error.clear();
        holder.last_refresh_error_reason.clear();
        holder.handed_over_refresh_token_sha256 = refresh_sha;
    }
    let updated = entry.clone();
    save_registry(config, &registry).await.map_err(FullLoginError::store)?;
    drop(lock);
    Ok((updated, StoreOutcome::Reauthenticated))
}

// ---------------------------------------------------------------------------
// Launch materialization
// ---------------------------------------------------------------------------

/// What [`materialize`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Materialized {
    /// `<dir>/.credentials.json`.
    pub credentials_file: PathBuf,
    /// When the materialized access token expires.
    pub expires_at: DateTime<Utc>,
    /// Whether the held login was refreshed first.
    pub refreshed: bool,
    /// The account fingerprint the held login records
    /// ([`recorded_account_fingerprint`]), when it records one.
    pub account_fingerprint: Option<String>,
}

impl Materialized {
    /// The variables the launcher removes from the Claude Code child
    /// environment ([`CHILD_ENV_REMOVALS`]).
    pub fn env_removals(&self) -> &'static [&'static str] {
        &CHILD_ENV_REMOVALS
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

fn prepare_dir(dir: &Path) -> Result<(), FullLoginError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(FullLoginError::Store(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir).map_err(FullLoginError::store)?;
        }
        Err(e) => return Err(FullLoginError::store(e)),
    }
    set_mode(dir, 0o700).map_err(FullLoginError::store)
}

/// The `.credentials.json` of a materialized login: the access token,
/// expiry, scopes and plan fields, and [`REFRESH_TOKEN_PLACEHOLDER`].
fn launch_credentials(stored: &Value) -> Result<Value, FullLoginError> {
    let oauth = stored
        .get("claudeAiOauth")
        .and_then(Value::as_object)
        .ok_or_else(|| FullLoginError::Store("the held login has no claudeAiOauth".into()))?;
    let mut out = Map::new();
    for field in [
        "accessToken",
        "expiresAt",
        "scopes",
        "subscriptionType",
        "rateLimitTier",
    ] {
        if let Some(value) = oauth.get(field) {
            out.insert(field.to_string(), value.clone());
        }
    }
    out.insert(
        "refreshToken".to_string(),
        Value::String(REFRESH_TOKEN_PLACEHOLDER.into()),
    );
    Ok(json!({ "claudeAiOauth": out }))
}

/// Refuse a `.credentials.json` whose refresh token is a real one, not
/// [`REFRESH_TOKEN_PLACEHOLDER`]. A missing file, one without a refresh
/// token, or one that does not parse (a crashed write) is replaced.
async fn refuse_foreign_login(path: &Path) -> Result<(), FullLoginError> {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(FullLoginError::store(e)),
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(());
    };
    // Zeroized on drop.
    let value = SecretPayload::new(value);
    let foreign = value
        .expose()
        .pointer("/claudeAiOauth/refreshToken")
        .and_then(Value::as_str)
        .is_some_and(|token| !token.is_empty() && token != REFRESH_TOKEN_PLACEHOLDER);
    if foreign {
        return Err(FullLoginError::ForeignLogin(path.display().to_string()));
    }
    Ok(())
}

/// Seed `hasCompletedOnboarding` in `<dir>/.claude.json`, keeping its other
/// fields. A file that is not a JSON object is left alone and refused.
async fn seed_state_file(dir: &Path) -> Result<(), FullLoginError> {
    let path = dir.join(STATE_FILE);
    let mut state = match tokio::fs::read(&path).await {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(map)) => map,
            _ => {
                return Err(FullLoginError::Store(format!(
                    "{} is not a JSON object; it was not overwritten",
                    path.display()
                )));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(FullLoginError::store(e)),
    };
    if state.get("hasCompletedOnboarding") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    state.insert("hasCompletedOnboarding".into(), Value::Bool(true));
    let bytes = serde_json::to_vec_pretty(&Value::Object(state)).map_err(FullLoginError::store)?;
    atomic_write_private_file(&path, &bytes).await.map_err(FullLoginError::store)
}

/// Materialize the held full login `account` into `dir`, the account's own
/// `CLAUDE_CONFIG_DIR`, for one launch.
///
/// Under the held-login lock: when the access token expires within `margin`
/// (default [`DEFAULT_LAUNCH_MARGIN`]), refresh it through the held refresh
/// (single-flight, journal and lock rules of
/// [`crate::held::refresh_held_login`]) against `endpoints`; then write
/// `<dir>/.credentials.json` (`0600`, directory `0700`) with the placeholder
/// refresh token and seed `hasCompletedOnboarding` in `<dir>/.claude.json`.
/// The launcher removes [`Materialized::env_removals`] from the child
/// environment.
pub async fn materialize(
    config: &CredentialsConfig,
    account: &Account,
    dir: &Path,
    margin: Duration,
    endpoints: &RefreshEndpoints,
) -> Result<Materialized, FullLoginError> {
    let registry = load_registry(config).await.map_err(FullLoginError::store)?;
    let entry = registry
        .find_account_by_name_and_agent(&account.name, &AgentSoftware::Claude)
        .cloned()
        .ok_or_else(|| FullLoginError::NotHeld(format!("no Claude account {}", account.name)))?;
    let device = this_host_device_id(config).ok_or(FullLoginError::NoVaultDevice)?;
    if !crate::held::is_held_by(&entry, Some(device.as_str())) {
        return Err(FullLoginError::NotHeld(format!(
            "claude:{} is not held by this host",
            entry.name
        )));
    }
    if let Some(failure) = HeldFailure::recorded(&entry) {
        return Err(FullLoginError::Refresh(failure));
    }

    let lock = lock_account_credentials(config, &entry).await.map_err(FullLoginError::store)?;
    // Again under the lock: a launcher that waited on it must not present a
    // token the one before it saw refused (or reported reused).
    if let Some(failure) = crate::held::recorded_failure_on_disk(config, &entry).await {
        return Err(FullLoginError::Refresh(failure));
    }
    let stored = SecretPayload::new(
        read_account_credentials(config, &entry, None)
            .await
            .map_err(FullLoginError::store)?,
    );
    if !matches!(
        HeldLoginShape::of(AgentSoftware::Claude, stored.expose()),
        Some(HeldLoginShape::ClaudeAiOauth { .. })
    ) {
        return Err(FullLoginError::Store(format!(
            "claude:{} is not a Claude full login",
            entry.name
        )));
    }
    // Below the floor, Claude Code would refresh with the placeholder during
    // the launch. A margin too large to subtract makes every token due (never
    // a panic).
    let margin =
        chrono::Duration::from_std(margin.max(MIN_LAUNCH_MARGIN)).unwrap_or(chrono::Duration::MAX);
    // Checked before any refresh, so a refused launch spends no rotation.
    let credentials_file = dir.join(CREDENTIALS_FILE);
    refuse_foreign_login(&credentials_file).await?;
    let due = crate::claude::access_expires_at_of(stored.expose()).is_none_or(|expires| {
        expires
            .checked_sub_signed(margin)
            .is_none_or(|refresh_from| refresh_from <= Utc::now())
    });
    let account_fingerprint = recorded_account_fingerprint(stored.expose()).map(str::to_string);
    let (current, refreshed) = if due {
        let report = refresh_held_login_while_locked(
            config,
            &entry,
            endpoints,
            &RefreshRequest {
                expected_refresh_token_sha256: None,
                force: true,
            },
            &lock,
        )
        .await
        .map_err(FullLoginError::Refresh)?;
        (SecretPayload::new(report.payload.clone()), true)
    } else {
        (stored, false)
    };
    let trigger = chrono::Duration::from_std(CLAUDE_REFRESH_TRIGGER).expect("five minutes");
    let expires_at = crate::claude::access_expires_at_of(current.expose())
        .filter(|expires| *expires > Utc::now() + trigger)
        .ok_or_else(|| {
            FullLoginError::Store(
                "the held login's access token expires within Claude Code's refresh window \
                 after its refresh"
                    .into(),
            )
        })?;

    prepare_dir(dir)?;
    let mut credentials = launch_credentials(current.expose())?;
    let bytes = Zeroizing::new(serde_json::to_vec(&credentials).map_err(FullLoginError::store)?);
    zeroize_value(&mut credentials);
    atomic_write_private_file(&credentials_file, &bytes)
        .await
        .map_err(FullLoginError::store)?;
    seed_state_file(dir).await?;
    drop(lock);
    tracing::info!(
        account = %entry.name,
        refreshed,
        "materialized a Claude full login for a launch"
    );
    Ok(Materialized {
        credentials_file,
        expires_at,
        refreshed,
        account_fingerprint,
    })
}

/// Seed `oauthAccount.accountUuid` and `oauthAccount.organizationUuid` in
/// `<dir>/.claude.json` for a materialized login (spec Claude-Code-Web.md
/// § "Accounts and their logins": the preflight's GitHub calls name the
/// organization, and Claude Code reads its account from this file).
///
/// The held login records only fingerprints, never the uuids, so they come
/// from the profile endpoint, called with the materialized access token.
/// Nothing is fetched when the file already names an organization and an
/// account whose fingerprint is `expected` (or any account when `expected`
/// is `None`). The profile's account must be `expected`
/// ([`FullLoginError::WrongAccount`] otherwise, and nothing is written).
/// The other keys of the file, and of `oauthAccount` when the account is
/// unchanged, are kept.
pub async fn seed_account_identity(
    dir: &Path,
    endpoints: &FullLoginEndpoints,
    expected: Option<&str>,
) -> Result<(), FullLoginError> {
    let path = dir.join(STATE_FILE);
    let mut state = match tokio::fs::read(&path).await {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(map)) => map,
            _ => {
                return Err(FullLoginError::Store(format!(
                    "{} is not a JSON object; it was not overwritten",
                    path.display()
                )));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(FullLoginError::store(e)),
    };
    let text_of = |key: &str| {
        state
            .get("oauthAccount")
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let known_account = text_of("accountUuid");
    if let (Some(account), Some(_)) = (&known_account, text_of("organizationUuid")) {
        if expected.is_none_or(|e| fingerprint_matches(e, &account_fingerprint(account))) {
            return Ok(());
        }
    }

    let credentials = SecretPayload::new(
        serde_json::from_slice::<Value>(&Zeroizing::new(
            tokio::fs::read(dir.join(CREDENTIALS_FILE))
                .await
                .map_err(FullLoginError::store)?,
        ))
        .map_err(|_| FullLoginError::Store("the materialized login is not JSON".into()))?,
    );
    let access = Zeroizing::new(
        credentials
            .expose()
            .pointer("/claudeAiOauth/accessToken")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                FullLoginError::Store("the materialized login has no access token".into())
            })?
            .to_string(),
    );
    drop(credentials);
    let profile = fetch_profile(&http_client()?, endpoints, &access).await?;
    let found = account_fingerprint(&profile.account_uuid);
    if let Some(expected) = expected {
        if !fingerprint_matches(expected, &found) {
            return Err(FullLoginError::WrongAccount {
                expected: short_fingerprint(expected),
                found: short_fingerprint(&found),
            });
        }
    }
    let organization = profile.organization_uuid.clone().ok_or_else(|| {
        FullLoginError::MalformedAnswer("the profile answer names no organization".into())
    })?;
    // Another account's remembered fields (its e-mail, its role) go.
    let mut account = match state.remove("oauthAccount") {
        Some(Value::Object(map)) if known_account.as_deref() == Some(&profile.account_uuid) => map,
        _ => Map::new(),
    };
    account.insert(
        "accountUuid".into(),
        Value::String(profile.account_uuid.clone()),
    );
    account.insert("organizationUuid".into(), Value::String(organization));
    state.insert("oauthAccount".into(), Value::Object(account));
    let bytes = serde_json::to_vec_pretty(&Value::Object(state)).map_err(FullLoginError::store)?;
    atomic_write_private_file(&path, &bytes).await.map_err(FullLoginError::store)
}

/// Materialize the held full login of the Claude account `account_name`
/// into `dir` for an `ah cloud` preflight, launch or watch pass (spec
/// Claude-Code-Web.md § "Accounts and their logins"): [`materialize`] with
/// [`DEFAULT_LAUNCH_MARGIN`], then [`seed_account_identity`]. `Ok(None)`
/// when the credential registry has no Claude account of that name (the
/// directory is then the operator's to fill). A setup-token account is
/// refused ([`FullLoginError::SetupTokenAccount`]).
pub async fn materialize_cloud_login(
    config: &CredentialsConfig,
    account_name: &str,
    dir: &Path,
    endpoints: &FullLoginEndpoints,
) -> Result<Option<Materialized>, FullLoginError> {
    let registry = load_registry(config).await.map_err(FullLoginError::store)?;
    let Some(entry) = registry
        .find_account_by_name_and_agent(account_name, &AgentSoftware::Claude)
        .cloned()
    else {
        return Ok(None);
    };
    if entry.credential_kind == Some(crate::kind::CredentialKind::LongLivedIssuedToken) {
        return Err(FullLoginError::SetupTokenAccount {
            account: entry.name,
        });
    }
    let refresh = endpoints.refresh_endpoints(None)?;
    let materialized = materialize(config, &entry, dir, DEFAULT_LAUNCH_MARGIN, &refresh).await?;
    seed_account_identity(dir, endpoints, materialized.account_fingerprint.as_deref()).await?;
    Ok(Some(materialized))
}

/// The held-login lock of the cloud account `account_name`: the lock
/// [`materialize`] holds while it refreshes and writes the login. A provider
/// action sent with the login that must not race a refresh of it, the claim
/// of a banked reset (Claude-Code-Web.md CLD-AREQ17, milestone CLD-M11),
/// runs while holding it. `Ok(None)` when the credential registry has no
/// Claude account of that name (the login is then the operator's directory,
/// and the caller locks its file instead).
pub async fn lock_cloud_login(
    config: &CredentialsConfig,
    account_name: &str,
) -> Result<Option<crate::storage::CredentialFileLock>, FullLoginError> {
    let registry = load_registry(config).await.map_err(FullLoginError::store)?;
    let Some(entry) = registry
        .find_account_by_name_and_agent(account_name, &AgentSoftware::Claude)
        .cloned()
    else {
        return Ok(None);
    };
    lock_account_credentials(config, &entry)
        .await
        .map(Some)
        .map_err(FullLoginError::store)
}

#[cfg(test)]
#[path = "claude_full_login_tests.rs"]
pub(crate) mod tests;
