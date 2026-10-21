// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire contracts of the account limits dashboard's read-only REST API
//! (`specs/Account-Limits-Dashboard.md` § REST API;
//! `specs/REST-Service/API.md` § "Account Limits"; milestone AL3 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every route lives under `/api/v1/account-limits` and is an SDS5 data
//! endpoint of the `account-limits` source:
//!
//! - `GET /account-limits` ([`AccountLimitsQuery`] → [`AccountLimitsList`]):
//!   every account of the credential registry and every account with stored
//!   observations, with its windows, credential facts, collectors and
//!   availability.
//! - `GET /account-limits/{account_id}` ([`AccountLimits`]): one account;
//!   `account_id` (`<agent>:<name>`) is percent-encoded in the path.
//! - `GET /account-limits/events` (SSE): a `snapshot` event
//!   ([`AccountLimitsList`]), then `window_updated`
//!   ([`AccountLimitWindowUpdated`]) and `credentials_updated`
//!   ([`AccountCredentialsUpdated`]) events, with a keep-alive comment every
//!   15 s.
//!
//! **No secret has a field here.** Account names, aliases and plan tiers are
//! private but not secret; tokens, cookies, seeds and codes have nowhere to
//! go. `source_detail` comes from a fixed vocabulary (header families,
//! endpoint paths without query strings), and collector errors are typed
//! codes.
//!
//! The enumerated values (`limit_provider`, `window_kind`, `status`,
//! `source`, `signed_in`, …) are strings in the spellings the store keeps
//! (`ah_account_limits`), so a client written today accepts the values later
//! milestones add.

use serde::{Deserialize, Serialize};

/// SSE event name of the first event: the whole list.
pub const ACCOUNT_LIMITS_SNAPSHOT_EVENT: &str = "snapshot";
/// SSE event name of a changed or new window.
pub const ACCOUNT_LIMITS_WINDOW_UPDATED_EVENT: &str = "window_updated";
/// SSE event name of an account's changed credential facts.
pub const ACCOUNT_LIMITS_CREDENTIALS_UPDATED_EVENT: &str = "credentials_updated";

/// How the list is ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccountLimitsSort {
    /// Soonest availability first (spec § Availability): available now and
    /// fresh, lowest peak usage first; available now but stale; available
    /// at a known time, earliest first; unknown last.
    #[default]
    Availability,
    /// By limit provider, then account id.
    Provider,
}

/// Query of `GET /account-limits` and `GET /account-limits/events`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams, utoipa::ToSchema))]
// Unknown fields are ignored, not refused: clients append routing hints such
// as the selected-team query parameter to every URL, the event stream's too.
pub struct AccountLimitsQuery {
    /// Only accounts of this limit provider (`anthropic`, `openai-chatgpt`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Only accounts of this agent (`claude`, `codex`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The order; `availability` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<AccountLimitsSort>,
    /// Only accounts with a window, credential fact or collector row written
    /// after this time (Unix milliseconds). Accounts with no stored row are
    /// left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_since: Option<i64>,
}

/// Whether an account can be used now (spec § Availability).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountAvailability {
    /// `now`, `at` (see `available_at_ms`) or `unknown` (see `reason`).
    pub state: String,
    /// For `at`: when the account becomes available (Unix milliseconds).
    pub available_at_ms: Option<i64>,
    /// Why the state is `unknown` (`signed_out`, `invalid`, `no_source`,
    /// `limited_reset_unknown`), or `stale` for a stale `now`.
    pub reason: Option<String>,
    /// Whether the state rests on stale readings only.
    pub stale: bool,
}

/// One limit window as of the response (spec § `account_limit_windows`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitWindow {
    /// `rolling_5h`, `weekly`, `daily`, `monthly`, `per_minute`, `credits`,
    /// `overage` or `other`.
    pub window_kind: String,
    /// `""` for the account-wide window, else a model family, feature,
    /// provider limit id or bucket.
    pub scope: String,
    /// The provider's name for the window.
    pub label: Option<String>,
    /// Used share, 0-100, as shown: the presumed 0 for a `rolled_over`
    /// window.
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    pub used: Option<f64>,
    /// The limit (or balance) in `unit`.
    pub limit_value: Option<f64>,
    /// `messages`, `requests`, `tokens`, `credits`, `usd`, …
    pub unit: Option<String>,
    /// `ok`, `warning`, `limited` or `unknown`, as shown: `unknown` for a
    /// `rolled_over` window.
    pub status: String,
    /// Absolute reset time (Unix milliseconds).
    pub reset_at_ms: Option<i64>,
    /// Window length in seconds, when known.
    pub window_seconds: Option<i64>,
    /// When it was last observed (Unix milliseconds, skew-corrected).
    pub observed_at_ms: i64,
    /// `held`, `rolled_over`, `fresh` or `stale` (spec § Staleness and
    /// presumed resets).
    pub freshness: String,
    /// `proxy_header`, `proxy_body`, `provider_api`, `browser_page`,
    /// `agent_output` or `legacy_accounts_toml`.
    pub source: String,
    /// Header family, endpoint path or page; never a query string or an
    /// identifier.
    pub source_detail: Option<String>,
    /// The device that observed it.
    pub device_id: String,
}

/// One enrolled factor: never a seed, code or secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountCredentialFactor {
    /// `totp` or `passkey`.
    pub kind: String,
    /// The enrollment label.
    pub label: String,
    /// When it was enrolled (Unix milliseconds).
    pub enrolled_at: i64,
}

/// Credential expiry and health of an account on one device (spec
/// § `account_credential_facts`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountCredentialFacts {
    /// The device whose credential lineage these facts describe.
    pub device_id: String,
    /// `signed_in`, `signed_out`, `invalid` or `unknown`.
    pub signed_in: String,
    /// `static-key`, `long-lived-issued-token`, `rotating-token` or
    /// `browser-session`.
    pub credential_kind: Option<String>,
    /// OAuth access-token expiry (Unix milliseconds).
    pub access_expires_at_ms: Option<i64>,
    /// Refresh-token expiry, when the provider states one; `null` reads as
    /// "not stated".
    pub refresh_expires_at_ms: Option<i64>,
    /// Long-lived issued token expiry.
    pub issued_token_expires_at_ms: Option<i64>,
    /// Earliest relevant cookie expiry of the browser session.
    pub session_expires_at_ms: Option<i64>,
    /// The provider plan (`max`, `pro`, …).
    pub plan_tier: Option<String>,
    /// Last verification time.
    pub last_verified_at_ms: Option<i64>,
    /// `success`, `expired`, `invalid`, `error` or `skipped`.
    pub last_verify_result: Option<String>,
    /// `none`, `rotation-due`, `expiry-re-login` or `reactive-invalidation`.
    pub refresh_urgency: Option<String>,
    /// Enrolled factors.
    pub factors: Vec<AccountCredentialFactor>,
    /// When these facts were observed (Unix milliseconds).
    pub observed_at_ms: i64,
    /// Where they came from: `credential_metadata` (derived on the device
    /// from its registry and stored credential), `legacy_accounts_toml`, or a
    /// collector's source (`provider_api`, `browser_page`, …).
    pub source: String,
}

/// One collector's bookkeeping for an account (spec
/// § `account_limit_collector_state`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitCollector {
    /// The collector's name.
    pub collector: String,
    /// `ok`, `signed_out`, `invalid`, `throttled`, `drift`, `unsupported` or
    /// `error`.
    pub last_outcome: Option<String>,
    /// Last successful run (Unix milliseconds).
    pub last_success_at_ms: Option<i64>,
    /// Next scheduled run.
    pub next_due_at_ms: Option<i64>,
    /// No run before this time.
    pub backoff_until_ms: Option<i64>,
}

/// One account's limits, as of the response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimits {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The agent's canonical spelling (`claude`, `codex`, …).
    pub agent: String,
    /// The registry name.
    pub name: String,
    /// Who enforces the account's limits (`anthropic`, `openai-chatgpt`, …).
    pub limit_provider: String,
    /// The provider plan, from the newest credential facts that state one.
    pub plan_tier: Option<String>,
    /// `signed_in`, `signed_out`, `invalid` or `unknown`, from the newest
    /// credential facts of any device.
    pub signed_in: String,
    /// Whether the account can be used now.
    pub availability: AccountAvailability,
    /// The latest state of each window, by kind and scope.
    pub windows: Vec<AccountLimitWindow>,
    /// Credential facts, one entry per device.
    pub credentials: Vec<AccountCredentialFacts>,
    /// Collector bookkeeping (empty until the refresh scheduler runs).
    pub collectors: Vec<AccountLimitCollector>,
    /// The provider exposes no limits at all (for example a Gemini API key);
    /// shown as "no limit source", which is not an error.
    pub no_limit_source: bool,
}

/// `GET /account-limits` and the SSE `snapshot` event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsList {
    /// The server time freshness and availability were computed at (Unix
    /// milliseconds).
    pub now_ms: i64,
    /// The accounts, in the requested order.
    pub accounts: Vec<AccountLimits>,
}

/// SSE `window_updated`: a window changed or appeared.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitWindowUpdated {
    /// The account.
    pub account_id: String,
    /// The account's availability after the change.
    pub availability: AccountAvailability,
    /// The window as now stored.
    pub window: AccountLimitWindow,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
}

/// SSE `credentials_updated`: an account's credential facts changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountCredentialsUpdated {
    /// The account.
    pub account_id: String,
    /// The account's signed-in state after the change.
    pub signed_in: String,
    /// The account's plan tier after the change.
    pub plan_tier: Option<String>,
    /// The account's availability after the change.
    pub availability: AccountAvailability,
    /// Every device's facts, as now stored.
    pub credentials: Vec<AccountCredentialFacts>,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_parses_its_documented_spellings_and_ignores_routing_hints() {
        let query: AccountLimitsQuery = serde_json::from_value(serde_json::json!({
            "provider": "anthropic",
            "agent": "claude",
            "sort": "provider",
            "changed_since": 5
        }))
        .expect("query");
        assert_eq!(query.sort, Some(AccountLimitsSort::Provider));
        assert_eq!(query.changed_since, Some(5));
        assert!(
            serde_json::from_value::<AccountLimitsQuery>(serde_json::json!({"sort": "name"}))
                .is_err()
        );
        // A routing hint the client appends is not a filter.
        assert_eq!(
            serde_json::from_value::<AccountLimitsQuery>(
                serde_json::json!({"__ah_selected_team": "t-1"})
            )
            .expect("query"),
            AccountLimitsQuery::default()
        );
    }
}
