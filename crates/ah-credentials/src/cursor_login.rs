// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor accounts the remote LLM proxy serves
//! (`specs/Remote-LLM-Proxy-Cursor.md`, decisions Q45 and Q46).
//!
//! `cursor-agent` (2026.10.14, read from its bundle; see
//! `specs/3rd-Party-Agents/Cursor-CLI.md` § Credentials) authenticates every
//! request to `api2.cursor.sh` with an **access token**, a JWT whose `exp` it
//! reads. It gets one of two ways:
//!
//! - from an **API key**: `POST /auth/exchange_user_api_key` with the key as
//!   `Authorization: Bearer` and the body `{}` answers `{"accessToken",
//!   "refreshToken"}`. The CLI exchanges again whenever its access token is
//!   within 300 seconds of its `exp` (or is not a JWT). That exchange is its
//!   only "refresh";
//! - from a **login** (`cursor-agent login`, or the Cursor GUI's
//!   `cursorAuth/accessToken`): the stored access token is used until it is
//!   within 300 seconds of its `exp`, and then still, until the server
//!   refuses it. The CLI never sends a refresh grant, so the stored refresh
//!   token is never presented by it.
//!
//! The proxy therefore serves both **without custody** (no holder record, no
//! journal, no retirement of other copies):
//!
//! - [`CursorCredential::of`] recognises a stored Cursor account: an API key
//!   wins over an access token stored beside it (the token an earlier
//!   exchange returned for that key);
//! - [`CursorExchanges`] keeps each API key's exchanged access token **in
//!   memory** (keyed by the account and the SHA-256 of the key, so a
//!   replaced key starts afresh), exchanges it again with one exchange in
//!   flight per key when it is within [`EXCHANGE_MARGIN`] of its `exp` or
//!   after an upstream `401`, and remembers a refused key until the stored
//!   key changes. Nothing is written back;
//! - a login's access token is presented as stored until it is within
//!   [`EXCHANGE_MARGIN`] of its `exp`, then refused with [`LOGIN_EXPIRED`]:
//!   no refresh grant was ever observed from the CLI, so the proxy does not
//!   invent one, and it never presents the refresh token.
//!
//! The device never sees either token: its `cursor-agent` runs with the
//! remote-mode placeholder as its API key, and the proxy answers that
//! placeholder's exchange itself with a placeholder token (the proxy side is
//! `llm_api_proxy::remote::injection`).
//!
//! No function here logs, formats or returns a token: [`CursorCredential`]
//! and [`CursorAccess`] redact theirs in `Debug`, and failure messages name
//! the account only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::held::{ExchangeError, RefreshEndpoints, TRANSIENT_RETRY_INTERVAL, sha256_hex};
use crate::types::AgentSoftware;

/// Cursor's API host, where every `cursor-agent` request and the API-key
/// exchange go.
pub const CURSOR_API_HOST: &str = "api2.cursor.sh";

/// The path of Cursor's API-key exchange on [`CURSOR_API_HOST`].
pub const EXCHANGE_PATH: &str = "/auth/exchange_user_api_key";

/// The URL the proxy exchanges a stored API key at
/// (`serve-remote --route api2.cursor.sh=URL` redirects it).
pub const EXCHANGE_URL: &str = "https://api2.cursor.sh/auth/exchange_user_api_key";

/// The API key a device's `cursor-agent` runs with in remote mode: the
/// remote-mode placeholder every agent's credential variable is set to
/// (`ah_agents::llm_credentials::PROXY_PLACEHOLDER_API_KEY`, the same value).
/// Only an exchange presenting it is answered by the proxy.
pub const PLACEHOLDER_API_KEY: &str = "ah-proxy-managed";

/// Error code: Cursor refused the proxy host's API key at the exchange
/// (`401`/`403`): it was revoked or is not a user API key. The operator adds
/// a new key on the proxy host.
pub const KEY_REJECTED: &str = "remote_proxy_cursor_api_key_rejected";

/// Error code: the exchange could not complete now (unreachable, `5xx`, an
/// answer without an access token). Retried later.
pub const EXCHANGE_UNAVAILABLE: &str = "remote_proxy_cursor_exchange_unavailable";

/// Error code: a Cursor login's access token has expired (or expires within
/// [`EXCHANGE_MARGIN`]); the operator signs in again on the proxy host and
/// re-imports it.
pub const LOGIN_EXPIRED: &str = "remote_proxy_cursor_login_expired";

/// The margin before an access token's `exp` inside which the proxy no
/// longer presents it: `cursor-agent`'s own (`isTokenExpiringSoon`,
/// `exp - now < 300`), so the proxy exchanges when the CLI would have.
pub const EXCHANGE_MARGIN: Duration = Duration::from_secs(300);

/// The lifetime assumed for an exchanged access token that carries no
/// readable `exp` (the real exchange answers JWTs; this only bounds how long
/// an opaque one is reused).
const OPAQUE_ACCESS_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// Keys an API key is stored under: `cursor-agent`'s `auth.json`
/// (`apiKey`), `ah credentials login --provider cursor` (`CURSOR_API_KEY`),
/// the GUI's `state.vscdb` (`cursorAuth/apiKey`) and the shapes
/// `provider_headers::cursor_credential_info` reads.
const API_KEY_PATHS: &[&[&str]] = &[
    &["apiKey"],
    &["api_key"],
    &["CURSOR_API_KEY"],
    &["cursorAuth", "apiKey"],
    &["cursorAuth/apiKey"],
];

/// Keys a login's access token is stored under (the same sources).
const ACCESS_TOKEN_PATHS: &[&[&str]] = &[
    &["accessToken"],
    &["access_token"],
    &["cursorAuth", "accessToken"],
    &["cursorAuth/accessToken"],
    &["CURSOR_ACCESS_TOKEN"],
];

/// A non-empty string at `path` of `value`.
fn string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = current.get(key)?;
    }
    current.as_str().map(str::trim).filter(|text| !text.is_empty())
}

/// The `exp` of a JWT-shaped token, read without verifying a signature (as
/// `cursor-agent` reads it).
pub fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?.as_i64()?;
    DateTime::from_timestamp(exp, 0)
}

/// A stored Cursor account the proxy serves. `Debug` redacts the secrets.
#[derive(Clone, PartialEq, Eq)]
pub enum CursorCredential {
    /// A user API key: exchanged on the proxy host ([`CursorExchanges`]).
    ApiKey(String),
    /// A login's access token and its `exp` (`None` when it is not a JWT).
    Login {
        /// The access token.
        access_token: String,
        /// When it expires.
        expires_at: Option<DateTime<Utc>>,
    },
}

impl std::fmt::Debug for CursorCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("CursorCredential::ApiKey(..)"),
            Self::Login { expires_at, .. } => f
                .debug_struct("CursorCredential::Login")
                .field("expires_at", expires_at)
                .finish_non_exhaustive(),
        }
    }
}

impl CursorCredential {
    /// Recognise `payload`, a stored account of `agent`: `None` for another
    /// agent or a payload with neither an API key nor an access token. An API
    /// key wins over an access token stored with it.
    pub fn of(agent: AgentSoftware, payload: &Value) -> Option<Self> {
        if !matches!(agent, AgentSoftware::CursorCli | AgentSoftware::Cursor) {
            return None;
        }
        if let Some(key) = API_KEY_PATHS.iter().find_map(|path| string_at(payload, path)) {
            return Some(Self::ApiKey(key.to_string()));
        }
        let access_token =
            ACCESS_TOKEN_PATHS.iter().find_map(|path| string_at(payload, path))?.to_string();
        let expires_at = jwt_expiry(&access_token);
        Some(Self::Login {
            access_token,
            expires_at,
        })
    }

    /// A login's access token when it may still be presented at `now`
    /// (more than [`EXCHANGE_MARGIN`] before its `exp`; a token without a
    /// readable `exp` is presented, and the provider decides). An API key has
    /// no token of its own: `None`.
    pub fn login_token_at(&self, now: DateTime<Utc>) -> Option<Result<&str, CursorFailure>> {
        let Self::Login {
            access_token,
            expires_at,
        } = self
        else {
            return None;
        };
        let margin = chrono::Duration::from_std(EXCHANGE_MARGIN).unwrap_or_default();
        Some(match expires_at {
            Some(expiry) if *expiry - margin <= now => Err(CursorFailure::LoginExpired),
            _ => Ok(access_token.as_str()),
        })
    }
}

/// The access token the proxy presents for an API key, and its generation
/// (incremented by every exchange; an upstream `401` answered to an older
/// generation needs no new exchange). `Debug` redacts the token.
#[derive(Clone)]
pub struct CursorAccess {
    /// The access token.
    pub access_token: String,
    /// The generation it belongs to.
    pub generation: u64,
}

impl std::fmt::Debug for CursorAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorAccess")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Why a Cursor account cannot be served now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorFailure {
    /// Cursor refused the API key at the exchange ([`KEY_REJECTED`]).
    KeyRejected {
        /// The HTTP status of the refusal.
        reason: String,
    },
    /// The exchange could not complete now ([`EXCHANGE_UNAVAILABLE`]).
    ExchangeUnavailable {
        /// When the next attempt may be made.
        retry_after: Duration,
        /// What failed (no token).
        reason: String,
    },
    /// A login's access token has expired ([`LOGIN_EXPIRED`]).
    LoginExpired,
}

impl CursorFailure {
    /// The stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::KeyRejected { .. } => KEY_REJECTED,
            Self::ExchangeUnavailable { .. } => EXCHANGE_UNAVAILABLE,
            Self::LoginExpired => LOGIN_EXPIRED,
        }
    }

    /// The message for `account`: the account, the reason and the fix.
    pub fn message(&self, account: &str) -> String {
        match self {
            Self::KeyRejected { reason } => format!(
                "Cursor refused the API key of the proxy host's cursor-cli account {account:?} \
                 ({reason}): it was revoked or is not a user API key. Create a new key and add \
                 it on the proxy host (`ah credentials add cursor {account}`)"
            ),
            Self::ExchangeUnavailable { reason, .. } => format!(
                "the proxy host cannot exchange the API key of its cursor-cli account \
                 {account:?} now ({reason}); retry shortly"
            ),
            Self::LoginExpired => format!(
                "the Cursor login of the proxy host's cursor-cli account {account:?} has \
                 expired; the remote proxy does not refresh Cursor logins. Sign in again on \
                 the proxy host and re-import the login (`ah credentials import cursor`), or \
                 add an API key (`ah credentials add cursor {account}`)"
            ),
        }
    }
}

#[derive(Default)]
struct SlotState {
    /// The current access token and its expiry.
    access: Option<(String, DateTime<Utc>)>,
    generation: u64,
    /// A transient failure and when the next attempt may be made.
    unavailable_until: Option<(Instant, CursorFailure)>,
    /// A refusal: answered until the stored key changes (a new slot).
    permanent: Option<CursorFailure>,
}

#[derive(Default)]
struct Slot {
    /// The single-flight: held for every exchange.
    flight: tokio::sync::Mutex<()>,
    state: Mutex<SlotState>,
}

impl Slot {
    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The in-memory access tokens of the Cursor API keys the proxy serves, with
/// one exchange in flight per key (module documentation).
pub struct CursorExchanges {
    endpoints: RefreshEndpoints,
    retry_interval: Duration,
    slots: Mutex<HashMap<(String, String), Arc<Slot>>>,
}

impl std::fmt::Debug for CursorExchanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorExchanges")
            .field("retry_interval", &self.retry_interval)
            .finish_non_exhaustive()
    }
}

impl CursorExchanges {
    /// A cache exchanging through `endpoints` (their override of
    /// [`CURSOR_API_HOST`], if any, applies).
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

    fn slot(&self, account: &str, api_key: &str) -> Arc<Slot> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((account.to_string(), sha256_hex(api_key)))
            .or_default()
            .clone()
    }

    /// The cached access token when it is usable at `now`, else the recorded
    /// refusal, else `None` (an exchange is needed).
    fn usable(slot: &Slot, now: DateTime<Utc>) -> Result<Option<CursorAccess>, CursorFailure> {
        let state = slot.state();
        if let Some(failure) = &state.permanent {
            return Err(failure.clone());
        }
        let margin = chrono::Duration::from_std(EXCHANGE_MARGIN).unwrap_or_default();
        Ok(
            state.access.as_ref().filter(|(_, expiry)| *expiry - margin > now).map(
                |(access_token, _)| CursorAccess {
                    access_token: access_token.clone(),
                    generation: state.generation,
                },
            ),
        )
    }

    /// The access token to present for `api_key` of `account` now,
    /// exchanged first when there is none or it is about to expire.
    pub async fn current(
        &self,
        account: &str,
        api_key: &str,
    ) -> Result<CursorAccess, CursorFailure> {
        let slot = self.slot(account, api_key);
        if let Some(access) = Self::usable(&slot, Utc::now())? {
            return Ok(access);
        }
        let _flight = slot.flight.lock().await;
        // Another request may have exchanged while this one waited.
        if let Some(access) = Self::usable(&slot, Utc::now())? {
            return Ok(access);
        }
        self.exchange_locked(account, api_key, &slot).await
    }

    /// An upstream `401` answered a request that carried `generation`:
    /// exchange again, unless an exchange already replaced that token or the
    /// key was refused. The `401` itself is passed to the agent by the caller.
    pub async fn upstream_rejected(&self, account: &str, api_key: &str, generation: u64) {
        let slot = self.slot(account, api_key);
        let _flight = slot.flight.lock().await;
        {
            let state = slot.state();
            if state.generation != generation || state.permanent.is_some() {
                return;
            }
        }
        if let Err(failure) = self.exchange_locked(account, api_key, &slot).await {
            tracing::info!(
                account,
                code = failure.code(),
                "the Cursor API key could not be exchanged after an upstream 401"
            );
        }
    }

    /// One exchange, with the slot's flight held by the caller. A transient
    /// failure is answered without another attempt until the retry interval
    /// has passed. An exchange only reads the key, so retrying after an
    /// ambiguous failure is safe.
    async fn exchange_locked(
        &self,
        account: &str,
        api_key: &str,
        slot: &Slot,
    ) -> Result<CursorAccess, CursorFailure> {
        if let Some((until, failure)) = &slot.state().unavailable_until {
            let now = Instant::now();
            if now < *until {
                let mut failure = failure.clone();
                if let CursorFailure::ExchangeUnavailable { retry_after, .. } = &mut failure {
                    *retry_after = *until - now;
                }
                return Err(failure);
            }
        }
        let started = Instant::now();
        // `cursor-agent`'s own request: the key as a bearer and an empty JSON
        // object (`loginWithApiKey`).
        let answer = self
            .endpoints
            .post_bearer_json(EXCHANGE_URL, api_key, &serde_json::json!({}))
            .await;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let access_token = answer.map(|value| {
            // The CLI accepts only an answer carrying both tokens.
            let access = string_at(&value, &["accessToken"]).map(str::to_string);
            access.filter(|_| string_at(&value, &["refreshToken"]).is_some())
        });
        let mut state = slot.state();
        match access_token {
            Ok(Some(access_token)) => {
                let expiry = jwt_expiry(&access_token).unwrap_or_else(|| {
                    Utc::now()
                        + chrono::Duration::from_std(OPAQUE_ACCESS_LIFETIME).unwrap_or_default()
                });
                state.access = Some((access_token.clone(), expiry));
                state.generation += 1;
                state.unavailable_until = None;
                tracing::info!(
                    account,
                    outcome = "exchanged",
                    duration_ms = elapsed_ms,
                    "Cursor API-key exchange"
                );
                Ok(CursorAccess {
                    access_token,
                    generation: state.generation,
                })
            }
            Ok(None) | Err(_) => {
                let failure = match access_token {
                    Err(ExchangeError::Permanent(reason)) => CursorFailure::KeyRejected { reason },
                    Err(ExchangeError::Reuse) => CursorFailure::KeyRejected {
                        reason: "refused".to_string(),
                    },
                    // Claude's trusted-device codes; a refusal here too.
                    Err(ExchangeError::TrustedDevice(code)) => CursorFailure::KeyRejected {
                        reason: code.to_string(),
                    },
                    Err(
                        ExchangeError::BeforeDelivery(reason) | ExchangeError::AfterSend(reason),
                    ) => CursorFailure::ExchangeUnavailable {
                        retry_after: self.retry_interval,
                        reason,
                    },
                    Ok(_) => CursorFailure::ExchangeUnavailable {
                        retry_after: self.retry_interval,
                        reason: "the exchange answer carries no access token".to_string(),
                    },
                };
                tracing::warn!(
                    account,
                    outcome = "failed",
                    code = failure.code(),
                    duration_ms = elapsed_ms,
                    "Cursor API-key exchange"
                );
                match &failure {
                    CursorFailure::ExchangeUnavailable { .. } => {
                        state.unavailable_until =
                            Some((Instant::now() + self.retry_interval, failure.clone()));
                    }
                    _ => {
                        state.permanent = Some(failure.clone());
                        state.access = None;
                    }
                }
                Err(failure)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: the shape rules over real payloads. The exchange against a
    //! simulated `api2.cursor.sh` is `llm-api-proxy`'s `tests/remote_cursor.rs`.

    use serde_json::json;

    use super::*;

    fn jwt(exp: i64) -> String {
        let encode = |value: Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string().as_bytes())
        };
        format!(
            "{}.{}.sig",
            encode(json!({"alg": "none"})),
            encode(json!({"exp": exp}))
        )
    }

    #[test]
    fn api_keys_and_logins_are_recognised_in_every_stored_shape() {
        for payload in [
            json!({"apiKey": "key_fake"}),
            json!({"CURSOR_API_KEY": "key_fake", "token_kind": "issued-token"}),
            json!({"cursorAuth": {"apiKey": "key_fake"}}),
            json!({"cursorAuth/apiKey": "key_fake"}),
            // `cursor-agent`'s auth.json after an exchange: the key wins over
            // the token derived from it.
            json!({"accessToken": jwt(4_000_000_000), "refreshToken": "r", "apiKey": "key_fake"}),
        ] {
            assert_eq!(
                CursorCredential::of(AgentSoftware::CursorCli, &payload),
                Some(CursorCredential::ApiKey("key_fake".into())),
                "{payload}"
            );
        }
        let token = jwt(4_000_000_000);
        for payload in [
            json!({"accessToken": token, "refreshToken": "r", "authId": "auth0|x"}),
            json!({"cursorAuth/accessToken": token, "cursorAuth/refreshToken": "r"}),
        ] {
            let Some(CursorCredential::Login {
                access_token,
                expires_at,
            }) = CursorCredential::of(AgentSoftware::CursorCli, &payload)
            else {
                panic!("a login: {payload}");
            };
            assert_eq!(access_token, token);
            assert_eq!(expires_at.map(|at| at.timestamp()), Some(4_000_000_000));
        }
        assert_eq!(
            CursorCredential::of(AgentSoftware::Codex, &json!({"apiKey": "k"})),
            None
        );
        assert_eq!(
            CursorCredential::of(AgentSoftware::CursorCli, &json!({"apiKey": "  "})),
            None
        );
    }

    #[test]
    fn a_login_is_presented_until_the_clis_own_margin_before_its_exp() {
        let now = Utc::now();
        let login = |exp: i64| {
            CursorCredential::of(
                AgentSoftware::CursorCli,
                &json!({"accessToken": jwt(exp), "refreshToken": "r"}),
            )
            .expect("login")
        };
        let fresh = login(now.timestamp() + 3600);
        assert!(matches!(fresh.login_token_at(now), Some(Ok(_))));
        let expiring = login(now.timestamp() + 120);
        assert_eq!(
            expiring.login_token_at(now),
            Some(Err(CursorFailure::LoginExpired))
        );
        // Not a JWT: presented, and the provider decides.
        let opaque = CursorCredential::of(
            AgentSoftware::CursorCli,
            &json!({"accessToken": "opaque", "refreshToken": "r"}),
        )
        .expect("login");
        assert!(matches!(opaque.login_token_at(now), Some(Ok("opaque"))));
        assert_eq!(
            CursorCredential::ApiKey("k".into()).login_token_at(now),
            None
        );
    }

    #[test]
    fn debug_never_shows_a_secret() {
        let key = CursorCredential::ApiKey("key_secret_value".into());
        assert!(!format!("{key:?}").contains("secret_value"));
        let login = CursorCredential::of(
            AgentSoftware::CursorCli,
            &json!({"accessToken": "token_secret_value", "refreshToken": "r"}),
        )
        .expect("login");
        assert!(!format!("{login:?}").contains("secret_value"));
        let access = CursorAccess {
            access_token: "token_secret_value".into(),
            generation: 1,
        };
        assert!(!format!("{access:?}").contains("secret_value"));
        let message = CursorFailure::LoginExpired.message("work");
        assert!(message.contains("\"work\"") && message.contains("import cursor"));
    }

    #[test]
    fn the_placeholder_key_is_the_remote_mode_placeholder() {
        assert_eq!(
            PLACEHOLDER_API_KEY,
            crate::held_placeholder::PLACEHOLDER_REFRESH_TOKEN
        );
    }
}
