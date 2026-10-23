// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Google OAuth logins the remote LLM proxy serves: agy's Google-account
//! login (`specs/Remote-LLM-Proxy-Google-Logins.md` § Google OAuth logins (agy), decision
//! Q32).
//!
//! agy keeps its login as a `StoredToken` (a Go `oauth2.Token` wrapped with
//! an `auth_method`; `specs/3rd-Party-Agents/AntiGravity.md` § Credentials).
//! Its refresh token is a Google OAuth refresh token, which does **not**
//! rotate: a refresh returns no new refresh token, and the token stays valid
//! until it is revoked or unused for six months
//! (<https://developers.google.com/identity/protocols/oauth2#expiration>,
//! [`crate::RefreshTokenSemantics::of`]). So the proxy serves such a login
//! without custody (no holder record, no journal, no retirement of other
//! copies, unlike [`crate::held`]) and refreshes only its short-lived access
//! token, itself:
//!
//! - [`GoogleLogin::of`] recognises the served shape (`auth_method`
//!   `consumer`, a refresh token) and tells an agy login the proxy cannot
//!   serve (`gcp`) from one that is not a Google login at all;
//! - [`GoogleLogins`] keeps each login's current access token **in memory**
//!   (keyed by the account and the SHA-256 of the stored refresh token, so a
//!   re-imported login starts afresh), refreshes it with one refresh in
//!   flight per login when it is about to expire or after an upstream `401`,
//!   and remembers a rejection until the stored login changes. Nothing is
//!   written back: the key file's refresh token stays valid, and leaving the
//!   file alone keeps the account's vault object stable for sync.
//!
//! The refresh grant is agy's own, observed from agy 1.4.5 against a
//! simulated token endpoint: `POST https://oauth2.googleapis.com/token`,
//! form-encoded `grant_type=refresh_token`, `refresh_token`, `client_id` and
//! `client_secret` of agy's Google-account OAuth client. agy does not store
//! that client, and Agent Harbor never hard-codes the secret (it would be a
//! committed credential): the client is **recorded alongside the login** in
//! the account payload (`google_oauth_client`, written by `ah credentials
//! add` / `import` of an agy login on a proxy store, extracting it from the
//! installed agy binary — `ah_agents::antigravity::agy_oauth_client`), and
//! this module reads it from there ([`AgyOauthClient::of_payload`]). When no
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

/// Google's OAuth token endpoint, where agy refreshes its login.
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

/// The account-payload key under which an agy login records its OAuth client
/// (`{"client_id": "...", "client_secret": "..."}`, the secret a string or an
/// array of candidates). Written by `ah credentials add` / `import` of an agy
/// login on a proxy store; read by [`AgyOauthClient::of_payload`].
pub const OAUTH_CLIENT_KEY: &str = "google_oauth_client";

/// The reason of a [`NEEDS_LOGIN`] when the agy OAuth client (its secret) is
/// not recorded with the login and could not be sourced, so the proxy cannot
/// refresh the Google access token.
pub const OAUTH_CLIENT_UNAVAILABLE: &str = "oauth_client_unavailable";

/// The OAuth client an agy login records, from the account payload. The
/// secret is never hard-coded; it comes from the agy binary at custody time
/// (`ah_agents::antigravity::agy_oauth_client`). `Debug` redacts the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct AgyOauthClient {
    /// The OAuth client id (defaults to [`AGY_CONSUMER_CLIENT_ID`]).
    pub client_id: String,
    /// The client-secret candidates to try, in order. More than one because
    /// a release can embed several and the binary scan cannot tell which
    /// pairs with the id; the refresher caches the one the provider accepts.
    pub client_secret_candidates: Vec<String>,
}

impl std::fmt::Debug for AgyOauthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgyOauthClient")
            .field("client_id", &self.client_id)
            .field(
                "client_secret_candidates",
                &self.client_secret_candidates.len(),
            )
            .finish()
    }
}

impl AgyOauthClient {
    /// Build a client from a recorded id and secret(s) (the secret a single
    /// string or an array). `None` when no non-empty secret is given.
    pub fn new(client_id: Option<&str>, secret: &Value) -> Option<Self> {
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
                .unwrap_or(AGY_CONSUMER_CLIENT_ID)
                .to_string(),
            client_secret_candidates: candidates,
        })
    }

    /// The client recorded in `payload` under [`OAUTH_CLIENT_KEY`], if any.
    pub fn of_payload(payload: &Value) -> Option<Self> {
        let client = payload.get(OAUTH_CLIENT_KEY)?;
        Self::new(
            client.get("client_id").and_then(Value::as_str),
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
/// re-imports it on the proxy host.
pub const NEEDS_LOGIN: &str = "remote_proxy_google_login_needs_login";

/// Error code: the refresh could not complete now (the endpoint is
/// unreachable, answered `5xx` or an unparseable answer). Retried later.
pub const REFRESH_UNAVAILABLE: &str = "remote_proxy_google_login_refresh_unavailable";

/// The proxy refreshes an access token that expires within this margin. agy
/// itself (a Go `oauth2.TokenSource`) refreshes ten seconds before `expiry`;
/// the wider margin keeps a long streaming request inside the token's life.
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

/// An agy Google login the proxy serves. `Debug` redacts the tokens.
#[derive(Clone)]
pub struct GoogleLogin {
    refresh_token: String,
    stored_access: Option<(String, DateTime<Utc>)>,
    /// The OAuth client recorded with the login (its secret), or `None` when
    /// none was recorded — then the login cannot be refreshed.
    client: Option<AgyOauthClient>,
}

impl std::fmt::Debug for GoogleLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleLogin")
            .field(
                "stored_access_expiry",
                &self.stored_access.as_ref().map(|(_, expiry)| expiry),
            )
            .finish_non_exhaustive()
    }
}

/// An agy login carrying a refresh token whose shape the proxy does not
/// serve (an `auth_method` other than `consumer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedGoogleLogin {
    /// The login's `auth_method` (empty when absent).
    pub auth_method: String,
}

impl GoogleLogin {
    /// Recognise `payload`, a stored login of `agent`:
    ///
    /// - `None`: not a Google login carrying a refresh token (another agent,
    ///   or an agy payload without one); the caller's other rules apply;
    /// - `Some(Err(..))`: an agy login with a refresh token whose
    ///   `auth_method` is not `consumer` (a `gcp` login, which agy 1.4.5
    ///   does not refresh but signs in again for, so its grant is unknown);
    /// - `Some(Ok(..))`: a served login.
    pub fn of(
        agent: AgentSoftware,
        payload: &Value,
    ) -> Option<Result<Self, UnsupportedGoogleLogin>> {
        if agent != AgentSoftware::AntiGravity {
            return None;
        }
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
            refresh_token: refresh_token.to_string(),
            stored_access,
            client: AgyOauthClient::of_payload(payload),
        }))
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
}

impl std::fmt::Debug for GoogleAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleAccess")
            .field("generation", &self.generation)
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

    /// The message for `account`: the account, the reason and the fix.
    pub fn message(&self, account: &str) -> String {
        match self {
            Self::NeedsLogin { reason } => format!(
                "Google rejected the refresh of the proxy host's agy account {account:?} \
                 ({reason}): the login was revoked, expired unused or belongs to another \
                 client. Sign in with agy again and re-import the login on the proxy host \
                 (`ah credentials import agy {account}` or `ah credentials reauth {account}`)"
            ),
            Self::RefreshUnavailable { reason, .. } => format!(
                "the proxy host cannot refresh its agy account {account:?} now ({reason}); \
                 retry shortly"
            ),
        }
    }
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
        // never hard-coded (module documentation).
        let Some(client) = &login.client else {
            let failure = GoogleFailure::NeedsLogin {
                reason: OAUTH_CLIENT_UNAVAILABLE.to_string(),
            };
            slot.state().permanent = Some(failure.clone());
            return Err(failure);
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
                tracing::info!(
                    account,
                    outcome = "refreshed",
                    duration_ms = elapsed_ms,
                    "Google login refresh"
                );
                Ok(GoogleAccess {
                    access_token,
                    generation: state.generation,
                })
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
        let client = AgyOauthClient::of_payload(&many).expect("client");
        assert_eq!(client.client_id, "custom-id");
        assert_eq!(
            client.client_secret_candidates,
            vec!["a-secret".to_string(), "b-secret".to_string()]
        );

        // record_into round-trips.
        let mut payload = json!({ "auth_method": "consumer" });
        client.record_into(&mut payload);
        assert_eq!(AgyOauthClient::of_payload(&payload), Some(client));

        assert!(AgyOauthClient::new(None, &json!("")).is_none());
        assert!(AgyOauthClient::new(None, &json!([])).is_none());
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

    #[test]
    fn exchange_failures_map_to_the_google_codes_without_tokens() {
        let permanent = failure_of(
            ExchangeError::Permanent("invalid_grant".into()),
            Duration::from_secs(30),
        );
        assert_eq!(permanent.code(), NEEDS_LOGIN);
        assert!(permanent.message("agy-work").contains("ah credentials import agy agy-work"));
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
}
