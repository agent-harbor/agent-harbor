// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account-limits wire types as they stood BEFORE milestone EWS10
//! (`milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`), for the
//! mixed-version tests (`test_binding_fields_round_trip_and_an_old_payload_parses`
//! here, `test_mixed_version_matrix_degrades_silently` in
//! `crates/ah-account-limits-hub/tests`). That milestone's `allowed_mocks`
//! says "the old shapes are the committed pre-change fixtures, not rebuilt from
//! the new types": these are those fixtures.
//!
//! Copied VERBATIM from `crates/ah-rest-api-contract/src/account_limits.rs` at
//! commit 3aed2cd686 (before `bindings` and `latest_binding` were added), with
//! three mechanical deviations and no other change:
//!
//! 1. each `#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]` line is
//!    removed (it affects the OpenAPI document only, never serde, and a crate
//!    including this file need not have a `utoipa` feature);
//! 2. the element types the structs name, unchanged by EWS10, are imported
//!    from the current `ah_rest_api_contract` (the `use` below);
//! 3. this header and the `#![allow(dead_code)]` / `#![allow(rustdoc::all)]`
//!    lines are added, because an includer uses only part of it and the
//!    doc links point into the contract crate.
//!
//! Include it with `#[path = ".../tests/fixtures/ews10-pre-change/old_types.rs"] mod old_types;`.
//! Never edit the struct bodies: they are the old hub's and the old client's
//! types.

#![allow(dead_code)]
#![allow(rustdoc::all)]

use ah_rest_api_contract::{
    AccountAvailability, AccountCredentialFacts, AccountCredentialFactsUpload,
    AccountCredentialSummary, AccountFiveHourLimit, AccountLastRefresh, AccountLimitCollector,
    AccountLimitEtas, AccountLimitObservationUpload, AccountLimitWindow, AccountLimitsDeviceStatus,
    AccountLimitsRoster, AccountLimitsSyncStatus, AccountLimitsView, AccountPacing, AccountPlan,
    AccountRefreshing, AccountResetCredits, AccountRunways, AccountSubscriptionView,
    AccountVaultCredential,
};
use serde::{Deserialize, Serialize};

/// One account's limits, as of the response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

/// `GET /account-limits` and the SSE `snapshot` event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

/// `POST /account-limits/observations:batch`: window observations from a
/// device or a proxy, in its `local_seq` order (milestone AL15), and from a
/// device daemon or an executor its credential facts, and from a device
/// daemon its roster and device status (milestone AL39).
///
/// The device that observed them is taken from the request's credential,
/// never from the payload, so an element has no `device_id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
}

impl AccountLimitObservationsBatch {
    /// The optional members (milestone AL39) this batch carries, in the
    /// spelling of [`AccountLimitObservationsAck::accepted`]. An empty
    /// `facts` list is not carried; an empty roster or status is (it states
    /// that the device has no accounts, or nothing running).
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
        members
    }
}

/// The names of the optional batch members, as
/// [`AccountLimitObservationsAck::accepted`] spells them (milestone AL39).
pub mod batch_member {
    /// [`super::AccountLimitObservationsBatch::facts`].
    pub const FACTS: &str = "facts";
    /// [`super::AccountLimitObservationsBatch::roster`].
    pub const ROSTER: &str = "roster";
    /// [`super::AccountLimitObservationsBatch::device_status`].
    pub const DEVICE_STATUS: &str = "device_status";
}
