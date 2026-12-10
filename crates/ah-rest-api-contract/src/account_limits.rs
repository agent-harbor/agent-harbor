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
/// SSE event name of a manual refresh that is about to call a collector
/// ([`AccountLimitsRefreshStarted`], milestone AL11).
pub const ACCOUNT_LIMITS_REFRESH_STARTED_EVENT: &str = "refresh_started";
/// SSE event name of a manual refresh that has ended
/// ([`AccountLimitsRefreshFinished`], milestone AL11).
pub const ACCOUNT_LIMITS_REFRESH_FINISHED_EVENT: &str = "refresh_finished";
/// SSE event name of an account's changed refresh record
/// ([`AccountLimitsRefreshRecorded`], milestone AL26).
pub const ACCOUNT_LIMITS_REFRESH_RECORDED_EVENT: &str = "refresh_recorded";
/// SSE event name of the device's synchronization state
/// ([`AccountLimitsSyncStatus`], milestone AL16): sent after the snapshot
/// when the daemon synchronizes, and on every change.
pub const ACCOUNT_LIMITS_SYNC_STATUS_EVENT: &str = "sync_status";
/// SSE event name of a device's changed collector state, in-flight refreshes
/// or refresh records on the hub ([`AccountLimitsDeviceStatusUpdated`],
/// milestone AL39).
pub const ACCOUNT_LIMITS_DEVICE_STATUS_UPDATED_EVENT: &str = "device_status_updated";
/// SSE event name of a changed [`AccountLimitsView`] (milestone AL40): sent
/// whenever the stream's origin changes (the hub became unreachable, or
/// answers again), and always followed by a fresh `snapshot` of the new
/// origin.
pub const ACCOUNT_LIMITS_VIEW_EVENT: &str = "view";
/// SSE event name of a manual refresh's rows reaching the hub, or failing to
/// ([`AccountLimitsRefreshPushed`], milestone AL40).
pub const ACCOUNT_LIMITS_REFRESH_PUSHED_EVENT: &str = "refresh_pushed";

/// The `detail` of the `404` problem document of
/// `GET /account-limits/{account_id}` and its history for an account the
/// server does not list. A hub-view reader passes a `404` with this detail
/// on as the answer (the account does not exist in the fleet view); any other
/// `404` means the server does not serve the routes (milestone AL40).
pub const ACCOUNT_LIMITS_NO_SUCH_ACCOUNT: &str = "no such account";

/// The largest answer a hub-view reader accepts from the hub, and the largest
/// event of its stream (milestone AL40; spec § "Pull: every display surface
/// from the hub"): beyond it the answer is refused and the local copy is
/// served, marked `unavailable`.
pub const ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Request header in which a workstation daemon names its device id with its
/// observations batch (milestone AL16). The server binds the device id to
/// the named API key the credential is or was exchanged for on the first
/// batch, and refuses it under any other client; a credential that names no
/// client is refused `device_identity_required`.
pub const ACCOUNT_LIMITS_DEVICE_ID_HEADER: &str = "x-ah-device-id";

/// Path of the pull route, under `/api/v1` (milestone AL16).
pub const ACCOUNT_LIMITS_SYNC_WINDOWS_PATH: &str = "/account-limits/sync/windows";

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
    /// By limit provider; within one, weekly-depleted accounts by the weekly
    /// reset soonest (none stated last), then 5-hour-depleted accounts by the
    /// 5-hour reset soonest, then the rest by the weekly remaining share,
    /// most first (no weekly reading last); then account id (milestone AL45).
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
    /// provider limit id or bucket; `reset_credits` for the banked-reset row
    /// of a `credits` window (milestone AL27, [`AccountResetCredits`]).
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
    /// What the collector's last run refused locally instead of sending to
    /// the provider, by host and path template (the agent-screen collector's
    /// collection mode, milestone AL19); empty for every other collector.
    /// Never a body, a header or a query string.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_requests: Vec<AccountLimitRefusedRequest>,
    /// The id of the known variant the collector's last parsed answer
    /// matched (a breakage-registry variant id such as `v1` or
    /// `claude_dom_meters_v1`), or `unknown` when none did; `null` until a
    /// run parsed an answer (spec § Collector health, "Variant
    /// recognition", rule 6; milestone AL24). Never text of an answer.
    #[serde(default)]
    pub last_variant: Option<String>,
    /// The outcome of the last fallback exercise of this collector, `agree`
    /// or `disagree`; absent until an exercise read an answer (spec
    /// § Collector health, "Fallback exercise"; milestone AL23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exercise_outcome: Option<String>,
    /// When this collector was last exercised (Unix milliseconds); absent
    /// until it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exercise_at_ms: Option<i64>,
    /// The primary collector this fallback disagreed with in its last three
    /// or more exercises in a row; absent otherwise. The dashboard shows
    /// "disagrees with <primary collector>" on the fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disagrees_with: Option<String>,
    /// The device whose collector this row is (milestone AL39;
    /// `specs/Account-Limits-Dashboard.md` § "Push: every collection point
    /// to the hub", "Device-local fields gain a device"). A daemon fills its
    /// own; the hub serves every device's rows, each with its device.
    /// Omitted by a server that predates it, and in a pushed
    /// `device_status`, whose device the hub takes from the credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// One request a collection refused locally (spec § Collectors, "Rank 3,
/// active: the agents' own usage screens").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitRefusedRequest {
    /// The origin host.
    pub host: String,
    /// The path template: the path without its query, identifiers replaced
    /// by `{id}`.
    pub path: String,
    /// How many requests to it the run refused.
    pub count: u64,
}

/// An account's plan as the subscription model reads it
/// (`specs/Account-Limits-Dashboard.md` § "Plans and subscriptions", AL31):
/// the subscription family, the tier by its canonical id when the model
/// knows it, and always the provider's own tier string, verbatim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountSubscriptionView {
    /// The subscription family (`grok`, `cursor`, `google`, `moonshot` — the
    /// Kimi API Platform — `zai`, `minimax`).
    pub family: String,
    /// The tier's canonical id in the subscription model's vocabulary
    /// (`x.premium_plus`, `SuperGrok Heavy`) when the model knows it; `None`
    /// for a tier it does not know or no stated tier. A stable spelling:
    /// clients map it to a display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    /// The tier exactly as the provider stated it; kept even when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_tier: Option<String>,
    /// The surfaces this one subscription entitles (`grok`, `cursor`), when
    /// observed; empty until the subscriptions adapter reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<String>,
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
    /// `plan_tier` read by the subscription model (AL31); absent for a
    /// provider without a modelled subscription family, and from a server
    /// that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<AccountSubscriptionView>,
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
    /// What kind of credential the account holds, soft and hard
    /// ([`AccountCredentialSummary::of`]; milestone AL4b). Optional: a server
    /// that predates it omits the field, and a client then reads `credentials`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_summary: Option<AccountCredentialSummary>,
    /// A refresh of the account in flight now (milestone AL25;
    /// `specs/Account-Limits-Dashboard.md` § "In-flight refreshes"): omitted
    /// when none runs, and always by a server with no refresh scheduler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshing: Option<AccountRefreshing>,
    /// The account's last refresh that called a path (milestone AL26;
    /// `specs/Account-Limits-Dashboard.md` § "The fallback chain of an
    /// active refresh"): which path served it, and what the paths before it
    /// answered. Omitted until a refresh ran in this daemon, and always by
    /// a server with no refresh scheduler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refresh: Option<AccountLastRefresh>,
    /// The account's most recent refresh that fell back (milestone AL26), in
    /// the same shape; omitted when none did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fallback: Option<AccountLastRefresh>,
    /// The account's bankable rate-limit resets, one form for every provider
    /// (milestone AL27; `specs/Account-Limits-Dashboard.md` § "Banked
    /// resets"; Codex's banked count, Claude's usable-now and next-available
    /// time): [`AccountResetCredits::of`] over `windows`. Omitted when the
    /// account has no banked-reset row: a provider or an account without the
    /// feature, an account not observed since AL27, or a server that
    /// predates it. A count of 0 is served as 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<AccountResetCredits>,
    /// The account's pacing (milestone AL28, AL-WEBUI-SORT;
    /// `specs/Account-Limits-Dashboard.md` § "Pacing and the underutilization
    /// score"): the 5-hour underutilization score the dashboard sorts by
    /// default, its inputs and the nearest reset, computed by
    /// `ah_account_limits::pacing` over `windows` at the response's `now_ms`.
    /// Omitted only by a server that predates it; a client then evaluates the
    /// same rule over `windows`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing: Option<AccountPacing>,
    /// When the account-wide `rolling_5h` and `weekly` windows run out at the
    /// current burn rate (milestone AL44; `specs/Account-Limits-Dashboard.md`
    /// § "Pacing and the underutilization score", "The ETA to a limit"),
    /// computed by `ah_account_limits::limit_etas` over `windows` at the
    /// response's `now_ms`, beside `pacing` and from the same inputs. Omitted
    /// only by a server that predates it; a client then evaluates the same
    /// rule over `windows`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_eta: Option<AccountLimitEtas>,
    /// How long until the account's windows need rotating at the rate the
    /// whole fleet is using them now (`specs/Account-Limits-Dashboard.md`
    /// AL-AREQ13, milestone M7 of the status-row plan): the burn rate of the
    /// last 30 minutes of every device's observations of each account-wide
    /// `rolling_5h` and `weekly` window, and the runway it gives, computed by
    /// `ah_account_limits::runways_with` at the response's `now_ms`. The
    /// session viewer and the WebUI render what is served here and hold no
    /// rate rule of their own. Omitted by a server that predates it, and for
    /// an account with neither window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runway: Option<AccountRunways>,
    /// The account's 5-hour limit (milestone AL48;
    /// `specs/Account-Limits-Dashboard.md` § "Accounts with no 5-hour
    /// limit"): `absent` for a verified Ultra account, whose superseded
    /// `rolling_5h` window is then left out of `windows`, `pacing` and
    /// `limit_eta`. Served for `anthropic` accounts; omitted for the others
    /// and by a server that predates it, which a client reads as `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_limit: Option<AccountFiveHourLimit>,
    /// The latest decision by which a new session was bound to the account,
    /// as a proxy host reported it in a batch's
    /// [`AccountLimitObservationsBatch::bindings`] (milestone EWS10;
    /// `specs/Account-Limits-Dashboard.md` § REST API, "`latest_binding`
    /// (EWS10 …)", and `specs/REST-Service/API.md` § Account Limits). The
    /// WebUI shows "ordering decided this binding" and the reason beside the
    /// weekly reset and the unspent share. Omitted for an account never bound
    /// through a proxy and by a hub that predates it, which a client reads as
    /// "nothing to show"; never serialized as `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_binding: Option<AccountLatestBinding>,
    /// The plan tier after the 2026-10-30 rename (milestone AL48): Pro, Max
    /// or Ultra. Served for `anthropic` accounts; omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<AccountPlan>,
    /// When the account was added to the credential registry (Unix
    /// milliseconds; milestone AL28, the dashboard's "account age" order).
    /// Omitted for an account the server knows only from stored observations,
    /// and by a server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    /// The credentials minted in the account, as the vault records them and
    /// as `ah credentials list --json` shows them under `credentials`
    /// (`specs/Vault-Account-Credentials-Operations.md` § CLI presentation,
    /// decision Q90). Named `vault_credentials` here because `credentials`
    /// already carries the per-device credential facts. Omitted when the
    /// server reads no registry, or the account has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vault_credentials: Vec<AccountVaultCredential>,
    /// Where the answer comes from (milestone AL40): set on the one-account
    /// answer (`GET /account-limits/{account_id}`) only; an account inside a
    /// list leaves it to the list's `view`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<AccountLimitsView>,
}

/// An account's latest binding as the account-limits answer serves it
/// ([`AccountLimits::latest_binding`]; milestone EWS10,
/// `specs/Account-Limits-Dashboard.md` § REST API, "`latest_binding`
/// (EWS10 …)"): the decision reason and whether the weekly reset ordering
/// decided it (`specs/Credentials-Management.md` § Expiry-weighted ordering,
/// MAS-AREQ7).
///
/// The wire twin of `ah_account_limits::LatestBinding`, which the proxy host
/// records in its own store (`ah_credentials::account_bindings`). The contract
/// crate depends on no model crate, so it defines its own type with the same
/// three members; a crate that depends on both copies them field by field (the
/// orphan rule allows no `From` between them outside their own crates).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLatestBinding {
    /// The decision reason (`policy`, `load_fallback`, `only_account`, …), as
    /// the proxy host's selection named it.
    pub reason: String,
    /// Whether the weekly reset ordering decided the binding (MAS-AREQ7): the
    /// account was bound because its weekly window resets soonest.
    pub reset_ordering_decided: bool,
    /// When the binding was made, on the proxy host's clock (Unix
    /// milliseconds).
    pub at_ms: i64,
}

/// The scope of an account's banked-reset row among its `windows` (a
/// `credits` window whose `limit_value` is the count, unit
/// [`RESET_CREDITS_UNIT`]); `ah_account_limits::RESET_CREDITS_SCOPE`.
pub const RESET_CREDITS_SCOPE: &str = "reset_credits";

/// The scope of an account's banked-expiry row (milestone CLD-M10,
/// AL-AREQ17): a `credits` window whose `limit_value` is every banked reset
/// (usable now or not) and whose `reset_at_ms` is when the soonest of them
/// expires; `ah_account_limits::RESET_CREDITS_EXPIRY_SCOPE`.
pub const RESET_CREDITS_EXPIRY_SCOPE: &str = "reset_credits_expiry";

/// Whether a served window is one of the banked-reset rows
/// ([`RESET_CREDITS_SCOPE`], [`RESET_CREDITS_EXPIRY_SCOPE`]): a count of
/// resets, shown as [`AccountResetCredits`] and never as a credits balance.
pub fn is_reset_credits_window(window_kind: &str, scope: &str) -> bool {
    window_kind == "credits"
        && (scope == RESET_CREDITS_SCOPE || scope == RESET_CREDITS_EXPIRY_SCOPE)
}

/// The unit of the banked-reset row; `ah_account_limits::RESET_CREDITS_UNIT`.
pub const RESET_CREDITS_UNIT: &str = "resets";

/// An account's bankable rate-limit resets, as of the response (milestone
/// AL27; `specs/Account-Limits-Dashboard.md` § "Banked resets"): one form for
/// every provider that has them, read passively from the usage answer the
/// account's agent or collector already receives. Codex states a count of
/// banked resets (`rate_limit_reset_credits.available_count`); Claude states
/// whether a reset is usable now and when the next one becomes available
/// (its usage body's `cedar_ember` / `juniper_tide` members, unconfirmed on
/// the wire). A fact to show; nothing here claims a reset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountResetCredits {
    /// How many resets are usable now: Codex's banked count (`3 banked`),
    /// Claude's usable grant count (usually 0 or 1, `1 available`). 0 is a
    /// reading: the account has the feature and nothing usable now.
    pub available_count: u32,
    /// When the next reset becomes available (Unix milliseconds), when the
    /// provider states it and none is usable now (Claude's
    /// `next_available_at`); `null` otherwise (Codex states none).
    #[serde(default)]
    pub next_available_at_ms: Option<i64>,
    /// The windows a reset clears, as the provider names them
    /// (`five_hour`, `five_hour,seven_day`); `null` when it does not say.
    #[serde(default)]
    pub window: Option<String>,
    /// When it was last observed (Unix milliseconds, skew-corrected): the
    /// reading's `as_of`.
    pub observed_at_ms: i64,
    /// `fresh`, `stale`, or `rolled_over` when the stated
    /// `next_available_at` has passed since it was read (a reset is
    /// presumably available, not observed since); spec § Staleness and
    /// presumed resets.
    pub freshness: String,
    /// `proxy_body`, `provider_api` or `browser_page`.
    pub source: String,
    /// The device that observed it.
    pub device_id: String,
    /// Whether the provider's field mapping is confirmed: `true` for Codex,
    /// whose client source reads the count exactly as stored; `false` for
    /// Claude, whose mapping is read from its client bundle and marked U
    /// (unconfirmed) until a live observation confirms it.
    #[serde(default)]
    pub confirmed: bool,
    /// Every banked reset, usable now or not (Claude's `cedar_ember` grants'
    /// `resets_left` summed; milestone CLD-M10, AL-AREQ17), from the
    /// banked-expiry row; `null` when the provider states no grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banked_count: Option<u32>,
    /// When the soonest banked reset expires (Unix milliseconds; the soonest
    /// `ends_at` of a grant with resets left); `null` when none states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// The windows the soonest-expiring grant clears (`five_hour,seven_day`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiring_window: Option<String>,
}

/// The limit providers whose banked-reset mapping is confirmed
/// ([`AccountResetCredits::confirmed`]).
const CONFIRMED_RESET_PROVIDERS: &[&str] = &["openai-chatgpt"];

impl AccountResetCredits {
    /// The bankable resets `windows` of an account of `limit_provider`
    /// state: their banked-reset row ([`RESET_CREDITS_SCOPE`]), when it has a
    /// whole, non-negative count. The one rule the server, the CLI and the
    /// WebUI view model apply, so that a client also reads it from a server
    /// that predates the field and after a `window_updated` event.
    pub fn of(limit_provider: &str, windows: &[AccountLimitWindow]) -> Option<Self> {
        let row = windows.iter().find(|window| {
            window.window_kind == "credits" && window.scope == RESET_CREDITS_SCOPE
        })?;
        let count = row
            .limit_value
            .filter(|count| count.is_finite() && *count >= 0.0 && count.fract() == 0.0)
            .filter(|count| *count <= f64::from(u32::MAX))?;
        // The banked-expiry row counts only when it was read with the
        // banked-reset row (the same body), so that an old expiry is never
        // paired with a newer count.
        let expiry = windows
            .iter()
            .find(|window| {
                window.window_kind == "credits" && window.scope == RESET_CREDITS_EXPIRY_SCOPE
            })
            .filter(|expiry| expiry.observed_at_ms == row.observed_at_ms);
        let banked_count = expiry
            .and_then(|expiry| expiry.limit_value)
            .filter(|count| count.is_finite() && *count >= 0.0 && count.fract() == 0.0)
            .filter(|count| *count <= f64::from(u32::MAX))
            .map(|count| count as u32);
        Some(AccountResetCredits {
            available_count: count as u32,
            next_available_at_ms: row.reset_at_ms,
            window: row.label.clone(),
            observed_at_ms: row.observed_at_ms,
            freshness: row.freshness.clone(),
            source: row.source.clone(),
            device_id: row.device_id.clone(),
            confirmed: CONFIRMED_RESET_PROVIDERS.contains(&limit_provider),
            banked_count,
            expires_at_ms: banked_count.and(expiry.and_then(|expiry| expiry.reset_at_ms)),
            expiring_window: banked_count.and(expiry.and_then(|expiry| expiry.label.clone())),
        })
    }
}

/// The `state` of [`AccountPacing`] (milestone AL28).
pub mod pacing_state {
    /// A finite score.
    pub const PACED: &str = "paced";
    /// No usable 5-hour reading: ordered after every finite score.
    pub const UNKNOWN: &str = "unknown";
    /// The 5-hour or weekly account-wide window is depleted: the +infinity
    /// of the order, last.
    pub const DEPLETED: &str = "depleted";
}

/// An account's pacing as of the response (milestone AL28, AL-WEBUI-SORT;
/// `specs/Account-Limits-Dashboard.md` § "Pacing and the underutilization
/// score"): how its use of the rolling 5-hour limit compares with linear
/// pacing, the order the dashboard lists accounts in by default (most
/// underutilized first). Computed by `ah_account_limits::pacing` from the
/// account's `windows` as served. Account selection is pointed at the same
/// rule for its 5-hour pacing input; nothing here changes selection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountPacing {
    /// `paced`, `unknown` or `depleted` ([`pacing_state`]). Order: `paced`
    /// by `score` ascending, then `unknown`, then `depleted`; ties by
    /// `account_id`.
    pub state: String,
    /// The underutilization score `used_fraction / expected_fraction`, 0 when
    /// nothing is used; `null` unless `state` is `paced`. Below 1 the
    /// account is used more slowly than linear pacing, above 1 faster. A
    /// depleted account's score is +infinity, which JSON cannot carry, so it
    /// is `state: depleted` with no score.
    #[serde(default)]
    pub score: Option<f64>,
    /// The account-wide `rolling_5h` window's used share, 0-1 (above 1 only
    /// when depleted); `null` without one.
    #[serde(default)]
    pub used_fraction: Option<f64>,
    /// The share of the 5-hour window elapsed, as the score divides by it:
    /// floored at one minute and clamped to 1; `null` without a reset time.
    #[serde(default)]
    pub expected_fraction: Option<f64>,
    /// For a depleted account, the window that is (`rolling_5h`, else
    /// `weekly`); `null` otherwise.
    #[serde(default)]
    pub depleted_window: Option<String>,
    /// The earliest reset still ahead among the account's windows (the
    /// banked-reset row excluded), Unix milliseconds: the "time to nearest
    /// reset" order. `null` when none is ahead.
    #[serde(default)]
    pub nearest_reset_at_ms: Option<i64>,
    /// The window `score`, `used_fraction` and `expected_fraction` are
    /// computed on (milestone AL48): `weekly` for an account with no 5-hour
    /// limit ([`AccountFiveHourLimit`], state `absent`), whose weekly window
    /// is the sole binding; omitted, or `rolling_5h`, otherwise. A server
    /// that predates AL48 omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
}

/// The `state` of [`AccountFiveHourLimit`] (milestone AL48).
pub mod five_hour_limit_state {
    /// A 5-hour limit is enforced: the `rolling_5h` window reads as before.
    pub const PRESENT: &str = "present";
    /// No 5-hour limit (a verified Ultra account): the weekly window is the
    /// sole binding, and no 5-hour share, bar or ETA is shown.
    pub const ABSENT: &str = "absent";
    /// No evidence either way, or signals that disagree: read as before
    /// AL48. A client reads a state it does not know as `unknown`.
    pub const UNKNOWN: &str = "unknown";
}

/// An account's 5-hour limit (milestone AL48; `specs/Account-Limits-Dashboard.md`
/// § "Accounts with no 5-hour limit"): whether the provider enforces one,
/// derived by `ah_account_limits::five_hour_limit_state` from the account's
/// 5-hour-limit markers and its 5-hour window when the server reads them.
/// Absent is not 0 %, not 100 % and not a stale reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountFiveHourLimit {
    /// `present`, `absent` or `unknown` ([`five_hour_limit_state`]).
    pub state: String,
    /// For `unknown`: `no_evidence`, or `signals_disagree` (the usage API
    /// and the usage page disagree; never read as absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether the account is verified: `true` when its 5-hour limit is
    /// absent, `false` for an Ultra account with a 5-hour limit (its
    /// temporary cap), `null` when the evidence cannot say (Pro, Max, or no
    /// evidence).
    #[serde(default)]
    pub verified: Option<bool>,
    /// The evidence that decided the state, its provenance and as-of time;
    /// omitted when nothing did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<AccountFiveHourEvidence>,
}

impl AccountFiveHourLimit {
    /// Whether the account has no 5-hour limit (state `absent`).
    pub fn is_absent(&self) -> bool {
        self.state == five_hour_limit_state::ABSENT
    }
}

/// The evidence behind an [`AccountFiveHourLimit`] (milestone AL48).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountFiveHourEvidence {
    /// `usage_api` (the usage API body), `usage_page` (the Settings > Usage
    /// page's "Current session" bar) or `window` (a 5-hour reading).
    pub signal: String,
    /// What it said: `present` or `absent`.
    pub verdict: String,
    /// The observation's source (`provider_api`, `proxy_body`,
    /// `browser_page`, …).
    pub source: String,
    /// The endpoint path or page, with no identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_detail: Option<String>,
    /// When it was observed (Unix milliseconds).
    pub observed_at_ms: i64,
    /// The device that observed it.
    pub device_id: String,
}

/// An account's plan tier after Anthropic's 2026-10-30 rename (milestone
/// AL48): Max 5x is Max, Max 20x is Ultra. Served for `anthropic` accounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountPlan {
    /// `pro`, `max`, `ultra` or `unknown` (`ah_account_limits::ClaudePlanTier`).
    pub tier: String,
    /// The label surfaces show: `Pro`, `Max`, `Ultra`; for an unknown tier
    /// `Max or Ultra` (the bare `max` that spans both Max plans) or the plan
    /// as stated; `null` with no plan.
    #[serde(default)]
    pub label: Option<String>,
    /// The plan string it was read from (`plan_tier`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_tier: Option<String>,
}

/// The `state` of [`AccountLimitEta`] (milestone AL44).
pub mod limit_eta_state {
    /// The projection reaches the limit before the reset, at `at_ms`.
    pub const EXHAUSTS_AT: &str = "exhausts_at";
    /// The projection reaches the limit at or after the reset.
    pub const NOT_BEFORE_RESET: &str = "not_before_reset";
    /// The window is depleted; limited until `at_ms`, its reset, when known.
    pub const LIMITED: &str = "limited";
    /// Nothing is used: no burn to project.
    pub const IDLE: &str = "idle";
    /// No share, or no reset time or length to place the window's start.
    pub const UNKNOWN: &str = "unknown";
}

/// One window's ETA to its limit (milestone AL44): with `u` its used share
/// and the window opened at `reset_at - length`, the burn since then reaches
/// the limit at `start + max(now - start, 1 min) / u`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitEta {
    /// `exhausts_at`, `not_before_reset`, `limited`, `idle` or `unknown`
    /// ([`limit_eta_state`]); a client reads a state it does not know as
    /// `unknown`.
    pub state: String,
    /// For `exhausts_at`, the projected exhaustion; for `limited`, the reset
    /// the limit holds until; `null` otherwise (and for a `limited` window
    /// with no reset time). Unix milliseconds.
    #[serde(default)]
    pub at_ms: Option<i64>,
}

/// The ETAs of an account's account-wide `rolling_5h` and `weekly` windows
/// (milestone AL44), what the dashboard shows beside each bar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitEtas {
    /// The account-wide `rolling_5h` window's; omitted without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling_5h: Option<AccountLimitEta>,
    /// The account-wide `weekly` window's; omitted without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<AccountLimitEta>,
}

/// One window's runway to rotation (`specs/Account-Limits-Dashboard.md`
/// AL-AREQ13): where the window stands if the fleet keeps using the account
/// at the rate of the last 30 minutes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountRunway {
    /// `exhausts_at`, `not_before_reset`, `limited`, `idle` or `unknown`
    /// ([`limit_eta_state`] spells the same five); a client reads a state it
    /// does not know as `unknown`.
    pub state: String,
    /// For `exhausts_at`, the projected exhaustion; for `limited`, the reset
    /// the limit holds until; `null` otherwise. Unix milliseconds.
    #[serde(default)]
    pub at_ms: Option<i64>,
    /// The fleet's burn rate of the window, in percentage points of the
    /// window per hour; `0` for `idle`, `null` while it is not known
    /// (`unknown`: fewer than two observations in 30 minutes).
    #[serde(default)]
    pub rate_pct_per_hour: Option<f64>,
}

/// The runways of an account's account-wide `rolling_5h` and `weekly`
/// windows and the window that binds (AL-AREQ13).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountRunways {
    /// The account-wide `rolling_5h` window's; omitted without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling_5h: Option<AccountRunway>,
    /// The account-wide `weekly` window's; omitted without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<AccountRunway>,
    /// `rolling_5h` or `weekly`: the window with the earliest `exhausts_at`;
    /// `null` when no window exhausts before it resets.
    #[serde(default)]
    pub binding: Option<String>,
}

/// One credential minted in an account (decision Q90): never a secret, only
/// its label, kind, holder, state and whether its secret is on the device
/// that answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountVaultCredential {
    /// The credential id (`c-` and 12 hex digits); empty for one an older
    /// release's entry implies.
    pub id: String,
    /// Its label, unique within the account.
    pub label: String,
    /// `non-reusable` (a rotating token family, one holder) or `reusable`.
    pub kind: String,
    /// The recorded credential kind (`rotating-token`, ...), when known.
    #[serde(default)]
    pub credential_kind: Option<String>,
    /// `active`, `retired` or `removed`.
    pub state: String,
    /// When it was minted (RFC 3339).
    #[serde(default)]
    pub minted_at: Option<String>,
    /// How (`sign-in`, `device-code`, `import`, `adoption`, `migration`, ...).
    #[serde(default)]
    pub minted_by: Option<String>,
    /// Its holder; `None` for a reusable credential.
    #[serde(default)]
    pub holder: Option<AccountVaultCredentialHolder>,
    /// The holder's last report; `None` for a reusable credential or before
    /// the first one.
    #[serde(default)]
    pub holder_state: Option<AccountVaultCredentialState>,
    /// Whether its secret is on the device that answers.
    pub secret_here: bool,
    /// Whether it is the credential that device would use.
    pub active_here: bool,
    /// `retired` when that device keeps a retired copy of it.
    #[serde(default)]
    pub local_copy: Option<String>,
    /// Whether the vault has its entry.
    pub in_vault: bool,
    /// Why the credential needs the operator: `account_identity_mismatch`
    /// (its own identity is another provider account than the account's) or
    /// `concurrent_creation` (recorded under a creation of the name made on
    /// another device before it saw the vault's entry); `None` normally.
    #[serde(default)]
    pub conflict: Option<String>,
    /// Whether it is a member of the account's pool (VAR-AREQ3; decisions
    /// Q124 and Q126 of `specs/Vault-Account-Credentials.md`): a
    /// non-reusable credential, active and recorded in the vault. A reusable
    /// credential (an API key, a setup token) never is. `false` from a
    /// server that predates the pool.
    #[serde(default)]
    pub pool_member: bool,
}

/// The holder of a non-reusable credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountVaultCredentialHolder {
    /// The holder's vault device id.
    pub device: String,
    /// The holder's own name for itself.
    #[serde(default)]
    pub device_name: Option<String>,
    /// Whether the holder is the device that answers.
    pub this_device: bool,
    /// `llm-proxy` (the remote LLM proxy serves it) or `device`.
    pub serves: String,
    /// `held` or `handover-pending`.
    pub custody: String,
    /// When custody started (RFC 3339).
    pub since: String,
    /// The device a pending handover comes from.
    #[serde(default)]
    pub handover_from: Option<String>,
}

/// A holder's last report of a credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountVaultCredentialState {
    /// `ok`, `refreshing`, `refresh_unavailable`, `needs_login`,
    /// `reuse_detected`, `secret_missing`, or a device-used login's registry
    /// status (`active`, `expired`, `error`).
    pub state: String,
    /// Since when (RFC 3339).
    pub since: String,
    /// When the holder reported it (RFC 3339).
    pub reported_at: String,
}

/// A refresh of an account in flight (milestone AL25): the stored reading
/// is served at once, and this says that a newer one is being read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountRefreshing {
    /// When it started (Unix milliseconds).
    pub started_at_ms: i64,
    /// The collector it runs, once it runs one (a manual refresh waiting
    /// for its turn names none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collector: Option<String>,
    /// What started it ([`refresh_trigger`]).
    pub trigger: String,
    /// The device that runs it (milestone AL39): a daemon fills its own, and
    /// the hub serves the newest refresh any device restated, with its
    /// device. Omitted by a server that predates it, and in a pushed
    /// `device_status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// The `trigger` of [`AccountRefreshing`] and of the refresh events
/// (milestone AL25).
pub mod refresh_trigger {
    /// A due collection of the adaptive schedule (`refresh-enabled`).
    pub const SCHEDULED: &str = "scheduled";
    /// A stale reading (`auto-refresh`).
    pub const STALE: &str = "stale";
    /// An operator's refresh.
    pub const MANUAL: &str = "manual";
}

/// One account's credentials at a glance (milestone AL4b;
/// `specs/Account-Limits-Dashboard.md` § "Credential summary"): the coding
/// agent's credential, the soft browser session and the hard factors, in the
/// terms of `specs/Credential-Automation.md` § "The Soft and Hard Credential
/// Model". Computed by [`AccountCredentialSummary::of`] from the account's
/// [`AccountCredentialFacts`], so the CLI, the WebUI and any REST client name
/// a credential the same way. Holds kinds, labels, device ids and
/// timestamps only: never a token, cookie or seed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountCredentialSummary {
    /// The credential the coding agent uses.
    pub agent_credential: AgentCredentialSummary,
    /// The soft browser session, if any device holds one.
    pub soft: SoftCredentialSummary,
    /// The hard credentials (second factors) enrolled for the account.
    pub hard: HardCredentialSummary,
    /// The `source` of the credential facts that supplied `plan_tier`
    /// (`credential_metadata`, `legacy_accounts_toml`, a collector's source
    /// such as `provider_api`); `null` when no facts state a plan.
    pub plan_tier_source: Option<String>,
}

/// The coding agent's credential, from the newest device's facts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentCredentialSummary {
    /// `api_key`, `setup_token`, `issued_token`, `oauth`, `oauth_reusable`
    /// or `browser_session`; `null` when the facts state no kind.
    pub kind: Option<String>,
    /// The plain name of `kind`: `API key`, `setup token`, `issued token`,
    /// `OAuth` (both OAuth kinds) or `browser session`.
    pub label: Option<String>,
    /// The device whose facts these are; `null` when there are none.
    pub device_id: Option<String>,
}

/// The soft browser session (cookies) of the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SoftCredentialSummary {
    /// Whether any device holds a browser session for the account.
    pub present: bool,
    /// The session's earliest relevant cookie expiry (Unix milliseconds);
    /// `null` when absent or not stated.
    pub expires_at_ms: Option<i64>,
    /// The device whose session this is (the newest that holds one).
    pub device_id: Option<String>,
}

/// The hard credentials (second factors) enrolled for the account, on any
/// device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct HardCredentialSummary {
    /// The distinct factor kinds, in the order `totp`, `passkey`, `email`,
    /// then any other kind alphabetically. An IMAP app password (the email
    /// login channel's fallback) counts as `email`.
    pub factor_kinds: Vec<String>,
    /// The number of distinct factors (by kind and label).
    pub factor_count: u32,
}

/// The `kind` of an [`AgentCredentialSummary`].
pub mod agent_credential_kind {
    /// A static API key (`static-key`).
    pub const API_KEY: &str = "api_key";
    /// A Claude `setup-token` (a `long-lived-issued-token` of `claude`).
    pub const SETUP_TOKEN: &str = "setup_token";
    /// Any other agent's long-lived issued token (a Cursor key, a Copilot
    /// PAT, a Codex `CODEX_ACCESS_TOKEN`).
    pub const ISSUED_TOKEN: &str = "issued_token";
    /// An OAuth login whose refresh token rotates (`rotating-token`).
    pub const OAUTH: &str = "oauth";
    /// An OAuth login whose refresh token is reused unchanged (Google's agy
    /// and Gemini CLI logins): a `long-lived-issued-token` that states an
    /// access-token expiry and no issued-token expiry.
    pub const OAUTH_REUSABLE: &str = "oauth_reusable";
    /// A browser cookie session (`browser-session`).
    pub const BROWSER_SESSION: &str = "browser_session";
}

impl AccountCredentialSummary {
    /// The summary of an account of `agent` with these per-device `facts`.
    ///
    /// - The agent credential is the newest device's (`observed_at_ms`),
    ///   as the CLI's CREDENTIAL column has always shown it.
    /// - The soft session is the newest device's that states a session
    ///   expiry or holds a `browser-session` credential, as `plan_tier` is
    ///   the newest that states a plan.
    /// - The hard factors are the union over every device: factors are
    ///   synced fleet-wide, and a device that has not materialized them
    ///   must not hide them.
    pub fn of(agent: &str, facts: &[AccountCredentialFacts]) -> Self {
        let newest = facts.iter().max_by_key(|facts| facts.observed_at_ms);
        let kind = newest.and_then(|facts| agent_credential_kind_of(agent, facts));
        let soft = facts
            .iter()
            .filter(|facts| {
                facts.session_expires_at_ms.is_some()
                    || facts.credential_kind.as_deref() == Some("browser-session")
            })
            .max_by_key(|facts| facts.observed_at_ms);
        let mut factors: Vec<(String, &str)> = facts
            .iter()
            .flat_map(|facts| facts.factors.iter())
            .map(|factor| (normalized_factor_kind(&factor.kind), factor.label.as_str()))
            .collect();
        factors.sort();
        factors.dedup();
        let mut factor_kinds: Vec<String> = factors.iter().map(|(kind, _)| kind.clone()).collect();
        factor_kinds.sort_by_key(|kind| (factor_kind_rank(kind), kind.clone()));
        factor_kinds.dedup();
        let plan_source = facts
            .iter()
            .filter(|facts| facts.plan_tier.is_some())
            .max_by_key(|facts| facts.observed_at_ms)
            .map(|facts| facts.source.clone());
        Self {
            agent_credential: AgentCredentialSummary {
                label: kind.map(|kind| agent_credential_label(kind).to_string()),
                kind: kind.map(str::to_string),
                device_id: newest.map(|facts| facts.device_id.clone()),
            },
            soft: SoftCredentialSummary {
                present: soft.is_some(),
                expires_at_ms: soft.and_then(|facts| facts.session_expires_at_ms),
                device_id: soft.map(|facts| facts.device_id.clone()),
            },
            hard: HardCredentialSummary {
                factor_kinds,
                factor_count: u32::try_from(factors.len()).unwrap_or(u32::MAX),
            },
            plan_tier_source: plan_source,
        }
    }
}

/// The [`AgentCredentialSummary::kind`] of `facts` for `agent`: the registry's
/// `credential_kind`, refined by the agent and the expiries the facts state
/// (`specs/Credential-Automation.md` § "Credential Kinds and Multi-Executor
/// Sync Strategy"). `None` for no kind or a kind this version does not know.
pub fn agent_credential_kind_of(
    agent: &str,
    facts: &AccountCredentialFacts,
) -> Option<&'static str> {
    use agent_credential_kind as kind;
    Some(match facts.credential_kind.as_deref()? {
        "static-key" => kind::API_KEY,
        "rotating-token" => kind::OAUTH,
        "browser-session" => kind::BROWSER_SESSION,
        "long-lived-issued-token" if agent == "claude" => kind::SETUP_TOKEN,
        // A Google OAuth login (agy, Gemini CLI) is classified long-lived
        // because its refresh token is reusable; what it states is the
        // hour-long access token's expiry, never an issued-token expiry
        // (`ah_credentials::account_limits::facts`, `place_telemetry_expiry`).
        "long-lived-issued-token"
            if facts.issued_token_expires_at_ms.is_none()
                && facts.access_expires_at_ms.is_some() =>
        {
            kind::OAUTH_REUSABLE
        }
        "long-lived-issued-token" => kind::ISSUED_TOKEN,
        _ => return None,
    })
}

/// The plain name of an [`AgentCredentialSummary::kind`].
pub fn agent_credential_label(kind: &str) -> &'static str {
    use agent_credential_kind as k;
    match kind {
        k::API_KEY => "API key",
        k::SETUP_TOKEN => "setup token",
        k::ISSUED_TOKEN => "issued token",
        k::OAUTH | k::OAUTH_REUSABLE => "OAuth",
        k::BROWSER_SESSION => "browser session",
        _ => "credential",
    }
}

/// A factor's kind as the summary names it: `totp`, `passkey`, `email` (an
/// email login channel, including the IMAP app password of its fallback),
/// or the stored kind, lowercased.
fn normalized_factor_kind(kind: &str) -> String {
    let kind = kind.trim().to_ascii_lowercase();
    if kind.contains("email") || kind.contains("imap") {
        "email".to_string()
    } else {
        kind
    }
}

fn factor_kind_rank(kind: &str) -> u8 {
    match kind {
        "totp" => 0,
        "passkey" => 1,
        "email" => 2,
        _ => 3,
    }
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
    /// The device daemon's synchronization with its server (milestone AL16);
    /// omitted by a server, by the CLI's offline reading, and by a daemon
    /// that predates AL16.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_status: Option<AccountLimitsSyncStatus>,
    /// Where the answer comes from (milestone AL40): the hub, or a marked
    /// local copy. Omitted only by a server that predates it; a client then
    /// reads the answer as `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<AccountLimitsView>,
}

/// The values of [`AccountLimitsView::origin`] (milestone AL40).
pub mod view_origin {
    /// The hub's answer.
    pub const HUB: &str = "hub";
    /// The hub is configured and could not be read: the device's local copy.
    pub const LOCAL_FALLBACK: &str = "local_fallback";
    /// The caller asked for the local copy (`?view=local`, `--local`).
    pub const LOCAL: &str = "local";
    /// No hub is configured: the device's local store.
    pub const LOCAL_ONLY: &str = "local_only";
}

/// The values of [`AccountLimitsView::reason`] (milestone AL40), a fixed
/// vocabulary: never response text.
pub mod view_reason {
    /// The hub could not be reached (connection refused, no route, DNS).
    pub const UNREACHABLE: &str = "unreachable";
    /// The hub did not answer within `hub-timeout`, or its stream was silent
    /// for 45 s.
    pub const TIMEOUT: &str = "timeout";
    /// The hub refused the credential (`401`, `403`), or the catalog entry
    /// the configuration names does not exist or has no usable credential.
    pub const REFUSED: &str = "refused";
    /// The hub failed (`5xx`), or its answer was larger than
    /// [`super::ACCOUNT_LIMITS_HUB_ANSWER_MAX_BYTES`].
    pub const UNAVAILABLE: &str = "unavailable";
    /// The catalog entry does not serve the account-limit routes (`404` on
    /// the list, `503`, or a `2xx` answer that is not the contract).
    pub const UNSUPPORTED: &str = "unsupported";
    /// The caller asked for the local copy.
    pub const FORCED_LOCAL: &str = "forced_local";
    /// No hub is configured.
    pub const NOT_CONFIGURED: &str = "not_configured";
    /// Milestone AL49: the hub's catalog entry names it by several addresses
    /// (`fallback_urls`, Self-Hosted-Fleet.md §3.10), and every one refused
    /// the connection (or answered `421`) within `hub-timeout`. A
    /// single-address entry says [`UNREACHABLE`] instead.
    pub const ALL_ADDRESSES_UNREACHABLE: &str = "all_addresses_unreachable";
    /// Milestone AL49: the hub's catalog entry names it by several
    /// addresses, and `hub-timeout` ran out before any of them answered. A
    /// single-address entry says [`TIMEOUT`] instead.
    pub const ALL_ADDRESSES_TIMEOUT: &str = "all_addresses_timeout";
}

/// The values of [`AccountLimitsView::scope`] (milestone AL40).
pub mod view_scope {
    /// The merged copy: this device's rows and every row the last pull
    /// brought from the hub.
    pub const FLEET: &str = "fleet";
    /// Only this device's own rows: the copy's last merge with the hub is
    /// older than `fallback-max-age`, or it never merged.
    pub const OWN_DEVICE: &str = "own_device";
}

/// Where an account limits answer comes from (milestone AL40;
/// `specs/Account-Limits-Dashboard.md` § "The `view` object"). Every list,
/// one-account answer, history answer and SSE `snapshot` carries one, and the
/// stream sends it as a `view` event whenever it changes. It names the hub by
/// its catalog name, never by its URL or credential.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsView {
    /// [`view_origin`]: `hub`, `local_fallback`, `local` or `local_only`.
    pub origin: String,
    /// The hub's `[servers.<name>]` catalog name, when one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<String>,
    /// `hub`: the hub's `now_ms`. Otherwise the last time the local copy
    /// merged the hub's rows, or `null` when it never has (Unix
    /// milliseconds).
    #[serde(default)]
    pub as_of_ms: Option<i64>,
    /// `local_fallback`: the first failure of the current outage (Unix
    /// milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_unreachable_since_ms: Option<i64>,
    /// [`view_reason`], for every origin but `hub`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// [`view_scope`], for `local_fallback` and `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl AccountLimitsView {
    /// The view a hub serves of its own store at `now_ms`; a hub-view reader
    /// adds the hub's catalog name.
    pub fn hub(now_ms: i64) -> Self {
        Self {
            origin: view_origin::HUB.to_string(),
            hub: None,
            as_of_ms: Some(now_ms),
            hub_unreachable_since_ms: None,
            reason: None,
            scope: None,
        }
    }

    /// Whether the answer is the hub's (every other origin is a local copy).
    pub fn is_hub(&self) -> bool {
        self.origin == view_origin::HUB
    }
}

/// `?view=` of the account limits read routes (milestone AL40). `local` asks
/// a device daemon for its local copy instead of the hub's view; it is
/// handled by the daemon and never forwarded to the hub. Any other value is
/// refused (`400`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams, utoipa::ToSchema))]
pub struct AccountLimitsViewQuery {
    /// `local`: this device's local copy, marked `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

/// The one value of [`AccountLimitsViewQuery::view`].
pub const ACCOUNT_LIMITS_VIEW_LOCAL: &str = "local";

/// SSE `refresh_pushed` (milestone AL40): after a manual refresh, the device
/// daemon woke its sync worker, and the push that carried the refresh's rows
/// was acknowledged by the hub (`acked: true`) or failed (`false`). Sent only
/// by a daemon with a hub configured; the refreshed reading then arrives as
/// the hub's `window_updated`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshPushed {
    /// The refresh ([`AccountLimitsRefreshAccepted::refresh_id`]).
    pub refresh_id: String,
    /// The account.
    pub account_id: String,
    /// Whether the hub acknowledged the push.
    pub acked: bool,
    /// The daemon's time of the event (Unix milliseconds).
    pub now_ms: i64,
}

/// Where a device daemon's merged view comes from (spec § Multi-device
/// synchronization, "Offline"; milestone AL16).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsSyncStatus {
    /// `local` (no `sync-server`: this device's data only), `connecting`
    /// (configured, no exchange yet), `connected` (the last exchange
    /// succeeded) or `unreachable` (the server could not be reached or
    /// refused the device since `unreachable_since_ms`).
    pub state: String,
    /// The `[servers.<name>]` catalog name of the server; omitted for
    /// `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The last successful exchange (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at_ms: Option<i64>,
    /// Since when the server has failed (Unix milliseconds); set for
    /// `unreachable` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreachable_since_ms: Option<i64>,
    /// Why, from a fixed vocabulary: `unreachable` (no connection),
    /// `refused` (an HTTP error status), `device_identity_required`,
    /// `not_configured` (the name is not in the catalog); with `connected`,
    /// `hub_partial` (milestone AL39: the server stores this device's windows
    /// but none of its credential facts, roster or device status, because it
    /// predates them). Never response text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Query of `GET /account-limits/sync/windows` (milestone AL16).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams, utoipa::ToSchema))]
pub struct AccountLimitsSyncWindowsQuery {
    /// Only rows written after this time (the server's Unix milliseconds;
    /// a pulling device sends the previous answer's `now_ms` less an
    /// overlap). All rows when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_since: Option<i64>,
}

/// One latest-window row as stored, for a pulling device (milestone AL16).
/// Unlike [`AccountLimitWindow`], which renders a window as shown at the
/// response time (a rolled-over window reads 0 % and `unknown`), it carries
/// the stored values, so a device merges exactly what the server merged. It
/// holds no token, cookie or response body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitSyncWindow {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The agent's canonical spelling.
    pub agent: String,
    /// Who enforces the limit.
    pub limit_provider: String,
    /// The window's period.
    pub window_kind: String,
    /// `""` for the account-wide window.
    pub scope: String,
    /// The provider's name for the window.
    pub label: Option<String>,
    /// Used share, 0-100, as observed.
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    pub used: Option<f64>,
    /// The limit in `unit`.
    pub limit_value: Option<f64>,
    /// The unit.
    pub unit: Option<String>,
    /// `ok`, `warning`, `limited` or `unknown`, as observed.
    pub status: String,
    /// Absolute reset time on the server's clock (Unix milliseconds).
    pub reset_at_ms: Option<i64>,
    /// Window length in seconds.
    pub window_seconds: Option<i64>,
    /// When it was observed, on the server's clock (Unix milliseconds).
    pub observed_at_ms: i64,
    /// The source.
    pub source: String,
    /// Header family or endpoint path, never a query string.
    pub source_detail: Option<String>,
    /// The device that observed it.
    pub device_id: String,
    /// The observation's ULID.
    pub observation_id: String,
    /// The observing device's `local_seq` of the observation, when the
    /// server's history holds it.
    pub local_seq: Option<i64>,
    /// When the server last wrote the row (its Unix milliseconds).
    pub updated_at_ms: i64,
}

/// `GET /account-limits/sync/windows` (milestone AL16).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsSyncWindows {
    /// The server's clock when it read the rows (Unix milliseconds).
    pub now_ms: i64,
    /// The rows written after `changed_since`.
    pub windows: Vec<AccountLimitSyncWindow>,
}

/// The most rows one `GET /account-limits/{account_id}/history` answers
/// (milestone AL18): a larger `limit` is refused with `400`, not clamped, so a
/// client never mistakes a silently shortened answer for the whole range.
pub const ACCOUNT_LIMIT_HISTORY_MAX_LIMIT: i64 = 5_000;

/// The `limit` of a history request that names none.
pub const ACCOUNT_LIMIT_HISTORY_DEFAULT_LIMIT: i64 = 1_000;

/// Query of `GET /account-limits/{account_id}/history` (milestone AL18).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams, utoipa::ToSchema))]
pub struct AccountLimitHistoryQuery {
    /// The window's period (`rolling_5h`, `weekly`, `daily`, `monthly`,
    /// `per_minute`, `credits`, `overage`, `other`). Required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_kind: Option<String>,
    /// The window's scope; the account-wide window (`""`) when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Only rows observed at or after this time (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    /// Only rows observed before this time (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// With `until_ms`: also the rows observed at `until_ms` whose
    /// `observation_id` sorts before this one. An older page is read with
    /// `until_ms` and `before_observation_id` set to the first row's
    /// `observed_at_ms` and `observation_id`, so rows that share that
    /// millisecond are neither skipped nor served twice. Refused (`400`)
    /// without `until_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_observation_id: Option<String>,
    /// At most this many rows, 1-5000 (default 1000): the newest of the
    /// range. A larger value is refused (`400`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

/// One history row of a window, as stored (milestone AL18): a reading at its
/// observation time, not rendered at the response time (no presumed reset).
/// It holds no token, cookie or response body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitHistoryRow {
    /// When it was observed (skew-corrected Unix milliseconds).
    pub observed_at_ms: i64,
    /// The provider's name for the window.
    pub label: Option<String>,
    /// Used share, 0-100, as observed.
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    pub used: Option<f64>,
    /// The limit in `unit`.
    pub limit_value: Option<f64>,
    /// The unit.
    pub unit: Option<String>,
    /// `ok`, `warning`, `limited` or `unknown`, as observed.
    pub status: String,
    /// Absolute reset time (Unix milliseconds).
    pub reset_at_ms: Option<i64>,
    /// Window length in seconds.
    pub window_seconds: Option<i64>,
    /// The source (`proxy_header`, `provider_api`, …).
    pub source: String,
    /// Header family or endpoint path, never a query string.
    pub source_detail: Option<String>,
    /// The device that observed it.
    pub device_id: String,
    /// The observation's ULID.
    pub observation_id: String,
    /// Whether it lay more than a minute in the future of the database that
    /// stored it (it never became the latest row).
    pub future_skew: bool,
}

/// `GET /account-limits/{account_id}/history` (milestone AL18).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitHistory {
    /// The server's clock when it read the rows (Unix milliseconds).
    pub now_ms: i64,
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The window's period.
    pub window_kind: String,
    /// The window's scope (`""` for account-wide).
    pub scope: String,
    /// The limit the rows were read with.
    pub limit: i64,
    /// Whether older rows of the range were left out by `limit`; read them
    /// with `until_ms` and `before_observation_id` set to the first row's
    /// `observed_at_ms` and `observation_id`.
    pub truncated: bool,
    /// Oldest first.
    pub rows: Vec<AccountLimitHistoryRow>,
    /// Where the answer comes from (milestone AL40); omitted only by a server
    /// that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<AccountLimitsView>,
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
    /// The account's 5-hour limit after the change (milestone AL48), for an
    /// `anthropic` account; omitted otherwise and by a server that predates
    /// it. A change of the 5-hour-limit state is sent as an event for one of
    /// the account's windows carrying it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour_limit: Option<AccountFiveHourLimit>,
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
    /// The account's subscription view after the change (AL31); omitted by a
    /// server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<AccountSubscriptionView>,
    /// The account's plan tier after the change (AL48), for an `anthropic`
    /// account; omitted otherwise and by a server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<AccountPlan>,
    /// The account's availability after the change.
    pub availability: AccountAvailability,
    /// Every device's facts, as now stored.
    pub credentials: Vec<AccountCredentialFacts>,
    /// The account's credential summary after the change (AL4b); omitted by
    /// a server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_summary: Option<AccountCredentialSummary>,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
}

// ---------------------------------------------------------------------------
// Manual refresh (milestone AL11)
// ---------------------------------------------------------------------------

/// The reasons and outcomes of a manual refresh, as `409 {reason}`, a
/// skipped account's `reason` and a `refresh_finished` `outcome` spell them.
/// Clients accept values not listed here (a later collector may add some).
pub mod refresh_reason {
    /// A collector was called and its reading recorded.
    pub const OK: &str = "ok";
    /// The collector is backing off (a provider `Retry-After`, a 429, a
    /// transport failure, a changed response shape) until `until_ms`.
    pub const BACKOFF: &str = "backoff";
    /// This device already made its calls to the provider host this minute;
    /// retry at `until_ms`.
    pub const HOST_CAP: &str = "host_cap";
    /// No collector supports the account: a Claude setup token, an API key,
    /// a ChatGPT login without its account id, a Gemini login with no Code
    /// Assist setup. With the `detail` `collectors_disabled`, a collector
    /// would support it but this device's configuration
    /// (`credentials.account-limits.collectors`) does not allow its class.
    pub const NO_COLLECTOR: &str = "no_collector";
    /// The account's access token has expired; the agent refreshes it the
    /// next time it runs (collectors never refresh a credential).
    pub const AWAITING_AGENT_REFRESH: &str = "awaiting_agent_refresh";
    /// The account's credential cannot be handed to a collector; `detail`
    /// says why (`credential_encrypted`, `credential_missing`, …).
    pub const CREDENTIAL_UNAVAILABLE: &str = "credential_unavailable";
    /// The provider refused the credential as signed out; refresh stops
    /// until the credential changes.
    pub const SIGNED_OUT: &str = "signed_out";
    /// The provider refused the credential (401/403); refresh stops until
    /// the credential changes.
    pub const INVALID: &str = "invalid";
    /// The provider asked the collector to wait (429, `Retry-After`).
    pub const THROTTLED: &str = "throttled";
    /// The provider's answer changed shape; the collector needs an update.
    pub const DRIFT: &str = "drift";
    /// The call failed (a transport failure or an unexpected status).
    pub const ERROR: &str = "error";
    /// The configuration could not be read.
    pub const SETTINGS_INVALID: &str = "settings_invalid";
    /// A refresh of the account is already running (a refresh of all
    /// accounts skips it).
    pub const IN_PROGRESS: &str = "in_progress";
}

/// Body of `POST /account-limits/{account_id}/refresh` and
/// `POST /account-limits/refresh`. Every field is optional, and an empty body
/// is the same as `{}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshRequest {
    /// Only these collector ids (`anthropic.oauth_usage`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collectors: Option<Vec<String>>,
    /// Allow the browser collectors. Reserved: no browser collector exists
    /// before milestone AL13, so it changes nothing yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_browser: Option<bool>,
}

/// An account a refresh of all accounts did not start, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshSkipped {
    /// The account.
    pub account_id: String,
    /// Why ([`refresh_reason`]).
    pub reason: String,
    /// When the reason ends (Unix milliseconds), when it has a known end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// A fixed detail code, when the reason has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `202` reply to a refresh POST: the refresh runs in the background, and
/// each account's `refresh_started` and `refresh_finished` events carry
/// `refresh_id`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshAccepted {
    /// The refresh's id. A POST for an account whose refresh is still running
    /// answers that refresh's id rather than starting another.
    pub refresh_id: String,
    /// The accounts being refreshed.
    pub accounts: Vec<String>,
    /// The accounts not refreshed, and why (a refresh of all accounts only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<AccountLimitsRefreshSkipped>,
}

/// `409` reply to `POST /account-limits/{account_id}/refresh`: nothing was
/// called.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshRefused {
    /// Why ([`refresh_reason`]).
    pub reason: String,
    /// When the reason ends (Unix milliseconds), when it has a known end.
    pub until_ms: Option<i64>,
    /// A fixed detail code, when the reason has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// SSE `refresh_started`: a manual refresh of `account_id` is starting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshStarted {
    /// The refresh ([`AccountLimitsRefreshAccepted::refresh_id`]); for an
    /// unattended refresh an id no POST answered.
    pub refresh_id: String,
    /// The account.
    pub account_id: String,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
    /// What started an unattended refresh ([`refresh_trigger`]; milestone
    /// AL25); omitted on a manual refresh's events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// The collector an unattended run calls (milestone AL26), so that a
    /// surface can say which path is refreshing; omitted on a manual
    /// refresh's events, whose path is chosen as it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collector: Option<String>,
}

/// SSE `refresh_finished`: a manual refresh of `account_id` has ended. Its
/// windows reach subscribers as `window_updated` events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshFinished {
    /// The refresh ([`AccountLimitsRefreshAccepted::refresh_id`]).
    pub refresh_id: String,
    /// The account.
    pub account_id: String,
    /// How it ended ([`refresh_reason`]: `ok`, or why it made no reading).
    pub outcome: String,
    /// The collector called, when one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collector: Option<String>,
    /// Windows recorded.
    pub windows: u32,
    /// When a refusal ends (Unix milliseconds), when it has a known end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    /// A fixed detail code, when the outcome has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
    /// What started an unattended refresh ([`refresh_trigger`]; milestone
    /// AL25); omitted on a manual refresh's events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
}

/// One path an account's refresh tried (milestone AL26;
/// `specs/Account-Limits-Dashboard.md` § "The fallback chain of an active
/// refresh", "The record of a refresh"). Identifiers and outcomes only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountRefreshAttempt {
    /// The collector (`anthropic.oauth_usage`, `browser_page`, …).
    pub collector: String,
    /// The source its readings carry: `provider_api`, `browser_page`,
    /// `agent_output`, or `proxy_header` (the setup-token probe).
    pub source: String,
    /// The call's outcome (`ok`, `error`, `drift`, `throttled`,
    /// `unsupported`, `signed_out`, `invalid`); for a path passed over, the
    /// outcome of its last run.
    pub outcome: String,
    /// The failure's fixed code (`status_5xx`, `timeout`, `no_usage_scope`,
    /// …), when it failed. Never a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// `false` for a path passed over because its last run failed and it is
    /// still backing off or stopped.
    pub called: bool,
}

/// The record of an account's refresh (milestone AL26): which paths it
/// tried, in order, and which one served. Kept in the device daemon's
/// memory: a restart forgets it. A hub has the records its devices pushed
/// (milestone AL39, [`AccountLimitsDeviceStatus`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLastRefresh {
    /// When it ended (Unix milliseconds).
    pub finished_at_ms: i64,
    /// What started it ([`refresh_trigger`]).
    pub trigger: String,
    /// The path that served the account; absent when none did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_by: Option<String>,
    /// The source the serving path's readings carry; absent when none
    /// served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// `ok` when a path served, otherwise the outcome of the last path
    /// called.
    pub outcome: String,
    /// Windows recorded.
    pub windows: u32,
    /// A path ran after another path of the chain failed, could not serve
    /// the account, or was passed over.
    pub fell_back: bool,
    /// The paths passed over, then the paths called, in order.
    pub attempts: Vec<AccountRefreshAttempt>,
    /// The device whose refresh this was (milestone AL39): a daemon fills its
    /// own, and the hub serves the newest record of any device, with its
    /// device. Omitted by a server that predates it, and in a pushed
    /// `device_status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// SSE `refresh_recorded` (milestone AL26): an account's refresh record
/// changed, after a refresh (scheduled, stale or manual) that called a path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRefreshRecorded {
    /// The account.
    pub account_id: String,
    /// Its last refresh.
    pub last_refresh: AccountLastRefresh,
    /// Its most recent refresh that fell back (this one, when it did), if
    /// any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fallback: Option<AccountLastRefresh>,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(device: &str, kind: Option<&str>, observed_at_ms: i64) -> AccountCredentialFacts {
        AccountCredentialFacts {
            device_id: device.into(),
            signed_in: "signed_in".into(),
            credential_kind: kind.map(str::to_string),
            access_expires_at_ms: None,
            refresh_expires_at_ms: None,
            issued_token_expires_at_ms: None,
            session_expires_at_ms: None,
            plan_tier: None,
            last_verified_at_ms: None,
            last_verify_result: None,
            refresh_urgency: None,
            factors: Vec::new(),
            observed_at_ms,
            source: "credential_metadata".into(),
        }
    }

    fn factor(kind: &str, label: &str) -> AccountCredentialFactor {
        AccountCredentialFactor {
            kind: kind.into(),
            label: label.into(),
            enrolled_at: 1,
        }
    }

    fn served_window(kind: &str, scope: &str, limit_value: Option<f64>) -> AccountLimitWindow {
        AccountLimitWindow {
            window_kind: kind.into(),
            scope: scope.into(),
            label: None,
            used_percent: None,
            used: None,
            limit_value,
            unit: Some(RESET_CREDITS_UNIT.into()),
            status: "ok".into(),
            reset_at_ms: None,
            window_seconds: None,
            observed_at_ms: 1_800_000_000_000,
            freshness: "stale".into(),
            source: "proxy_body".into(),
            source_detail: Some("/backend-api/wham/usage".into()),
            device_id: "dev-invented".into(),
        }
    }

    /// AL27: the banked resets are the `credits`/`reset_credits` row's
    /// count, 0 included, with its age, freshness, source and device; no
    /// such row (or a credits balance of another scope, or a count that is
    /// no whole number) is no banked resets at all.
    #[test]
    fn test_al27_reset_credits_are_read_from_the_banked_reset_row_only() {
        let codex =
            |windows: &[AccountLimitWindow]| AccountResetCredits::of("openai-chatgpt", windows);
        let banked = codex(&[
            served_window("credits", "", Some(12.5)),
            served_window("credits", RESET_CREDITS_SCOPE, Some(3.0)),
        ])
        .expect("the row is read");
        assert_eq!(
            banked,
            AccountResetCredits {
                available_count: 3,
                next_available_at_ms: None,
                window: None,
                observed_at_ms: 1_800_000_000_000,
                freshness: "stale".into(),
                source: "proxy_body".into(),
                device_id: "dev-invented".into(),
                confirmed: true,
                banked_count: None,
                expires_at_ms: None,
                expiring_window: None,
            }
        );
        assert_eq!(
            codex(&[served_window("credits", RESET_CREDITS_SCOPE, Some(0.0))])
                .map(|banked| banked.available_count),
            Some(0)
        );
        // Claude: the same form, with the next availability and the cleared
        // window, and its mapping unconfirmed (U).
        let mut claude_row = served_window("credits", RESET_CREDITS_SCOPE, Some(0.0));
        claude_row.reset_at_ms = Some(1_800_100_000_000);
        claude_row.label = Some("five_hour".into());
        let claude = AccountResetCredits::of("anthropic", &[claude_row]).expect("read");
        assert_eq!(claude.available_count, 0);
        assert_eq!(claude.next_available_at_ms, Some(1_800_100_000_000));
        assert_eq!(claude.window.as_deref(), Some("five_hour"));
        assert!(!claude.confirmed);
        for windows in [
            vec![],
            vec![served_window("credits", "", Some(3.0))],
            vec![served_window("other", RESET_CREDITS_SCOPE, Some(3.0))],
            vec![served_window("credits", RESET_CREDITS_SCOPE, None)],
            vec![served_window("credits", RESET_CREDITS_SCOPE, Some(-1.0))],
            vec![served_window("credits", RESET_CREDITS_SCOPE, Some(2.5))],
        ] {
            assert_eq!(codex(&windows), None, "{windows:?}");
        }
        // The field is omitted when absent and read back when present.
        let encoded = serde_json::to_value(&banked).expect("encode");
        assert_eq!(encoded["available_count"], 3);
        assert_eq!(
            serde_json::from_value::<AccountResetCredits>(encoded).expect("decode"),
            banked
        );
    }

    /// The account as a server that predates AL28 sends it: no `pacing`, no
    /// `created_at_ms`.
    fn pre_al28_account() -> serde_json::Value {
        serde_json::json!({
            "account_id": "claude:invented-a",
            "agent": "claude",
            "name": "invented-a",
            "limit_provider": "anthropic",
            "plan_tier": null,
            "signed_in": "signed_in",
            "availability": { "state": "now", "available_at_ms": null, "reason": null, "stale": false },
            "windows": [],
            "credentials": [],
            "collectors": [],
            "no_limit_source": false
        })
    }

    /// AL48: the 5-hour limit, the plan and the pacing basis are optional on
    /// the wire both ways. A pre-AL48 server's account decodes with none of
    /// them (read as `unknown`) and encodes without them; a current
    /// account's round-trips; and a client that predates AL48 (its pacing
    /// and window event types, as they were) reads a current answer, the new
    /// members ignored.
    #[test]
    fn test_al48_the_five_hour_limit_and_plan_round_trip_and_older_clients_ignore_them() {
        let older: AccountLimits =
            serde_json::from_value(pre_al28_account()).expect("an older server's account");
        assert_eq!(older.five_hour_limit, None);
        assert_eq!(older.plan, None);
        let encoded = serde_json::to_value(&older).expect("encode");
        assert!(encoded.get("five_hour_limit").is_none() && encoded.get("plan").is_none());

        let mut account = older.clone();
        account.five_hour_limit = Some(AccountFiveHourLimit {
            state: five_hour_limit_state::ABSENT.into(),
            reason: None,
            verified: Some(true),
            evidence: Some(AccountFiveHourEvidence {
                signal: "usage_api".into(),
                verdict: "absent".into(),
                source: "provider_api".into(),
                source_detail: Some("/api/oauth/usage".into()),
                observed_at_ms: 1_792_583_880_000,
                device_id: "dev-invented".into(),
            }),
        });
        account.plan = Some(AccountPlan {
            tier: "ultra".into(),
            label: Some("Ultra".into()),
            raw_tier: Some("max_20x".into()),
        });
        account.pacing = Some(AccountPacing {
            state: pacing_state::PACED.into(),
            score: Some(0.35),
            used_fraction: Some(0.1),
            expected_fraction: Some(2.0 / 7.0),
            depleted_window: None,
            nearest_reset_at_ms: Some(1_793_016_000_000),
            basis: Some("weekly".into()),
        });
        let encoded = serde_json::to_value(&account).expect("encode");
        assert_eq!(encoded["five_hour_limit"]["state"], "absent");
        assert_eq!(encoded["five_hour_limit"]["verified"], true);
        assert!(encoded["five_hour_limit"].get("reason").is_none());
        assert_eq!(
            encoded["five_hour_limit"]["evidence"]["signal"],
            "usage_api"
        );
        assert_eq!(encoded["plan"]["tier"], "ultra");
        assert_eq!(encoded["plan"]["label"], "Ultra");
        assert_eq!(encoded["pacing"]["basis"], "weekly");
        assert!(account.five_hour_limit.as_ref().is_some_and(AccountFiveHourLimit::is_absent));
        assert_eq!(
            serde_json::from_value::<AccountLimits>(encoded.clone()).expect("decode"),
            account
        );

        // A client that predates AL48: its own types, as they were.
        #[derive(Deserialize)]
        struct OlderPacing {
            state: String,
            score: Option<f64>,
        }
        #[derive(Deserialize)]
        struct OlderAccount {
            account_id: String,
            pacing: Option<OlderPacing>,
        }
        let older_client: OlderAccount = serde_json::from_value(encoded).expect("older client");
        assert_eq!(older_client.account_id, account.account_id);
        let pacing = older_client.pacing.expect("pacing");
        assert_eq!((pacing.state.as_str(), pacing.score), ("paced", Some(0.35)));

        // The window event and the credentials event carry them the same way.
        let event = serde_json::json!({
            "account_id": "claude:a", "now_ms": 1,
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "window": {"window_kind": "weekly", "scope": "", "label": null, "used_percent": 10.0,
                "used": null, "limit_value": null, "unit": null, "status": "ok",
                "reset_at_ms": null, "window_seconds": null, "observed_at_ms": 1,
                "freshness": "fresh", "source": "provider_api", "source_detail": null,
                "device_id": "d"},
            "five_hour_limit": {"state": "absent", "verified": true}
        });
        let update: AccountLimitWindowUpdated =
            serde_json::from_value(event.clone()).expect("event");
        assert!(update.five_hour_limit.as_ref().is_some_and(AccountFiveHourLimit::is_absent));
        let mut pre_al48 = event;
        pre_al48.as_object_mut().expect("object").remove("five_hour_limit");
        let update: AccountLimitWindowUpdated =
            serde_json::from_value(pre_al48).expect("a pre-AL48 event");
        assert_eq!(update.five_hour_limit, None);
    }

    #[test]
    fn test_al28_the_account_carries_its_pacing_and_age_and_reads_without_them() {
        // From an older server: both absent, and the account still decodes.
        let older: AccountLimits =
            serde_json::from_value(pre_al28_account()).expect("an older server's account");
        assert_eq!(older.pacing, None);
        assert_eq!(older.created_at_ms, None);
        // Absent fields stay off the wire rather than reading `null`.
        let encoded = serde_json::to_value(&older).expect("encode");
        assert!(encoded.get("pacing").is_none() && encoded.get("created_at_ms").is_none());

        // A paced account: every input of the score is carried.
        let mut account = older.clone();
        account.created_at_ms = Some(1_790_000_000_000);
        account.pacing = Some(AccountPacing {
            state: pacing_state::PACED.into(),
            score: Some(0.4),
            used_fraction: Some(0.2),
            expected_fraction: Some(0.5),
            depleted_window: None,
            nearest_reset_at_ms: Some(1_792_593_000_000),
            basis: None,
        });
        let encoded = serde_json::to_value(&account).expect("encode");
        assert_eq!(encoded["pacing"]["state"], "paced");
        assert_eq!(encoded["pacing"]["score"], 0.4);
        assert_eq!(encoded["pacing"]["used_fraction"], 0.2);
        assert_eq!(encoded["pacing"]["expected_fraction"], 0.5);
        assert_eq!(
            encoded["pacing"]["nearest_reset_at_ms"],
            1_792_593_000_000_i64
        );
        assert_eq!(encoded["created_at_ms"], 1_790_000_000_000_i64);
        assert_eq!(
            serde_json::from_value::<AccountLimits>(encoded).expect("decode"),
            account
        );

        // A depleted account is the +infinity of the order: no score (JSON has
        // no infinity), the state and the window that is depleted.
        account.pacing = Some(AccountPacing {
            state: pacing_state::DEPLETED.into(),
            score: None,
            used_fraction: Some(0.1),
            expected_fraction: Some(0.8),
            depleted_window: Some("weekly".into()),
            nearest_reset_at_ms: None,
            basis: None,
        });
        let encoded = serde_json::to_value(&account).expect("encode");
        assert_eq!(encoded["pacing"]["state"], "depleted");
        assert!(encoded["pacing"]["score"].is_null());
        assert_eq!(encoded["pacing"]["depleted_window"], "weekly");
        assert_eq!(
            serde_json::from_value::<AccountLimits>(encoded).expect("decode"),
            account
        );
    }

    #[test]
    fn test_al44_the_account_carries_its_limit_eta_and_reads_without_it() {
        // From a server that predates AL44: absent, and kept off the wire.
        let older: AccountLimits =
            serde_json::from_value(pre_al28_account()).expect("an older server's account");
        assert_eq!(older.limit_eta, None);
        let encoded = serde_json::to_value(&older).expect("encode");
        assert!(encoded.get("limit_eta").is_none());

        // A 5-hour window that runs out before its reset and a weekly window
        // that resets first; an absent window is left out, not `null`.
        let mut account = older.clone();
        account.limit_eta = Some(AccountLimitEtas {
            rolling_5h: Some(AccountLimitEta {
                state: limit_eta_state::EXHAUSTS_AT.into(),
                at_ms: Some(1_792_587_600_000),
            }),
            weekly: Some(AccountLimitEta {
                state: limit_eta_state::NOT_BEFORE_RESET.into(),
                at_ms: None,
            }),
        });
        let encoded = serde_json::to_value(&account).expect("encode");
        assert_eq!(encoded["limit_eta"]["rolling_5h"]["state"], "exhausts_at");
        assert_eq!(
            encoded["limit_eta"]["rolling_5h"]["at_ms"],
            1_792_587_600_000_i64
        );
        assert_eq!(encoded["limit_eta"]["weekly"]["state"], "not_before_reset");
        assert!(encoded["limit_eta"]["weekly"]["at_ms"].is_null());
        assert_eq!(
            serde_json::from_value::<AccountLimits>(encoded).expect("decode"),
            account
        );
        account.limit_eta = Some(AccountLimitEtas {
            rolling_5h: None,
            weekly: Some(AccountLimitEta {
                state: limit_eta_state::LIMITED.into(),
                at_ms: Some(1_792_600_000_000),
            }),
        });
        let encoded = serde_json::to_value(&account).expect("encode");
        assert!(encoded["limit_eta"].get("rolling_5h").is_none());
        assert_eq!(
            serde_json::from_value::<AccountLimits>(encoded).expect("decode"),
            account
        );
    }

    /// Each registry kind maps to one plain kind and label; a Claude
    /// long-lived token is a setup token, and a long-lived token that states
    /// only an access expiry is a Google OAuth login.
    #[test]
    fn agent_credential_kinds_follow_the_registry_kind_the_agent_and_the_expiries() {
        let kind = |agent: &str, facts: &AccountCredentialFacts| {
            let summary = AccountCredentialSummary::of(agent, std::slice::from_ref(facts));
            (
                summary.agent_credential.kind,
                summary.agent_credential.label,
            )
        };
        let some = |kind: &str, label: &str| (Some(kind.to_string()), Some(label.to_string()));
        assert_eq!(
            kind("claude", &facts("d", Some("static-key"), 1)),
            some("api_key", "API key")
        );
        assert_eq!(
            kind("claude", &facts("d", Some("long-lived-issued-token"), 1)),
            some("setup_token", "setup token")
        );
        assert_eq!(
            kind("cursor", &facts("d", Some("long-lived-issued-token"), 1)),
            some("issued_token", "issued token")
        );
        let mut google = facts("d", Some("long-lived-issued-token"), 1);
        google.access_expires_at_ms = Some(5);
        assert_eq!(kind("agy", &google), some("oauth_reusable", "OAuth"));
        google.issued_token_expires_at_ms = Some(9);
        assert_eq!(kind("agy", &google), some("issued_token", "issued token"));
        assert_eq!(
            kind("codex", &facts("d", Some("rotating-token"), 1)),
            some("oauth", "OAuth")
        );
        assert_eq!(
            kind("grok", &facts("d", Some("browser-session"), 1)),
            some("browser_session", "browser session")
        );
        assert_eq!(kind("claude", &facts("d", None, 1)), (None, None));
        assert_eq!(
            kind("claude", &facts("d", Some("future-kind"), 1)),
            (None, None)
        );
        let empty = AccountCredentialSummary::of("claude", &[]);
        assert_eq!(empty.agent_credential.device_id, None);
        assert!(!empty.soft.present);
        assert!(empty.hard.factor_kinds.is_empty());
        assert_eq!(empty.plan_tier_source, None);
    }

    /// The agent credential is the newest device's; the soft session is the
    /// newest that holds one; the hard factors are the union of every
    /// device's, deduplicated and in a fixed order; the plan's source is the
    /// newest facts that state a plan.
    #[test]
    fn the_summary_picks_newest_credential_newest_session_and_every_factor() {
        let mut laptop = facts("dev-laptop", Some("long-lived-issued-token"), 10);
        laptop.session_expires_at_ms = Some(900);
        laptop.plan_tier = Some("max".into());
        laptop.source = "legacy_accounts_toml".into();
        laptop.factors = vec![
            factor("passkey", "desk"),
            factor("totp", "phone"),
            factor("imap-app-password", "imap-app-password"),
        ];
        let mut server = facts("dev-server", Some("rotating-token"), 20);
        server.factors = vec![factor("totp", "phone"), factor("hardware-key", "hk")];
        let summary = AccountCredentialSummary::of("claude", &[laptop.clone(), server]);
        assert_eq!(summary.agent_credential.kind.as_deref(), Some("oauth"));
        assert_eq!(
            summary.agent_credential.device_id.as_deref(),
            Some("dev-server")
        );
        assert_eq!(
            summary.soft,
            SoftCredentialSummary {
                present: true,
                expires_at_ms: Some(900),
                device_id: Some("dev-laptop".into()),
            }
        );
        assert_eq!(
            summary.hard.factor_kinds,
            ["totp", "passkey", "email", "hardware-key"]
        );
        assert_eq!(summary.hard.factor_count, 4, "the shared TOTP counts once");
        assert_eq!(
            summary.plan_tier_source.as_deref(),
            Some("legacy_accounts_toml")
        );

        // A browser-session credential is a soft session even without a
        // stated expiry.
        let browser = facts("dev-b", Some("browser-session"), 1);
        let summary = AccountCredentialSummary::of("grok", &[browser]);
        assert!(summary.soft.present);
        assert_eq!(summary.soft.expires_at_ms, None);
        assert_eq!(summary.hard.factor_count, 0);
    }

    /// The summary is an optional addition: a list from a server that
    /// predates it still parses, and an account without one serializes
    /// exactly as before (no `credential_summary` key).
    #[test]
    fn the_credential_summary_is_optional_on_the_wire() {
        let account = serde_json::json!({
            "account_id": "claude:work-a", "agent": "claude", "name": "work-a",
            "limit_provider": "anthropic", "plan_tier": null, "signed_in": "unknown",
            "availability": {"state": "unknown", "available_at_ms": null,
                             "reason": "no_source", "stale": false},
            "windows": [], "credentials": [], "collectors": [],
            "no_limit_source": false
        });
        let parsed: AccountLimits = serde_json::from_value(account.clone()).expect("old shape");
        assert_eq!(parsed.credential_summary, None);
        assert_eq!(serde_json::to_value(&parsed).expect("serialize"), account);
        let update: AccountCredentialsUpdated = serde_json::from_value(serde_json::json!({
            "account_id": "claude:work-a", "signed_in": "unknown", "plan_tier": null,
            "availability": {"state": "unknown", "available_at_ms": null,
                             "reason": null, "stale": false},
            "credentials": [], "now_ms": 1
        }))
        .expect("old event shape");
        assert_eq!(update.credential_summary, None);
    }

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

/// The most observations one `POST /account-limits/observations:batch` may
/// carry (spec § Multi-device synchronization, "Batch payload").
pub const ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH: usize = 500;

/// Path of the ingest route, under `/api/v1` (milestone AL15).
pub const ACCOUNT_LIMIT_OBSERVATIONS_BATCH_PATH: &str = "/account-limits/observations:batch";

/// `POST /account-limits/observations:batch`: window observations from a
/// device or a proxy, in its `local_seq` order (milestone AL15), and from a
/// device daemon or an executor its credential facts, and from a device
/// daemon its roster and device status (milestone AL39), and from a proxy its
/// latest binding decisions (milestone EWS10).
///
/// The device that observed them is taken from the request's credential,
/// never from the payload, so an element has no `device_id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitObservationsBatch {
    /// The sender's clock when it sent the batch (Unix milliseconds); the
    /// server estimates the sender's clock skew from it.
    pub sent_at_ms: i64,
    /// At most [`ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH`] observations.
    pub observations: Vec<AccountLimitObservationUpload>,
    /// The sender's own latest rows that a repeated reading refreshed without
    /// a history row (deduplication keeps an unchanged reading out of history
    /// for ten minutes), so they have no `local_seq` of their own and are not
    /// among `observations` (milestone AL16 review). Their times are already
    /// on the server's clock: the sender corrected them by the skew the
    /// server acknowledged, so the server stores them as they are, by the
    /// merge key and in the latest row only. Each element's `local_seq` is
    /// that of the sender's newest history row of the window (at least 1),
    /// informational only; `reset_basis` is `absolute`. At most
    /// [`ACCOUNT_LIMIT_OBSERVATIONS_MAX_BATCH`]; empty, and left out, for
    /// every sender but a synchronizing device.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refreshed: Vec<AccountLimitObservationUpload>,
    /// The sender's own credential facts the hub has not acknowledged, at
    /// most [`ACCOUNT_LIMIT_FACTS_MAX_BATCH`] (milestone AL39;
    /// `specs/Account-Limits-Dashboard.md` § "Push: every collection point to
    /// the hub"). Each is stored as the latest facts of its account on the
    /// sender's device (taken from the credential) unless the stored facts
    /// win the facts' merge key, so a replay is a no-op. A device daemon and
    /// an enrolled executor send them; a proxy's batch carrying any is
    /// refused. Empty, and left out, otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<AccountCredentialFactsUpload>,
    /// The device daemon's registry accounts (milestone AL39): sent whole
    /// when they changed since the hub last acknowledged them and at least
    /// every ten minutes. The hub keeps the latest roster of each device and
    /// lists the union. Only a device daemon's credential sends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster: Option<AccountLimitsRoster>,
    /// The device daemon's collector state, in-flight refreshes and refresh
    /// records (milestone AL39), sent when they change. The hub keeps the
    /// latest of each device, no history. Only a device daemon's credential
    /// sends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_status: Option<AccountLimitsDeviceStatus>,
    /// The latest binding decision per account that the sending proxy host
    /// recorded since the hub last acknowledged its bindings (milestone EWS10;
    /// `specs/Account-Limits-Dashboard.md` § "Push: every collection point to
    /// the hub", "Bindings (EWS10 …)"; `specs/REST-Service/API.md` § Account
    /// Limits). Accepted **only** from a proxy credential: a batch from a
    /// device, an executor or any other sender that carries one is refused,
    /// the mirror image of `facts`. At most one element per account
    /// ([`Self::repeated_binding_account`]); the hub keeps one row per account
    /// and the newest `at_ms` wins against the stored row. At most
    /// [`ACCOUNT_LIMIT_BINDINGS_MAX_BATCH`]. A batch may carry bindings and
    /// no observations. Empty, and left out, otherwise, so a
    /// batch without bindings keeps the shape an older hub reads; an older hub
    /// ignores the member (the batch has no `deny_unknown_fields`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<AccountBindingUpload>,
}

impl AccountLimitObservationsBatch {
    /// The optional members (milestones AL39 and EWS10) this batch carries,
    /// in the spelling of [`AccountLimitObservationsAck::accepted`]. An empty
    /// `facts` or `bindings` list is not carried; an empty roster or status
    /// is (it states that the device has no accounts, or nothing running).
    pub fn carried_members(&self) -> Vec<&'static str> {
        let mut members = Vec::new();
        if !self.facts.is_empty() {
            members.push(batch_member::FACTS);
        }
        if self.roster.is_some() {
            members.push(batch_member::ROSTER);
        }
        if self.device_status.is_some() {
            members.push(batch_member::DEVICE_STATUS);
        }
        if !self.bindings.is_empty() {
            members.push(batch_member::BINDINGS);
        }
        members
    }

    /// The first account named by more than one element of
    /// [`Self::bindings`], or `None` when each account appears at most once
    /// (milestone EWS10).
    ///
    /// The specs allow "at most one element per account"
    /// (`specs/Account-Limits-Dashboard.md` § "Push: every collection point
    /// to the hub", "Bindings (EWS10 …)"), so a batch for which this returns
    /// `Some` is malformed and the hub refuses it whole, storing nothing,
    /// rather than picking one of the two: the sender keeps only its latest
    /// record per account, so a repeat is a sender defect to surface, not a
    /// conflict to settle. "The newest `at_ms` wins" applies between a valid
    /// element and the row the hub already stores.
    pub fn repeated_binding_account(&self) -> Option<&str> {
        let mut seen = std::collections::HashSet::with_capacity(self.bindings.len());
        self.bindings
            .iter()
            .map(|binding| binding.account_id.as_str())
            .find(|account_id| !seen.insert(*account_id))
    }
}

/// One element of [`AccountLimitObservationsBatch::bindings`] (milestone
/// EWS10; `specs/Account-Limits-Dashboard.md` § "Push: every collection point
/// to the hub", "Bindings (EWS10 …)"): an account id and the three members of
/// its latest binding, on the wire as
/// `{account_id, reason, reset_ordering_decided, at_ms}`. The account id is
/// the one the hub already holds; no account name or credential is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountBindingUpload {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// [`AccountLatestBinding::reason`].
    pub reason: String,
    /// [`AccountLatestBinding::reset_ordering_decided`].
    pub reset_ordering_decided: bool,
    /// [`AccountLatestBinding::at_ms`], on the proxy host's clock.
    pub at_ms: i64,
}

impl AccountBindingUpload {
    /// The binding without its account id, as the account-limits answer
    /// serves it in [`AccountLimits::latest_binding`].
    pub fn binding(&self) -> AccountLatestBinding {
        AccountLatestBinding {
            reason: self.reason.clone(),
            reset_ordering_decided: self.reset_ordering_decided,
            at_ms: self.at_ms,
        }
    }
}

/// The most credential-facts rows one batch may carry (milestone AL39).
pub const ACCOUNT_LIMIT_FACTS_MAX_BATCH: usize = 500;

/// The most binding elements one batch may carry (milestone EWS10), as many
/// as [`ACCOUNT_LIMIT_FACTS_MAX_BATCH`]: a proxy host with more unacknowledged
/// bindings sends them over several batches. A larger batch is refused `400`
/// and stores nothing.
pub const ACCOUNT_LIMIT_BINDINGS_MAX_BATCH: usize = 500;

/// The most accounts one roster may name (milestone AL39).
pub const ACCOUNT_LIMITS_ROSTER_MAX_ACCOUNTS: usize = 2_000;

/// The most entries each list of a pushed [`AccountLimitsDeviceStatus`] may
/// hold (milestone AL39): a device lists at most a roster's accounts, with a
/// few collectors each.
pub const ACCOUNT_LIMITS_DEVICE_STATUS_MAX_ENTRIES: usize = 10_000;

/// The names of the optional batch members, as
/// [`AccountLimitObservationsAck::accepted`] spells them (milestones AL39 and
/// EWS10).
pub mod batch_member {
    /// [`super::AccountLimitObservationsBatch::facts`].
    pub const FACTS: &str = "facts";
    /// [`super::AccountLimitObservationsBatch::roster`].
    pub const ROSTER: &str = "roster";
    /// [`super::AccountLimitObservationsBatch::device_status`].
    pub const DEVICE_STATUS: &str = "device_status";
    /// [`super::AccountLimitObservationsBatch::bindings`] (milestone EWS10).
    pub const BINDINGS: &str = "bindings";
}

/// One credential-facts row of a batch (milestone AL39): the fields of
/// [`AccountCredentialFacts`] without `device_id`, which the hub takes from
/// the sender's credential, with the account and the observation id the
/// facts' merge key compares. Kinds, times, a plan name and factor labels
/// only: never a token, cookie or seed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountCredentialFactsUpload {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The facts' ULID (26 Crockford base-32 characters): with
    /// `observed_at_ms` and `source`, what decides which of two facts rows of
    /// one device is the latest, so a replay is stored once.
    pub observation_id: String,
    /// `signed_in`, `signed_out`, `invalid` or `unknown`.
    pub signed_in: String,
    /// `static-key`, `long-lived-issued-token`, `rotating-token` or
    /// `browser-session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<String>,
    /// OAuth access-token expiry (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_expires_at_ms: Option<i64>,
    /// Refresh-token expiry, when the provider states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_expires_at_ms: Option<i64>,
    /// Long-lived issued token expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_token_expires_at_ms: Option<i64>,
    /// Earliest relevant cookie expiry of the browser session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_expires_at_ms: Option<i64>,
    /// The provider plan (`max`, `pro`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
    /// Last verification time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_at_ms: Option<i64>,
    /// `success`, `expired`, `invalid`, `error` or `skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verify_result: Option<String>,
    /// `none`, `rotation-due`, `expiry-re-login` or `reactive-invalidation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_urgency: Option<String>,
    /// Enrolled factors: kinds and labels, never a seed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub factors: Vec<AccountCredentialFactor>,
    /// When the facts were observed, as the sender stored them (Unix
    /// milliseconds). Stored as sent: facts are compared only with facts of
    /// the same device, on that device's clock (§ Merge rule).
    pub observed_at_ms: i64,
    /// Where they came from (`credential_metadata`, a collector's source, …).
    pub source: String,
}

/// A device daemon's registry accounts (milestone AL39): names and agents
/// only, never a credential.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRoster {
    /// At most [`ACCOUNT_LIMITS_ROSTER_MAX_ACCOUNTS`] accounts.
    pub accounts: Vec<AccountLimitsRosterAccount>,
}

/// One registry account of a [`AccountLimitsRoster`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsRosterAccount {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The agent's canonical spelling (`claude`, `codex`, …).
    pub agent: String,
    /// The registry name.
    pub name: String,
    /// When the account was added to the device's registry (Unix
    /// milliseconds), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
}

/// A device daemon's collector state, in-flight refreshes and refresh
/// records (milestone AL39), each entry naming its account. The hub stores
/// the latest per device and serves each entry with the device's id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsDeviceStatus {
    /// The device's `collectors[]` rows.
    #[serde(default)]
    pub collectors: Vec<AccountLimitsDeviceCollector>,
    /// The device's refreshes in flight. The hub serves them only while the
    /// device restates them: an entry not restated for two minutes is not
    /// served.
    #[serde(default)]
    pub refreshing: Vec<AccountLimitsDeviceRefreshing>,
    /// The device's last refresh (and last fallback) of each account.
    #[serde(default)]
    pub last_refresh: Vec<AccountLimitsDeviceRefreshRecord>,
}

/// One collector row of a [`AccountLimitsDeviceStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsDeviceCollector {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The row, as a daemon's list serves it.
    #[serde(flatten)]
    pub collector: AccountLimitCollector,
}

/// One in-flight refresh of a [`AccountLimitsDeviceStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsDeviceRefreshing {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The refresh, as a daemon's list serves it.
    #[serde(flatten)]
    pub refreshing: AccountRefreshing,
}

/// One account's refresh records in a [`AccountLimitsDeviceStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsDeviceRefreshRecord {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The account's last refresh on the device.
    pub last_refresh: AccountLastRefresh,
    /// Its most recent refresh that fell back, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fallback: Option<AccountLastRefresh>,
}

/// SSE `device_status_updated` (milestone AL39): a device's collector
/// state, in-flight refreshes or refresh records changed on the hub. A
/// client re-reads those accounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitsDeviceStatusUpdated {
    /// The device whose status changed.
    pub device_id: String,
    /// The accounts whose entries changed.
    pub accounts: Vec<String>,
    /// The server time of the event (Unix milliseconds).
    pub now_ms: i64,
}

/// One window observation of a batch: the window fields of
/// [`AccountLimitWindow`] as the observer recorded them, with its
/// `observation_id`, `local_seq`, raw observation time and reset basis. It
/// holds no token, cookie or response body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitObservationUpload {
    /// The observation's ULID (26 Crockford base-32 characters); a replayed
    /// id is stored once.
    pub observation_id: String,
    /// The sender's sequence number, strictly increasing per sender.
    pub local_seq: i64,
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The agent's canonical spelling (`claude`, `codex`, …).
    pub agent: String,
    /// Who enforces the limit (`anthropic`, `openai-chatgpt`, …).
    pub limit_provider: String,
    /// `rolling_5h`, `weekly`, `daily`, `monthly`, `per_minute`, `credits`,
    /// `overage` or `other`.
    pub window_kind: String,
    /// `""` for the account-wide window.
    #[serde(default)]
    pub scope: String,
    /// The provider's name for the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Used share, 0-100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    /// The limit in `unit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_value: Option<f64>,
    /// `messages`, `requests`, `tokens`, `credits`, `usd`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// `ok`, `warning`, `limited` or `unknown`.
    pub status: String,
    /// Absolute reset time (Unix milliseconds) on the sender's clock when
    /// `reset_basis` is `relative`, on the provider's otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    /// Window length in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<i64>,
    /// When the sender observed it, on its own clock (Unix milliseconds).
    pub observed_at_raw_ms: i64,
    /// `absolute` or `relative`.
    pub reset_basis: String,
    /// `proxy_header`, `proxy_body`, `provider_api`, …
    pub source: String,
    /// Header family or endpoint path, never a query string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_detail: Option<String>,
}

/// Reply to `POST /account-limits/observations:batch`, sent only after the
/// whole batch is committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitObservationsAck {
    /// The highest `local_seq` of the batch; every observation at or below
    /// it is stored (or was already). The sender drops them from its buffer.
    pub acked_through_seq: i64,
    /// The sender's current clock skew as the server estimates it (server
    /// clock minus sender clock, smoothed, in milliseconds).
    pub clock_skew_ms: i64,
    /// The optional members of the batch the hub stored ([`batch_member`]:
    /// `facts`, `roster`, `device_status`, milestone AL39; `bindings`,
    /// milestone EWS10). A hub older than AL39 ignores the members and names
    /// none, which a device reports as `sync_status.reason` `hub_partial`; a
    /// hub older than EWS10 does not name `bindings`, so a proxy host keeps
    /// them and sends them again. Empty, and left out, for a batch that
    /// carried none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted: Vec<String>,
}

/// [`AccountLimitObservationsConflict::reason`] of a batch refused because
/// the server already holds another observation of this device under one of
/// its `local_seq` numbers.
pub const ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT: &str = "local_seq_conflict";

/// Body of the `409` answer to `POST /account-limits/observations:batch`
/// when the server already stores a *different* observation of the sending
/// device under a `local_seq` the batch uses (milestone AL16 review). That
/// happens when the device lost its database (or restored an older copy)
/// and numbers its observations from 1 again. A replay of the same
/// observation is not a conflict: it is acknowledged and stored once.
///
/// Nothing of the batch is stored. The device renumbers its unacknowledged
/// observations above `resume_after_seq` and posts them again; without the
/// answer every later batch would fail on the same numbers, for good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AccountLimitObservationsConflict {
    /// [`ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT`].
    pub reason: String,
    /// The highest `local_seq` of this device the server holds or has
    /// acknowledged; the device numbers its observations above it.
    pub resume_after_seq: i64,
}

/// Environment variable carrying the session listener's `…/api/v1` base URL
/// to a sandboxed capture wrapper's limit recorder (sink (b), milestone
/// AL2c). The wrapper removes it from its agent's environment.
pub const ACCOUNT_LIMITS_INGEST_URL_ENV: &str = "AH_ACCOUNT_LIMITS_INGEST_URL";

/// Environment variable carrying the session capability token a sandboxed
/// capture wrapper posts its limit observations with (sink (b), milestone
/// AL2c). Never on a command line; the wrapper removes it from its agent's
/// environment.
pub const ACCOUNT_LIMITS_INGEST_TOKEN_ENV: &str = "AH_ACCOUNT_LIMITS_INGEST_TOKEN";

#[cfg(test)]
mod binding_tests {
    use super::*;

    fn upload(account_id: &str, at_ms: i64) -> AccountBindingUpload {
        AccountBindingUpload {
            account_id: account_id.to_string(),
            reason: "policy".to_string(),
            reset_ordering_decided: true,
            at_ms,
        }
    }

    fn batch(bindings: Vec<AccountBindingUpload>) -> AccountLimitObservationsBatch {
        AccountLimitObservationsBatch {
            sent_at_ms: 1,
            observations: Vec::new(),
            refreshed: Vec::new(),
            facts: Vec::new(),
            roster: None,
            device_status: None,
            bindings,
        }
    }

    /// EWS10: at most one element per account. A repeat is found whatever its
    /// position; distinct accounts, and an empty list, pass.
    #[test]
    fn a_repeated_account_in_bindings_is_found() {
        assert_eq!(batch(Vec::new()).repeated_binding_account(), None);
        assert_eq!(
            batch(vec![
                upload("claude:account-A", 1),
                upload("claude:account-B", 2)
            ])
            .repeated_binding_account(),
            None
        );
        assert_eq!(
            batch(vec![
                upload("claude:account-A", 1),
                upload("claude:account-B", 2),
                upload("claude:account-A", 3),
            ])
            .repeated_binding_account(),
            Some("claude:account-A")
        );
    }

    /// EWS10: a batch names `bindings` among its carried members only when it
    /// holds at least one, so the ack acknowledges exactly what was sent.
    #[test]
    fn bindings_are_a_carried_member_only_when_present() {
        assert!(batch(Vec::new()).carried_members().is_empty());
        assert_eq!(
            batch(vec![upload("claude:account-A", 1)]).carried_members(),
            [batch_member::BINDINGS]
        );
    }
}
