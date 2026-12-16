// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Google OAuth logins the remote LLM proxy serves: agy's Google-account
//! login (`specs/Remote-LLM-Proxy-Google-Logins.md`, decision Q32) and Gemini
//! CLI's "Sign in with Google" login (the same spec, § Gemini CLI, decision
//! Q48).
//!
//! agy keeps its login as a `StoredToken` (a Go `oauth2.Token` wrapped with
//! an `auth_method`; `specs/3rd-Party-Agents/AntiGravity.md` § Credentials).
//! Gemini CLI keeps its login in `~/.gemini/oauth_creds.json`, the
//! `Credentials` object of Google's Node client library
//! (`google-auth-library`: `access_token`, `refresh_token`, `expiry_date` in
//! milliseconds, `scope`, `token_type`, `id_token`); `ah credentials import
//! gemini` stores it under the key `oauth_creds.json`. Both refresh tokens
//! are Google OAuth refresh tokens, which do **not** rotate: a refresh returns no new refresh token, and the token stays valid
//! until it is revoked or unused for six months
//! (<https://developers.google.com/identity/protocols/oauth2#expiration>,
//! [`crate::RefreshTokenSemantics::of`]). So the proxy serves such a login
//! without custody (no holder record, no journal, no retirement of other
//! copies, unlike [`crate::held`]) and refreshes only its short-lived access
//! token, itself:
//!
//! - [`GoogleLogin::of`] recognises the served shapes (agy's `auth_method`
//!   `consumer` with a refresh token; Gemini CLI's `oauth_creds.json` with a
//!   refresh token) and tells an agy login the proxy cannot serve (`gcp`)
//!   from one that is not a Google login at all;
//! - [`GoogleLogins`] keeps each login's current access token **in memory**
//!   (keyed by the account and the SHA-256 of the stored refresh token, so a
//!   re-imported login starts afresh), refreshes it with one refresh in
//!   flight per login when it is about to expire or after an upstream `401`,
//!   and remembers a rejection until the stored login changes. Nothing is
//!   written back: the key file's refresh token stays valid, and leaving the
//!   file alone keeps the account's vault object stable for sync.
//!
//! The refresh grant is the agents' own, observed from agy 1.4.5 against a
//! simulated token endpoint and read from Gemini CLI's client library
//! (`OAuth2Client.refreshTokenNoCache`): `POST
//! https://oauth2.googleapis.com/token`, form-encoded
//! `grant_type=refresh_token`, `refresh_token`, `client_id` and
//! `client_secret` of the agent's installed-app OAuth client. Neither agent
//! stores that client with its login, and Agent Harbor never hard-codes a
//! secret (it would be a committed credential): the client is **recorded
//! alongside the login** in the account payload (`google_oauth_client`,
//! written by `ah credentials add` / `import` of the login on any store, so it
//! travels with the login when `push` seals it, and by `pull` on the proxy
//! store for a pulled login that has none (decision Q51),
//! extracting it from the installed agent —
//! `ah_agents::antigravity::agy_google_oauth_client`,
//! `ah_agents::gemini::gemini_google_oauth_client`), and this module reads it
//! from there ([`GoogleOauthClient::of_payload`]). When no
//! client is recorded the login cannot be refreshed and the proxy answers
//! [`NEEDS_LOGIN`] with the reason `oauth_client_unavailable`. The refresher
//! tries each recorded secret candidate and caches the one the provider
//! accepts, so a release that embeds more than one consumer secret still
//! works. It goes through the proxy's
//! [`RefreshEndpoints`], so `serve-remote --route oauth2.googleapis.com=URL`
//! points it at a simulated provider like the held logins' endpoints.
//!
//! No function here logs, formats or returns a token: [`GoogleLogin`] and
//! [`GoogleAccess`] redact theirs in `Debug`, and failure messages name the
//! account only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::held::{ExchangeError, RefreshEndpoints, TRANSIENT_RETRY_INTERVAL, sha256_hex};
use crate::types::AgentSoftware;

/// Google's OAuth token endpoint, where agy and Gemini CLI refresh their
/// logins.
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// The host of [`GOOGLE_TOKEN_URL`]: intercepted by the remote proxy as an
/// auth host, so a device agent's own refresh never reaches Google.
pub const GOOGLE_TOKEN_HOST: &str = "oauth2.googleapis.com";

/// The `auth_method` of an agy Google-account login, the one shape served.
pub const AGY_CONSUMER_AUTH_METHOD: &str = "consumer";

/// The public OAuth client id agy refreshes a `consumer` login with, the
/// default when the recorded client names none. It is a client *id*, not a
/// secret (Google does not treat an installed app's client as confidential,
/// <https://developers.google.com/identity/protocols/oauth2/native-app>),
/// and it is documented in `specs/3rd-Party-Agents/AntiGravity.md`; the
/// matching client *secret* is never hard-coded (see the module
/// documentation). A refresh token is bound to the client it was issued to,
/// so the proxy presents this id (or the recorded one) with a recorded
/// secret.
pub const AGY_CONSUMER_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";

/// The public OAuth client id Gemini CLI signs in and refreshes with
/// (`OAUTH_CLIENT_ID` of `packages/core/src/code_assist/oauth2.ts` in
/// <https://github.com/google-gemini/gemini-cli>), the default when the
/// recorded client names none. Like [`AGY_CONSUMER_CLIENT_ID`] it is an
/// identifier, not a secret; the matching secret is never hard-coded.
pub const GEMINI_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";

/// The key under which `ah credentials import gemini` / `add gemini` store
/// Gemini CLI's `oauth_creds.json` in the account payload (the file's name,
/// beside `google_accounts.json` and `settings.json`).
pub const GEMINI_OAUTH_CREDS_KEY: &str = "oauth_creds.json";

/// The scopes Gemini CLI asks for at sign-in (`OAUTH_SCOPE` of its
/// `oauth2.ts`), space-separated: the proxy answers them for the
/// placeholder's token-info lookup and writes them into the placeholder.
pub const GEMINI_OAUTH_SCOPES: &str = concat!(
    "https://www.googleapis.com/auth/cloud-platform ",
    "https://www.googleapis.com/auth/userinfo.email ",
    "https://www.googleapis.com/auth/userinfo.profile"
);

/// The account-payload key under which a Google login records its OAuth
/// client (`{"client_id": "...", "client_secret": "..."}`, the secret a
/// string or an array of candidates). Written by `ah credentials add` /
/// `import` of an agy or Gemini CLI login on any store (and by `pull` on the
/// proxy store when a pulled login has none); read by
/// [`GoogleOauthClient::of_payload`].
pub const OAUTH_CLIENT_KEY: &str = "google_oauth_client";

/// The reason of a [`NEEDS_LOGIN`] when the agent's OAuth client (its
/// secret) is not recorded with the login and could not be sourced, so the
/// proxy cannot refresh the Google access token.
pub const OAUTH_CLIENT_UNAVAILABLE: &str = "oauth_client_unavailable";

/// The default OAuth client id of `agent`'s Google login.
pub fn default_client_id(agent: AgentSoftware) -> &'static str {
    match agent {
        AgentSoftware::Gemini => GEMINI_CLIENT_ID,
        _ => AGY_CONSUMER_CLIENT_ID,
    }
}

/// The OAuth client a Google login records, from the account payload. The
/// secret is never hard-coded; it comes from the installed agent at custody
/// time (`ah_agents::antigravity::agy_google_oauth_client`,
/// `ah_agents::gemini::gemini_google_oauth_client`). `Debug` redacts the
/// secret.
#[derive(Clone, PartialEq, Eq)]
pub struct GoogleOauthClient {
    /// The OAuth client id ([`default_client_id`] when none is recorded).
    pub client_id: String,
    /// The client-secret candidates to try, in order. More than one because
    /// a release can embed several and the binary scan cannot tell which
    /// pairs with the id; the refresher caches the one the provider accepts.
    pub client_secret_candidates: Vec<String>,
}

impl std::fmt::Debug for GoogleOauthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleOauthClient")
            .field("client_id", &self.client_id)
            .field(
                "client_secret_candidates",
                &self.client_secret_candidates.len(),
            )
            .finish()
    }
}

impl GoogleOauthClient {
    /// Build a client from a recorded id (else `default_client_id`) and
    /// secret(s) (the secret a single string or an array). `None` when no
    /// non-empty secret is given.
    pub fn new(client_id: Option<&str>, default_client_id: &str, secret: &Value) -> Option<Self> {
        let candidates: Vec<String> = match secret {
            Value::String(one) if !one.trim().is_empty() => vec![one.trim().to_string()],
            Value::Array(many) => many
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        if candidates.is_empty() {
            return None;
        }
        Some(Self {
            client_id: client_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(default_client_id)
                .to_string(),
            client_secret_candidates: candidates,
        })
    }

    /// The client recorded in `payload` under [`OAUTH_CLIENT_KEY`], if any,
    /// its id defaulting to `default_client_id`.
    pub fn of_payload(payload: &Value, default_client_id: &str) -> Option<Self> {
        let client = payload.get(OAUTH_CLIENT_KEY)?;
        Self::new(
            client.get("client_id").and_then(Value::as_str),
            default_client_id,
            client.get("client_secret").unwrap_or(&Value::Null),
        )
    }

    /// Record this client under [`OAUTH_CLIENT_KEY`] in `payload` (an object),
    /// as the candidate array. Used by custody.
    pub fn record_into(&self, payload: &mut Value) {
        if let Some(object) = payload.as_object_mut() {
            object.insert(
                OAUTH_CLIENT_KEY.to_string(),
                serde_json::json!({
                    "client_id": self.client_id,
                    "client_secret": self.client_secret_candidates,
                }),
            );
        }
    }
}

/// Error code: Google rejected the refresh (the login was revoked, expired
/// unused or belongs to another client); the operator signs in again and
/// re-imports it on the proxy host. With the reason
/// [`OAUTH_CLIENT_UNAVAILABLE`] no refresh was attempted at all: the login
/// records no OAuth client ([`GoogleFailure::message`] says so).
pub const NEEDS_LOGIN: &str = "remote_proxy_google_login_needs_login";

/// Error code: the refresh could not complete now (the endpoint is
/// unreachable, answered `5xx` or an unparseable answer). Retried later.
pub const REFRESH_UNAVAILABLE: &str = "remote_proxy_google_login_refresh_unavailable";

/// The OAuth scope agy's cloud Remote Agents (`aicode.googleapis.com`) need
/// (agy 1.5.18 asks for it at sign-in; a login from before it was added
/// lacks it, and Google refuses its calls there; RLP-AREQ9).
pub const AGY_AICODE_SCOPE: &str = "https://www.googleapis.com/auth/aicode";

/// Error code: a Google login whose granted scopes, as Google's last refresh
/// answer named them, lack a scope the requested host needs
/// ([`AGY_AICODE_SCOPE`]). Nothing is forwarded: Google would refuse the
/// call, and agy answers that refusal by signing its placeholder login out.
pub const SCOPE_MISSING: &str = "remote_proxy_google_login_scope_missing";

/// The proxy refreshes an access token that expires within this margin. agy
/// itself (a Go `oauth2.TokenSource`) refreshes ten seconds before `expiry`,
/// Gemini CLI (`google-auth-library`'s `eagerRefreshThresholdMillis`) five
/// minutes before `expiry_date`; the margin keeps a long streaming request
/// inside the token's life.
pub const REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);

/// The lifetime assumed for an access token whose answer names none: the
/// lifetime Google documents for its access tokens.
const DEFAULT_ACCESS_LIFETIME: Duration = Duration::from_secs(3600);

/// A non-empty string at `path` of `value`.
fn string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = current.get(key)?;
    }
    current.as_str().map(str::trim).filter(|text| !text.is_empty())
}

/// A Google login the proxy serves (agy's or Gemini CLI's). `Debug` redacts
/// the tokens.
#[derive(Clone)]
pub struct GoogleLogin {
    /// The agent whose login this is ([`AgentSoftware::AntiGravity`] or
    /// [`AgentSoftware::Gemini`]).
    agent: AgentSoftware,
    refresh_token: String,
    stored_access: Option<(String, DateTime<Utc>)>,
    /// The OAuth client recorded with the login (its secret), or `None` when
    /// none was recorded — then the login cannot be refreshed.
    client: Option<GoogleOauthClient>,
}

impl std::fmt::Debug for GoogleLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleLogin")
            .field("agent", &self.agent)
            .field(
                "stored_access_expiry",
                &self.stored_access.as_ref().map(|(_, expiry)| expiry),
            )
            .finish_non_exhaustive()
    }
}

/// A Google login carrying a refresh token whose shape the proxy does not
/// serve: an agy `auth_method` other than `consumer`, or a Gemini CLI
/// credential of another `type` than an OAuth user login (an Application
/// Default Credentials file of a service account or a workload identity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedGoogleLogin {
    /// The login's `auth_method` (agy) or `type` (Gemini CLI); empty when
    /// absent.
    pub auth_method: String,
}

/// The `type` of a Google OAuth user credential in Google's client
/// libraries (`authorized_user`); Gemini CLI's own `oauth_creds.json` has no
/// `type` at all.
const AUTHORIZED_USER_TYPE: &str = "authorized_user";

impl GoogleLogin {
    /// Recognise `payload`, a stored login of `agent`:
    ///
    /// - `None`: not a Google login carrying a refresh token (another agent,
    ///   or an agy or Gemini CLI payload without one, such as a Gemini API
    ///   key); the caller's other rules apply;
    /// - `Some(Err(..))`: a Google login with a refresh token whose shape is
    ///   not served (an agy `gcp` login, which agy 1.4.5 does not refresh but
    ///   signs in again for, so its grant is unknown; a Gemini CLI credential
    ///   of another `type` than an OAuth user login);
    /// - `Some(Ok(..))`: a served login.
    pub fn of(
        agent: AgentSoftware,
        payload: &Value,
    ) -> Option<Result<Self, UnsupportedGoogleLogin>> {
        match agent {
            AgentSoftware::AntiGravity => Self::of_agy(payload),
            AgentSoftware::Gemini => Self::of_gemini(payload),
            _ => None,
        }
    }

    /// [`Self::of`] for an agy `StoredToken`.
    fn of_agy(payload: &Value) -> Option<Result<Self, UnsupportedGoogleLogin>> {
        let refresh_token = string_at(payload, &["token", "refresh_token"])?;
        let auth_method = string_at(payload, &["auth_method"]).unwrap_or_default();
        if auth_method != AGY_CONSUMER_AUTH_METHOD {
            return Some(Err(UnsupportedGoogleLogin {
                auth_method: auth_method.to_string(),
            }));
        }
        let stored_access = string_at(payload, &["token", "access_token"]).and_then(|access| {
            let expiry = string_at(payload, &["token", "expiry"])
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())?
                .with_timezone(&Utc);
            Some((access.to_string(), expiry))
        });
        Some(Ok(Self {
            agent: AgentSoftware::AntiGravity,
            refresh_token: refresh_token.to_string(),
            stored_access,
            client: GoogleOauthClient::of_payload(payload, AGY_CONSUMER_CLIENT_ID),
        }))
    }

    /// [`Self::of`] for a Gemini CLI login: the stored account payload (its
    /// `oauth_creds.json` under [`GEMINI_OAUTH_CREDS_KEY`]) or a bare
    /// `oauth_creds.json`. The access token's expiry is `expiry_date`, in
    /// milliseconds since the epoch. The OAuth client is recorded at the
    /// payload's top level in either case.
    fn of_gemini(payload: &Value) -> Option<Result<Self, UnsupportedGoogleLogin>> {
        let creds = payload
            .get(GEMINI_OAUTH_CREDS_KEY)
            .filter(|creds| creds.is_object())
            .unwrap_or(payload);
        let refresh_token = string_at(creds, &["refresh_token"])?;
        if let Some(kind) = string_at(creds, &["type"]) {
            if kind != AUTHORIZED_USER_TYPE {
                return Some(Err(UnsupportedGoogleLogin {
                    auth_method: kind.to_string(),
                }));
            }
        }
        let stored_access = string_at(creds, &["access_token"]).and_then(|access| {
            let expiry = creds
                .get("expiry_date")
                .and_then(Value::as_i64)
                .and_then(DateTime::<Utc>::from_timestamp_millis)?;
            Some((access.to_string(), expiry))
        });
        Some(Ok(Self {
            agent: AgentSoftware::Gemini,
            refresh_token: refresh_token.to_string(),
            stored_access,
            client: GoogleOauthClient::of_payload(payload, GEMINI_CLIENT_ID),
        }))
    }

    /// The agent whose login this is.
    pub fn agent(&self) -> AgentSoftware {
        self.agent
    }

    /// Whether the login records the OAuth client the proxy needs to refresh
    /// it.
    pub fn has_client(&self) -> bool {
        self.client.is_some()
    }

    /// SHA-256 of the refresh token: the cache key of this login.
    fn refresh_token_sha256(&self) -> String {
        sha256_hex(&self.refresh_token)
    }
}

/// The access token the proxy presents for a Google login, and its
/// generation (incremented by every refresh; an upstream `401` answered to
/// an older generation needs no refresh). `Debug` redacts the token.
#[derive(Clone)]
pub struct GoogleAccess {
    /// The access token.
    pub access_token: String,
    /// The generation it belongs to.
    pub generation: u64,
    /// The scopes Google granted the login, space-separated, as its last
    /// refresh answer named them; `None` until a refresh answered with them
    /// (a stored access token carries none).
    pub granted_scopes: Option<String>,
}

impl GoogleAccess {
    /// Whether the login is known to lack `scope`: a refresh named the
    /// granted scopes and `scope` is not among them. Unknown scopes lack
    /// nothing.
    pub fn lacks_scope(&self, scope: &str) -> bool {
        self.granted_scopes
            .as_deref()
            .is_some_and(|granted| !granted.split_whitespace().any(|g| g == scope))
    }
}

impl std::fmt::Debug for GoogleAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleAccess")
            .field("generation", &self.generation)
            .field("granted_scopes", &self.granted_scopes)
            .finish_non_exhaustive()
    }
}

/// Why a Google login cannot be served now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoogleFailure {
    /// Google rejected the refresh ([`NEEDS_LOGIN`]).
    NeedsLogin {
        /// The provider's error code, or the HTTP status.
        reason: String,
    },
    /// The refresh could not complete now ([`REFRESH_UNAVAILABLE`]).
    RefreshUnavailable {
        /// When the next attempt may be made.
        retry_after: Duration,
        /// What failed (no token).
        reason: String,
    },
}

impl GoogleFailure {
    /// The stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NeedsLogin { .. } => NEEDS_LOGIN,
            Self::RefreshUnavailable { .. } => REFRESH_UNAVAILABLE,
        }
    }

    /// The message for `account`, a Google login of `agent`: the account,
    /// the reason and the fix.
    pub fn message(&self, agent: AgentSoftware, account: &str) -> String {
        let name = agent.cli_arg();
        match self {
            // No refresh was attempted: nothing says the login is bad
            // (decision Q51).
            Self::NeedsLogin { reason } if reason == OAUTH_CLIENT_UNAVAILABLE => format!(
                "the proxy host's {name} account {account:?} has no Google OAuth client recorded \
                 with it ({reason}), so the proxy cannot refresh it; no refresh was attempted. \
                 Install {name} on the proxy host and run `ah credentials pull` there to record \
                 its client, or push the login again from a device whose `ah credentials import \
                 {name}` recorded it"
            ),
            Self::NeedsLogin { reason } => format!(
                "Google rejected the refresh of the proxy host's {name} account {account:?} \
                 ({reason}): the login was revoked, expired unused or belongs to another \
                 client. Sign in with {name} again and re-import the login on the proxy host \
                 (`ah credentials import {name} {account}` or `ah credentials reauth {account}`)"
            ),
            Self::RefreshUnavailable { reason, .. } => format!(
                "the proxy host cannot refresh its {name} account {account:?} now ({reason}); \
                 retry shortly"
            ),
        }
    }
}

/// The message of [`SCOPE_MISSING`] for `account`, a Google login of `agent`
/// that lacks `scope`: the account, the scope, what it blocks and the fix.
pub fn scope_missing_message(agent: AgentSoftware, account: &str, scope: &str) -> String {
    let name = agent.cli_arg();
    format!(
        "the proxy host's {name} account {account:?} was not granted the OAuth scope {scope},          which {name}'s cloud Remote Agents (`{name} --remote-agent`, aicode.googleapis.com)          need; its other requests are served. Sign in with a current {name} again and          re-import the login on the proxy host (`ah credentials import {name} {account}` or          `ah credentials reauth {account}`)"
    )
}

/// The Google-specific failure of an exchange: a rejection is permanent for
/// the presented refresh token; anything else is transient (a Google refresh
/// is idempotent, so retrying after an ambiguous failure is safe and needs
/// no journal).
fn failure_of(error: ExchangeError, retry_after: Duration) -> GoogleFailure {
    match error {
        ExchangeError::Permanent(reason) => GoogleFailure::NeedsLogin {
            reason: if reason.is_empty() {
                "rejected".to_string()
            } else {
                reason
            },
        },
        ExchangeError::Reuse => GoogleFailure::NeedsLogin {
            reason: "refresh_token_reused".to_string(),
        },
        // Claude's trusted-device codes; a rejection here too.
        ExchangeError::TrustedDevice(code) => GoogleFailure::NeedsLogin {
            reason: code.to_string(),
        },
        ExchangeError::BeforeDelivery(reason) | ExchangeError::AfterSend(reason) => {
            GoogleFailure::RefreshUnavailable {
                retry_after,
                reason,
            }
        }
    }
}

#[derive(Default)]
struct SlotState {
    /// The current access token and its expiry.
    access: Option<(String, DateTime<Utc>)>,
    generation: u64,
    /// Whether the stored access token was considered (once per slot).
    seeded: bool,
    /// A transient failure and when the next attempt may be made.
    unavailable_until: Option<(Instant, GoogleFailure)>,
    /// A rejection: answered until the stored login changes (a new slot).
    permanent: Option<GoogleFailure>,
    /// The client-secret candidate the provider accepted, tried first next
    /// time so the proxy does not keep presenting rejected secrets.
    working_secret: Option<String>,
    /// The scopes the last refresh answer named ([`GoogleAccess::granted_scopes`]).
    granted_scopes: Option<String>,
}

#[derive(Default)]
struct Slot {
    /// The single-flight: held for every refresh.
    flight: tokio::sync::Mutex<()>,
    state: Mutex<SlotState>,
}

impl Slot {
    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The in-memory access tokens of the Google logins the proxy serves, with
/// one refresh in flight per login (module documentation).
pub struct GoogleLogins {
    endpoints: RefreshEndpoints,
    retry_interval: Duration,
    slots: Mutex<HashMap<(String, String), Arc<Slot>>>,
}

impl std::fmt::Debug for GoogleLogins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleLogins")
            .field("retry_interval", &self.retry_interval)
            .finish_non_exhaustive()
    }
}

impl GoogleLogins {
    /// A cache refreshing through `endpoints` (their override of
    /// [`GOOGLE_TOKEN_HOST`], if any, applies).
    pub fn new(endpoints: RefreshEndpoints) -> Self {
        Self {
            endpoints,
            retry_interval: TRANSIENT_RETRY_INTERVAL,
            slots: Mutex::default(),
        }
    }

    /// Retry transient failures after `interval` instead of
    /// [`TRANSIENT_RETRY_INTERVAL`] (tests).
    pub fn with_retry_interval(mut self, interval: Duration) -> Self {
        self.retry_interval = interval;
        self
    }

    fn slot(&self, account: &str, login: &GoogleLogin) -> Arc<Slot> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((account.to_string(), login.refresh_token_sha256()))
            .or_default()
            .clone()
    }

    /// The cached access token when it is usable at `now` (not within
    /// [`REFRESH_MARGIN`] of its expiry), else the recorded failure, else
    /// `None` (a refresh is needed). The stored access token is adopted the
    /// first time a login is seen.
    fn usable(
        slot: &Slot,
        login: &GoogleLogin,
        now: DateTime<Utc>,
    ) -> Result<Option<GoogleAccess>, GoogleFailure> {
        let mut state = slot.state();
        if let Some(failure) = &state.permanent {
            return Err(failure.clone());
        }
        if !state.seeded {
            state.seeded = true;
            state.access = login.stored_access.clone();
        }
        let margin = chrono::Duration::from_std(REFRESH_MARGIN).unwrap_or_default();
        Ok(
            state.access.as_ref().filter(|(_, expiry)| *expiry - margin > now).map(
                |(access_token, _)| GoogleAccess {
                    access_token: access_token.clone(),
                    generation: state.generation,
                    granted_scopes: state.granted_scopes.clone(),
                },
            ),
        )
    }

    /// The access token to present for `login` of `account` now, refreshed
    /// first when it is about to expire.
    pub async fn current(
        &self,
        account: &str,
        login: &GoogleLogin,
    ) -> Result<GoogleAccess, GoogleFailure> {
        let slot = self.slot(account, login);
        if let Some(access) = Self::usable(&slot, login, Utc::now())? {
            return Ok(access);
        }
        let _flight = slot.flight.lock().await;
        // Another request may have refreshed while this one waited.
        if let Some(access) = Self::usable(&slot, login, Utc::now())? {
            return Ok(access);
        }
        self.refresh_locked(account, login, &slot).await
    }

    /// An upstream `401` answered a request that carried `generation`:
    /// refresh, unless a refresh already replaced that token or the login is
    /// in a failure state. The `401` itself is passed to the agent by the
    /// caller, which never replays the request.
    pub async fn upstream_rejected(&self, account: &str, login: &GoogleLogin, generation: u64) {
        let slot = self.slot(account, login);
        let _flight = slot.flight.lock().await;
        {
            let state = slot.state();
            if state.generation != generation || state.permanent.is_some() {
                return;
            }
        }
        if let Err(failure) = self.refresh_locked(account, login, &slot).await {
            tracing::info!(
                account,
                code = failure.code(),
                "the Google login could not be refreshed after an upstream 401"
            );
        }
    }

    /// One refresh, with the slot's flight held by the caller. A transient
    /// failure is answered without another attempt until the retry interval
    /// has passed.
    async fn refresh_locked(
        &self,
        account: &str,
        login: &GoogleLogin,
        slot: &Slot,
    ) -> Result<GoogleAccess, GoogleFailure> {
        if let Some((until, failure)) = &slot.state().unavailable_until {
            let now = Instant::now();
            if now < *until {
                let mut failure = failure.clone();
                if let GoogleFailure::RefreshUnavailable { retry_after, .. } = &mut failure {
                    *retry_after = *until - now;
                }
                return Err(failure);
            }
        }
        // The login must record its OAuth client (its secret); the secret is
        // never hard-coded (module documentation). This is not remembered as
        // a rejection: nothing was asked of Google, and recording the client
        // (`ah credentials pull` on the proxy host) leaves the refresh token,
        // and so this slot, unchanged (decision Q51).
        let Some(client) = &login.client else {
            return Err(GoogleFailure::NeedsLogin {
                reason: OAUTH_CLIENT_UNAVAILABLE.to_string(),
            });
        };
        // Try the secret that worked last, then the rest, so a wrong
        // candidate is presented at most once per account.
        let working = slot.state().working_secret.clone();
        let mut candidates: Vec<&str> = Vec::new();
        if let Some(working) = working.as_deref() {
            if client.client_secret_candidates.iter().any(|s| s == working) {
                candidates.push(working);
            }
        }
        for secret in &client.client_secret_candidates {
            if Some(secret.as_str()) != working.as_deref() {
                candidates.push(secret);
            }
        }
        let started = Instant::now();
        let mut answer = Err(ExchangeError::BeforeDelivery(
            "no client secret candidate".into(),
        ));
        let mut accepted_secret = None;
        for secret in candidates {
            answer = self
                .endpoints
                .send_form_grant(
                    GOOGLE_TOKEN_URL,
                    &[
                        ("grant_type", "refresh_token"),
                        ("refresh_token", login.refresh_token.as_str()),
                        ("client_id", client.client_id.as_str()),
                        ("client_secret", secret),
                    ],
                )
                .await;
            // A wrong client secret is `invalid_client` (classified permanent);
            // try the next candidate. A `2xx`, or any other failure (the token
            // was processed, or the endpoint is down), stops here.
            let wrong_client = matches!(&answer, Err(ExchangeError::Permanent(reason)) if reason.contains("invalid_client"));
            if !wrong_client {
                accepted_secret = answer.is_ok().then(|| secret.to_string());
                break;
            }
        }
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut state = slot.state();
        state.working_secret = accepted_secret.or(state.working_secret.take());
        match answer {
            Ok(response) => {
                // `parse` accepts only an answer with an access token.
                let Some(access_token) = response.access_token else {
                    return Err(GoogleFailure::RefreshUnavailable {
                        retry_after: self.retry_interval,
                        reason: "the token answer carries no access token".to_string(),
                    });
                };
                if response.refresh_token.is_some() {
                    // Google sends none for a refresh grant; the stored one
                    // stays the login's either way (module documentation).
                    tracing::debug!(
                        account,
                        "Google answered a refresh with a refresh token; it is ignored"
                    );
                }
                let lifetime =
                    response.expires_in.map(Duration::from_secs).unwrap_or(DEFAULT_ACCESS_LIFETIME);
                let expiry = Utc::now() + chrono::Duration::from_std(lifetime).unwrap_or_default();
                state.access = Some((access_token.clone(), expiry));
                state.generation += 1;
                state.unavailable_until = None;
                // Google names the granted scopes in a refresh answer
                // (<https://developers.google.com/identity/protocols/oauth2/native-app#offline>);
                // an answer without them keeps what is known.
                if let Some(scope) = response.scope.filter(|scope| !scope.trim().is_empty()) {
                    state.granted_scopes = Some(scope);
                }
                let access = GoogleAccess {
                    access_token,
                    generation: state.generation,
                    granted_scopes: state.granted_scopes.clone(),
                };
                tracing::info!(
                    account,
                    outcome = "refreshed",
                    duration_ms = elapsed_ms,
                    "Google login refresh"
                );
                if login.agent() == AgentSoftware::AntiGravity
                    && access.lacks_scope(AGY_AICODE_SCOPE)
                {
                    tracing::warn!(
                        account,
                        code = SCOPE_MISSING,
                        scope = AGY_AICODE_SCOPE,
                        "{}",
                        scope_missing_message(login.agent(), account, AGY_AICODE_SCOPE)
                    );
                }
                Ok(access)
            }
            Err(error) => {
                let failure = failure_of(error, self.retry_interval);
                tracing::warn!(
                    account,
                    outcome = "failed",
                    code = failure.code(),
                    duration_ms = elapsed_ms,
                    "Google login refresh"
                );
                match &failure {
                    GoogleFailure::NeedsLogin { .. } => {
                        state.permanent = Some(failure.clone());
                        state.access = None;
                    }
                    GoogleFailure::RefreshUnavailable { .. } => {
                        state.unavailable_until =
                            Some((Instant::now() + self.retry_interval, failure.clone()));
                    }
                }
                Err(failure)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: the shape rules over real payloads. The refresh against a
    //! simulated token endpoint is `llm-api-proxy`'s
    //! `tests/remote_google_login.rs`.

    use super::*;
    use serde_json::json;

    /// A fake client secret: deliberately not Google's installed-app secret
    /// shape, so no real-looking secret is ever committed.
    const FAKE_SECRET: &str = "fake-agy-oauth-client-secret";

    fn agy_login(auth_method: &str, expiry: &str) -> Value {
        json!({
            "auth_method": auth_method,
            "token": {
                "access_token": "fake-access",
                "token_type": "Bearer",
                "refresh_token": "fake-refresh",
                "expiry": expiry,
            },
            "google_oauth_client": { "client_secret": FAKE_SECRET },
        })
    }

    #[test]
    fn only_agy_consumer_logins_with_a_refresh_token_are_served() {
        let consumer = agy_login("consumer", "2026-10-22T18:40:51.548685262+03:00");
        let login = GoogleLogin::of(AgentSoftware::AntiGravity, &consumer)
            .expect("a Google login")
            .expect("served");
        let (_, expiry) = login.stored_access.clone().expect("stored access");
        assert_eq!(expiry.to_rfc3339(), "2026-10-22T15:40:51.548685262+00:00");
        assert!(
            !format!("{login:?}").contains("fake-"),
            "Debug redacts tokens"
        );

        assert_eq!(
            GoogleLogin::of(
                AgentSoftware::AntiGravity,
                &agy_login("gcp", "2099-01-01T00:00:00Z")
            )
            .expect("a Google login")
            .expect_err("gcp is not served"),
            UnsupportedGoogleLogin {
                auth_method: "gcp".into()
            }
        );
        // Not a Google login carrying a refresh token: other rules apply.
        // (An agy `StoredToken` has no top-level refresh token, so it is no
        // Gemini CLI login either.)
        assert!(GoogleLogin::of(AgentSoftware::Gemini, &consumer).is_none());
        assert!(GoogleLogin::of(AgentSoftware::Codex, &consumer).is_none());
        let mut without_refresh = consumer.clone();
        without_refresh["token"]["refresh_token"] = json!("  ");
        assert!(GoogleLogin::of(AgentSoftware::AntiGravity, &without_refresh).is_none());

        // An unparseable or absent expiry means the stored access token is
        // not used (a refresh comes first).
        let mut no_expiry = consumer;
        no_expiry["token"]["expiry"] = json!("soon");
        let login = GoogleLogin::of(AgentSoftware::AntiGravity, &no_expiry)
            .expect("a Google login")
            .expect("served");
        assert!(login.stored_access.is_none());
    }

    /// The OAuth client is read from the payload (its secret never
    /// hard-coded); a login without one is served but has no client, and the
    /// client id defaults to the public id when the payload names none.
    #[test]
    fn the_oauth_client_comes_from_the_payload() {
        let with_client = agy_login("consumer", "2099-01-01T00:00:00Z");
        let login = GoogleLogin::of(AgentSoftware::AntiGravity, &with_client)
            .expect("login")
            .expect("served");
        assert!(login.has_client());
        let client = login.client.clone().expect("client");
        assert_eq!(client.client_id, AGY_CONSUMER_CLIENT_ID);
        assert_eq!(
            client.client_secret_candidates,
            vec![FAKE_SECRET.to_string()]
        );
        assert!(
            !format!("{client:?}").contains(FAKE_SECRET),
            "Debug redacts the secret"
        );

        // No `google_oauth_client`: served, but no client to refresh with.
        let mut without = with_client.clone();
        without.as_object_mut().unwrap().remove("google_oauth_client");
        let login = GoogleLogin::of(AgentSoftware::AntiGravity, &without)
            .expect("login")
            .expect("served");
        assert!(!login.has_client());

        // A recorded id and an array of candidate secrets.
        let mut many = with_client;
        many["google_oauth_client"] = json!({
            "client_id": "custom-id",
            "client_secret": ["a-secret", "", "b-secret"],
        });
        let client = GoogleOauthClient::of_payload(&many, AGY_CONSUMER_CLIENT_ID).expect("client");
        assert_eq!(client.client_id, "custom-id");
        assert_eq!(
            client.client_secret_candidates,
            vec!["a-secret".to_string(), "b-secret".to_string()]
        );

        // record_into round-trips.
        let mut payload = json!({ "auth_method": "consumer" });
        client.record_into(&mut payload);
        assert_eq!(
            GoogleOauthClient::of_payload(&payload, AGY_CONSUMER_CLIENT_ID),
            Some(client)
        );

        assert!(GoogleOauthClient::new(None, AGY_CONSUMER_CLIENT_ID, &json!("")).is_none());
        assert!(GoogleOauthClient::new(None, AGY_CONSUMER_CLIENT_ID, &json!([])).is_none());
    }

    /// Decision Q48: a Gemini CLI login, stored as `ah credentials import
    /// gemini` stores it (its `oauth_creds.json` under that key) or as a
    /// bare `oauth_creds.json`, is a served Google login with Gemini CLI's
    /// client id; its `expiry_date` is in milliseconds. A Gemini API key, or
    /// a credential file of another `type`, is not.
    #[test]
    fn gemini_cli_logins_are_served_google_logins() {
        let expiry_ms = 1_792_660_851_548_i64;
        let creds = json!({
            "access_token": "fake-gemini-access",
            "refresh_token": "fake-gemini-refresh",
            "scope": GEMINI_OAUTH_SCOPES,
            "token_type": "Bearer",
            "expiry_date": expiry_ms,
        });
        let stored = json!({
            "oauth_creds.json": creds,
            "google_accounts.json": { "active": null, "old": [] },
            "google_oauth_client": { "client_secret": FAKE_SECRET },
        });
        for payload in [&stored, &creds] {
            let login = GoogleLogin::of(AgentSoftware::Gemini, payload)
                .expect("a Google login")
                .expect("served");
            assert_eq!(login.agent(), AgentSoftware::Gemini);
            let (access, expiry) = login.stored_access.clone().expect("stored access");
            assert_eq!(access, "fake-gemini-access");
            assert_eq!(expiry.timestamp_millis(), expiry_ms);
            assert!(
                !format!("{login:?}").contains("fake-"),
                "Debug redacts tokens"
            );
        }
        let client = GoogleLogin::of(AgentSoftware::Gemini, &stored)
            .expect("login")
            .expect("served")
            .client
            .expect("the recorded client");
        assert_eq!(client.client_id, GEMINI_CLIENT_ID);
        assert_eq!(
            client.client_secret_candidates,
            vec![FAKE_SECRET.to_string()]
        );
        assert!(
            !GoogleLogin::of(AgentSoftware::Gemini, &creds)
                .expect("login")
                .expect("served")
                .has_client(),
            "a bare oauth_creds.json records no client"
        );

        // An `authorized_user` file is the same login; another type is not
        // served.
        let mut authorized = creds.clone();
        authorized["type"] = json!("authorized_user");
        assert!(matches!(
            GoogleLogin::of(AgentSoftware::Gemini, &authorized),
            Some(Ok(_))
        ));
        let mut service = creds.clone();
        service["type"] = json!("external_account");
        assert_eq!(
            GoogleLogin::of(AgentSoftware::Gemini, &service)
                .expect("a Google credential")
                .expect_err("not served"),
            UnsupportedGoogleLogin {
                auth_method: "external_account".into()
            }
        );
        // A Gemini API key, and a login without a refresh token.
        assert!(
            GoogleLogin::of(
                AgentSoftware::Gemini,
                &json!({ "GEMINI_API_KEY": "fake-key" })
            )
            .is_none()
        );
        let mut without_refresh = stored;
        without_refresh["oauth_creds.json"]["refresh_token"] = json!("");
        assert!(GoogleLogin::of(AgentSoftware::Gemini, &without_refresh).is_none());
        // An unparseable expiry: the stored access token is not used.
        let mut no_expiry = creds;
        no_expiry["expiry_date"] = json!("soon");
        assert!(
            GoogleLogin::of(AgentSoftware::Gemini, &no_expiry)
                .expect("login")
                .expect("served")
                .stored_access
                .is_none()
        );
        assert_eq!(default_client_id(AgentSoftware::Gemini), GEMINI_CLIENT_ID);
        assert_eq!(
            default_client_id(AgentSoftware::AntiGravity),
            AGY_CONSUMER_CLIENT_ID
        );
    }

    #[test]
    fn the_stored_access_token_is_used_until_the_refresh_margin() {
        let now = Utc::now();
        let slot = Slot::default();
        let fresh_expiry = (now + chrono::Duration::minutes(30)).to_rfc3339();
        let login = GoogleLogin::of(
            AgentSoftware::AntiGravity,
            &agy_login("consumer", &fresh_expiry),
        )
        .expect("login")
        .expect("served");
        let access = GoogleLogins::usable(&slot, &login, now).expect("ok").expect("usable");
        assert_eq!(access.access_token, "fake-access");
        assert_eq!(access.generation, 0);
        assert!(
            GoogleLogins::usable(&slot, &login, now + chrono::Duration::minutes(26))
                .expect("ok")
                .is_none(),
            "inside the five-minute margin a refresh is due"
        );
        slot.state().permanent = Some(GoogleFailure::NeedsLogin {
            reason: "invalid_grant".into(),
        });
        assert_eq!(
            GoogleLogins::usable(&slot, &login, now).expect_err("failure").code(),
            NEEDS_LOGIN
        );
    }

    /// RLP-AREQ9: the scopes a refresh answer named are carried with the
    /// access token, and only a known list without `auth/aicode` lacks it.
    #[test]
    fn granted_scopes_tell_a_missing_aicode_scope() {
        let now = Utc::now();
        let slot = Slot::default();
        let fresh_expiry = (now + chrono::Duration::minutes(30)).to_rfc3339();
        let login = GoogleLogin::of(
            AgentSoftware::AntiGravity,
            &agy_login("consumer", &fresh_expiry),
        )
        .expect("login")
        .expect("served");
        let access = GoogleLogins::usable(&slot, &login, now).expect("ok").expect("usable");
        assert_eq!(
            access.granted_scopes, None,
            "a stored token names no scopes"
        );
        assert!(
            !access.lacks_scope(AGY_AICODE_SCOPE),
            "unknown scopes lack nothing"
        );
        slot.state().granted_scopes =
            Some("https://www.googleapis.com/auth/cloud-platform openid".into());
        let access = GoogleLogins::usable(&slot, &login, now).expect("ok").expect("usable");
        assert!(access.lacks_scope(AGY_AICODE_SCOPE));
        slot.state().granted_scopes = Some(format!("openid  {AGY_AICODE_SCOPE}"));
        let access = GoogleLogins::usable(&slot, &login, now).expect("ok").expect("usable");
        assert!(!access.lacks_scope(AGY_AICODE_SCOPE));
        // A prefix of the scope is not the scope.
        slot.state().granted_scopes = Some(format!("{AGY_AICODE_SCOPE}.readonly"));
        let access = GoogleLogins::usable(&slot, &login, now).expect("ok").expect("usable");
        assert!(access.lacks_scope(AGY_AICODE_SCOPE));
        let message =
            scope_missing_message(AgentSoftware::AntiGravity, "agy-work", AGY_AICODE_SCOPE);
        assert!(
            message.contains(AGY_AICODE_SCOPE)
                && message.contains("ah credentials import agy agy-work")
                && message.contains("aicode.googleapis.com"),
            "{message}"
        );
    }

    #[test]
    fn exchange_failures_map_to_the_google_codes_without_tokens() {
        let permanent = failure_of(
            ExchangeError::Permanent("invalid_grant".into()),
            Duration::from_secs(30),
        );
        assert_eq!(permanent.code(), NEEDS_LOGIN);
        assert!(
            permanent
                .message(AgentSoftware::AntiGravity, "agy-work")
                .contains("ah credentials import agy agy-work")
        );
        assert!(
            permanent
                .message(AgentSoftware::Gemini, "gemini-work")
                .contains("ah credentials import gemini gemini-work")
        );
        let transient = failure_of(
            ExchangeError::AfterSend("token endpoint answered 503".into()),
            Duration::from_secs(30),
        );
        assert_eq!(transient.code(), REFRESH_UNAVAILABLE);
        assert_eq!(
            failure_of(ExchangeError::Reuse, Duration::from_secs(1)).code(),
            NEEDS_LOGIN
        );
    }

    /// Decision Q51, regression: a login with no recorded OAuth client (an
    /// agy login pushed from a device that did not record it) answered
    /// "Google rejected the refresh … the login was revoked", although no
    /// refresh was attempted. The code stays `NEEDS_LOGIN` with the reason
    /// `oauth_client_unavailable`, and the message says what is missing.
    #[tokio::test]
    async fn a_login_without_an_oauth_client_is_not_reported_as_a_google_rejection() {
        let expired = (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        let mut payload = agy_login("consumer", &expired);
        payload.as_object_mut().expect("object").remove(OAUTH_CLIENT_KEY);
        let login = GoogleLogin::of(AgentSoftware::AntiGravity, &payload)
            .expect("login")
            .expect("served");
        assert!(!login.has_client());
        // No endpoint is ever reached: the failure comes before any grant.
        let logins = GoogleLogins::new(RefreshEndpoints::new(None).expect("endpoints"));
        let failure = logins.current("agy-work", &login).await.expect_err("no client");
        assert_eq!(failure.code(), NEEDS_LOGIN);
        assert_eq!(
            failure,
            GoogleFailure::NeedsLogin {
                reason: OAUTH_CLIENT_UNAVAILABLE.to_string()
            }
        );
        let message = failure.message(AgentSoftware::AntiGravity, "agy-work");
        assert!(
            message.contains("has no Google OAuth client recorded")
                && message.contains("no refresh was attempted")
                && message.contains(OAUTH_CLIENT_UNAVAILABLE),
            "{message}"
        );
        assert!(
            !message.contains("Google rejected") && !message.contains("revoked"),
            "{message}"
        );
        assert!(!message.contains("fake-refresh"), "no token in a message");
        // Not remembered as a rejection: once the client is recorded (same
        // refresh token, so the same slot) the login is refreshed.
        assert!(
            logins.slot("agy-work", &login).state().permanent.is_none(),
            "a missing client is not a remembered rejection"
        );

        // A real rejection keeps its own message.
        let rejected = GoogleFailure::NeedsLogin {
            reason: "invalid_grant".into(),
        }
        .message(AgentSoftware::AntiGravity, "agy-work");
        assert!(
            rejected.contains("Google rejected the refresh"),
            "{rejected}"
        );
        assert!(!rejected.contains("no refresh was attempted"), "{rejected}");
    }
}
