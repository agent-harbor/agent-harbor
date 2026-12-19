// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account health: when provider `401`s mark an account **unhealthy**
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` § Account health,
//! decision Q95).
//!
//! The operator's rule: a `401` from the provider that **persists for a few
//! minutes**, or one **independently confirmed through a second channel**
//! (the provider's account page, where Credential-Automation can drive it),
//! is a reason to mark the account unhealthy and switch sessions to another
//! account. A single transient `401` is not.
//!
//! The state machine, per account (`<agent>:<name>`, the account's own
//! agent, as the limit book keys it):
//!
//! ```text
//!            401                 401s spanning >= window (>= min count),
//! healthy ---------> suspect --- or second channel "confirmed" ---> unhealthy
//!    ^                 |  |                                            |
//!    |   success,      |  | no 401 within the window of the last one   |
//!    +-- verified -----+  +-----> (lapsed: healthy again)              |
//!    +----------------- success, verified (re-auth, new login) --------+
//! ```
//!
//! - **suspect**: the first `401` of an episode. Records when it began, how
//!   many `401`s came, the last one's class (the provider's error code, never
//!   its message) and the settings in effect. A suspect account stays
//!   selectable and keeps its sessions.
//! - **unhealthy**: `401`s still come at least [`HealthSettings::window`]
//!   after the first one, at least [`HealthSettings::min_failures`] of them,
//!   with no gap longer than the window between two of them and no success
//!   in between; or the second channel confirmed the failure. The proxy
//!   excludes an unhealthy account from selection and moves sessions off it.
//! - **recovery**: a successful answer with the account's credential, or a
//!   successful verification recorded in the registry after the episode
//!   began (`ah credentials verify`, a re-authentication or a new login that
//!   verifies). A suspect episode also **lapses** when no `401` follows the
//!   last one within the window.
//! - **the organization refusal** ([`is_organization_refusal`]): a `401` or
//!   `403` saying the account's organization does not allow its
//!   subscription login marks the account unhealthy on its **first**
//!   occurrence ([`AccountHealthBook::record_organization_refusal`]). It is
//!   an organization admin's setting, not a transient fault, so neither the
//!   window nor a retry can tell anything more. Someone outside the fleet
//!   has to act: only a verification after the mark, or the proxy's own
//!   re-check (below), ends it, never a successful answer to another
//!   endpoint, which the account's profile and usage endpoints keep giving.
//! - **the re-check** (RLP-AREQ7, `specs/Remote-LLM-Proxy-Account-Selection.md`
//!   § Tracking a refusal to its resolution): the outside cause of that
//!   refusal ends at a time nobody tells the proxy, so the proxy re-checks
//!   the account with one minimal inference request per interval
//!   ([`HealthSettings::recheck_interval`]) and reports what it found to
//!   [`AccountHealthBook::record_recheck`]: `restored` ends the mark with the
//!   recovery cause [`RecoveryCause::Recheck`]; `refused` and `inconclusive`
//!   leave it. The record keeps the count and the last outcome, and an ended
//!   refusal episode is kept [`ORGANIZATION_REFUSAL_RECORD_KEPT_FOR`] (30
//!   days; other ended episodes [`RESOLVED_RECORD_KEPT_FOR`]) so the operator
//!   sees how it was resolved.
//!
//! The module is pure: every transition takes `now_ms`, so the rules are
//! unit-tested without waiting. [`health_now_ms`] is the clock the proxy
//! passes in; in a `test-support` build only, a test may move it
//! ([`TEST_CLOCK_OFFSET_FILE_ENV`]).
//!
//! The proxy persists its records in its store as [`ACCOUNT_HEALTH_FILE`]
//! (one writer, the proxy; mode `0600`, replaced atomically), which
//! `ah credentials status` on the proxy host reads to show the state and its
//! evidence. The file carries account ids, times, counts, error codes and
//! the second channel's outcome: never a secret, never a response body.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The default persistence window: how long `401`s must keep coming
/// ("a few minutes", decision Q95).
pub const DEFAULT_PERSISTENCE_WINDOW: Duration = Duration::from_secs(3 * 60);

/// The shortest configurable persistence window: shorter would let a burst
/// of retries of one transient fault mark an account.
pub const MIN_PERSISTENCE_WINDOW: Duration = Duration::from_secs(30);

/// The longest configurable persistence window.
pub const MAX_PERSISTENCE_WINDOW: Duration = Duration::from_secs(60 * 60);

/// The default and smallest number of `401`s that mark an account: one
/// `401` alone never does.
pub const DEFAULT_MIN_AUTH_FAILURES: u32 = 2;

/// How long a record of a recovered or lapsed episode is kept (and shown by
/// `ah credentials status`) after its last event.
pub const RESOLVED_RECORD_KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// How long the record of an ended organization-refusal episode is kept
/// after it ended (RLP-AREQ7): long enough for the operator to see when and
/// how the refusal was resolved.
pub const ORGANIZATION_REFUSAL_RECORD_KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The default interval between the re-checks of an account its
/// organization refuses (`organization-refusal-recheck-interval` of
/// `[credentials.switching]`).
pub const DEFAULT_RECHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The shortest configurable re-check interval: the re-check that finds an
/// account restored spends a request of the account's quota.
pub const MIN_RECHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The longest configurable re-check interval: a restored account is
/// selectable again within a day.
pub const MAX_RECHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// The health file's name in the proxy's store.
pub const ACCOUNT_HEALTH_FILE: &str = "account-health.json";

/// The health file's `format`.
pub const ACCOUNT_HEALTH_FORMAT: &str = "ah-account-health/v1";

/// The device store's file of the organization refusals local launches met
/// (`specs/Credentials-Management.md` § Accounts their organization
/// refuses), in the [`ACCOUNT_HEALTH_FORMAT`]. Kept apart from
/// [`ACCOUNT_HEALTH_FILE`], which the remote proxy rewrites whole from its
/// memory and would drop a record another process added.
pub const LAUNCH_ACCOUNT_HEALTH_FILE: &str = "launch-account-health.json";

/// Longest failure class kept (the provider's error code, sanitized).
const MAX_FAILURE_CLASS_LEN: usize = 64;

/// The failure class of a `401` whose body names no error code.
pub const UNCLASSIFIED_FAILURE: &str = "http_401";

/// The failure class of the organization refusal, as Claude Code names the
/// error it shows for it.
pub const ORGANIZATION_REFUSED_CLASS: &str = "oauth_org_not_allowed";

/// What Anthropic answers, on a `401` or a `403`, to a subscription login
/// of an organization whose admin turned off Claude Code's subscription
/// access, lowercased. Claude Code 2.1 matches this phrase (its
/// `oauth_org_not_allowed` error) and shows a Team or Enterprise login
/// "Your organization has disabled Claude subscription access for Claude
/// Code · Use an Anthropic API key instead, or ask your admin to enable
/// access".
pub const ORGANIZATION_REFUSAL_PHRASE: &str =
    "oauth authentication is currently not allowed for this organization";

/// The thresholds of the rule (`[credentials.switching]`
/// `auth-failure-persists-for` and `auth-failure-min-count` of the proxy
/// host's configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthSettings {
    /// How long `401`s must keep coming, first to last.
    pub window: Duration,
    /// The fewest `401`s across the window.
    pub min_failures: u32,
    /// How often an account its organization refuses is re-checked
    /// (RLP-AREQ7).
    pub recheck_interval: Duration,
}

impl Default for HealthSettings {
    fn default() -> Self {
        Self {
            window: DEFAULT_PERSISTENCE_WINDOW,
            min_failures: DEFAULT_MIN_AUTH_FAILURES,
            recheck_interval: DEFAULT_RECHECK_INTERVAL,
        }
    }
}

impl HealthSettings {
    /// Settings from the configured values (absent: the defaults), clamped
    /// to the allowed ranges: the window to
    /// [`MIN_PERSISTENCE_WINDOW`]-[`MAX_PERSISTENCE_WINDOW`], the count to at
    /// least [`DEFAULT_MIN_AUTH_FAILURES`].
    pub fn from_config(window: Option<Duration>, min_failures: Option<u32>) -> Self {
        Self {
            window: window
                .unwrap_or(DEFAULT_PERSISTENCE_WINDOW)
                .clamp(MIN_PERSISTENCE_WINDOW, MAX_PERSISTENCE_WINDOW),
            min_failures: min_failures
                .unwrap_or(DEFAULT_MIN_AUTH_FAILURES)
                .max(DEFAULT_MIN_AUTH_FAILURES),
            recheck_interval: DEFAULT_RECHECK_INTERVAL,
        }
    }

    /// These settings with the configured re-check interval (absent: the
    /// default), clamped to [`MIN_RECHECK_INTERVAL`]-[`MAX_RECHECK_INTERVAL`].
    pub fn with_recheck_interval(self, interval: Option<Duration>) -> Self {
        Self {
            recheck_interval: interval
                .unwrap_or(DEFAULT_RECHECK_INTERVAL)
                .clamp(MIN_RECHECK_INTERVAL, MAX_RECHECK_INTERVAL),
            ..self
        }
    }

    /// The re-check interval in milliseconds.
    pub fn recheck_interval_ms(&self) -> i64 {
        i64::try_from(self.recheck_interval.as_millis()).unwrap_or(i64::MAX)
    }

    /// The window in milliseconds.
    pub fn window_ms(&self) -> i64 {
        i64::try_from(self.window.as_millis()).unwrap_or(i64::MAX)
    }
}

/// An account's health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// No open `401` episode.
    Healthy,
    /// A `401` episode that has not (yet) met the rule.
    Suspect,
    /// The rule is met: sessions move off the account.
    Unhealthy,
}

impl HealthState {
    /// The wire and display spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Suspect => "suspect",
            Self::Unhealthy => "unhealthy",
        }
    }
}

/// Why an account was marked unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnhealthyCause {
    /// `401`s persisted across the window.
    Persisted,
    /// The second channel confirmed the failure.
    SecondChannelConfirmed,
    /// The provider said the account's organization does not allow its
    /// subscription login ([`is_organization_refusal`]): an operator has to
    /// act (the organization's admin, or the account removed).
    OrganizationRefused,
    /// A cause a later build wrote, read by this one: the account stays
    /// unhealthy as recorded, and the rest of the file is still read.
    #[serde(other)]
    Unrecognised,
}

impl UnhealthyCause {
    /// The wire and display spelling (the `cause` label of the
    /// `account_health_cause` metric).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Persisted => "persisted",
            Self::SecondChannelConfirmed => "second_channel_confirmed",
            Self::OrganizationRefused => "organization_refused",
            Self::Unrecognised => "unrecognised",
        }
    }
}

/// What a second-channel check found
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` § The second channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecondChannelOutcome {
    /// The provider's account page shows the account cannot be used with
    /// this credential (suspended, disabled, the credential revoked or no
    /// longer listed).
    Confirmed,
    /// The page shows the account in use and the credential listed.
    Denied,
    /// No check could be made: no automation for the provider, no synced
    /// browser session (a sign-in would be needed, which a check never
    /// does), or the page could not be read.
    Unavailable,
}

impl SecondChannelOutcome {
    /// The wire and display spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
        }
    }
}

/// The evidence of one second-channel check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecondChannelResult {
    /// What it found.
    pub outcome: SecondChannelOutcome,
    /// When it finished (Unix ms, the proxy's health clock).
    pub at_ms: i64,
    /// How it was made: a fixed name (`account_page`, or `none` when no
    /// check exists for the provider).
    pub method: String,
    /// A short, secret-free explanation (`no account-page automation for
    /// anthropic`, `the page shows the key revoked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl SecondChannelResult {
    /// The result recorded when no check exists for the account's provider:
    /// the persistence rule alone applies.
    pub fn unavailable(at_ms: i64, detail: impl Into<String>) -> Self {
        Self {
            outcome: SecondChannelOutcome::Unavailable,
            at_ms,
            method: "none".to_string(),
            detail: Some(detail.into()),
        }
    }
}

/// How an episode ended without (or after) a mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryCause {
    /// A successful answer with the account's credential.
    Success,
    /// A successful verification recorded in the registry after the episode
    /// began (`ah credentials verify`, a re-authentication, a new login).
    Verified,
    /// The proxy's own re-check of an account its organization refused found
    /// inference served again (RLP-AREQ7).
    Recheck,
    /// A cause a later build wrote, read by this one.
    #[serde(other)]
    Unrecognised,
}

impl RecoveryCause {
    /// The wire and display spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Verified => "verified",
            Self::Recheck => "recheck",
            Self::Unrecognised => "unrecognised",
        }
    }
}

/// What one re-check of an account its organization refuses found
/// (RLP-AREQ7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecheckOutcome {
    /// The provider still refuses the account (the organization refusal).
    Refused,
    /// The provider served the account, or answered it with a limit: the
    /// access is back.
    Restored,
    /// The check proved nothing (another status, a timeout, a credential the
    /// proxy could not load).
    Inconclusive,
    /// An outcome a later build wrote, read by this one.
    #[serde(other)]
    Unrecognised,
}

impl RecheckOutcome {
    /// The wire and display spelling (the `outcome` label of the
    /// `account_refusal_rechecks_total` metric).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Restored => "restored",
            Self::Inconclusive => "inconclusive",
            Self::Unrecognised => "unrecognised",
        }
    }
}

/// The end of an episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    /// What ended it.
    pub cause: RecoveryCause,
    /// When (Unix ms).
    pub at_ms: i64,
}

/// One account's health and the evidence behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHealthRecord {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The state at the last event. A reader uses
    /// [`AccountHealthRecord::state_at`], which also applies the lapse.
    pub state: HealthState,
    /// The first `401` of the episode (Unix ms).
    pub first_failure_at_ms: i64,
    /// The latest `401` of the episode (Unix ms).
    pub last_failure_at_ms: i64,
    /// The `401`s of the episode.
    pub failures: u32,
    /// The latest `401`'s class: the provider's error code
    /// (`authentication_error`, `invalid_api_key`, `UNAUTHENTICATED`, ...) or
    /// [`UNCLASSIFIED_FAILURE`].
    pub failure_class: String,
    /// The persistence window in effect (ms).
    pub window_ms: i64,
    /// The minimum count in effect.
    pub min_failures: u32,
    /// When the account was marked unhealthy (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unhealthy_at_ms: Option<i64>,
    /// Why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<UnhealthyCause>,
    /// The latest second-channel check of the episode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_channel: Option<SecondChannelResult>,
    /// How the episode ended, once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<Recovery>,
    /// When the account was first refused by its organization in this
    /// episode (Unix ms). [`Self::unhealthy_at_ms`] moves with every later
    /// refusal (a verification must postdate the latest one), so "refused
    /// since" is kept apart. Absent in a record from before RLP-AREQ7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_since_ms: Option<i64>,
    /// When the next re-check is due (Unix ms): the first interval after the
    /// mark, then the interval after each check. Set by the proxy that
    /// schedules the checks; `ah credentials status` shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_recheck_at_ms: Option<i64>,
    /// The re-checks of the episode.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rechecks: u32,
    /// When the last re-check finished (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recheck_at_ms: Option<i64>,
    /// What it found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recheck_outcome: Option<RecheckOutcome>,
    /// The provider's error code or the HTTP status of the last re-check, or
    /// the reason the proxy could not make it: never a response body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recheck_detail: Option<String>,
    /// Fields a later build wrote: kept when this build rewrites the record,
    /// so an older proxy never drops what a newer one recorded.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl AccountHealthRecord {
    fn open(account_id: &str, class: String, now_ms: i64, settings: &HealthSettings) -> Self {
        Self {
            account_id: account_id.to_string(),
            state: HealthState::Suspect,
            first_failure_at_ms: now_ms,
            last_failure_at_ms: now_ms,
            failures: 1,
            failure_class: class,
            window_ms: settings.window_ms(),
            min_failures: settings.min_failures,
            unhealthy_at_ms: None,
            cause: None,
            second_channel: None,
            recovered: None,
            refused_since_ms: None,
            next_recheck_at_ms: None,
            rechecks: 0,
            last_recheck_at_ms: None,
            last_recheck_outcome: None,
            last_recheck_detail: None,
            extra: BTreeMap::new(),
        }
    }

    /// The state at `now_ms`: a suspect episode whose last `401` is more than
    /// its window ago has lapsed (healthy). Unhealthy holds until recovery.
    pub fn state_at(&self, now_ms: i64) -> HealthState {
        match self.state {
            HealthState::Suspect if self.lapsed_at(now_ms) => HealthState::Healthy,
            state => state,
        }
    }

    /// Whether this suspect episode lapsed by `now_ms`.
    pub fn lapsed_at(&self, now_ms: i64) -> bool {
        self.state == HealthState::Suspect
            && now_ms.saturating_sub(self.last_failure_at_ms) > self.window_ms
    }

    /// Whether the account is unhealthy because its organization refused it:
    /// a cause outside the fleet. A successful answer to another endpoint
    /// does not clear it; only a verification after the latest refusal, or
    /// the proxy's own re-check (RLP-AREQ7), does.
    pub fn needs_operator(&self) -> bool {
        self.state == HealthState::Unhealthy
            && self.cause == Some(UnhealthyCause::OrganizationRefused)
    }

    /// Whether a successful verification at `verified_at_ms` ends this
    /// organization refusal: it must postdate the latest refusal (the mark's
    /// time), as [`AccountHealthBook::record_verified`] requires. `false`
    /// for a record that is not a refusal in force.
    pub fn refusal_ended_by_verification(&self, verified_at_ms: i64) -> bool {
        self.needs_operator()
            && verified_at_ms > self.unhealthy_at_ms.unwrap_or(self.first_failure_at_ms)
    }

    /// When this organization refusal began (Unix ms): the first refusal of
    /// the episode. A record from before [`Self::refused_since_ms`] reads its
    /// mark's time.
    pub fn refused_since(&self) -> i64 {
        self.refused_since_ms
            .or(self.unhealthy_at_ms)
            .unwrap_or(self.first_failure_at_ms)
    }

    /// When the next re-check of this refused account is due (Unix ms): as
    /// scheduled, else one `interval_ms` after the refusal began.
    pub fn recheck_due_at(&self, interval_ms: i64) -> i64 {
        self.next_recheck_at_ms
            .unwrap_or_else(|| self.refused_since().saturating_add(interval_ms))
    }

    /// The end of an organization-refusal episode this record keeps (the
    /// operator's `refusal resolved ...`), once it has ended.
    pub fn resolved_refusal(&self) -> Option<Recovery> {
        if self.state == HealthState::Healthy
            && self.cause == Some(UnhealthyCause::OrganizationRefused)
        {
            self.recovered
        } else {
            None
        }
    }

    /// Whether the record is still kept at `now_ms`: an open episode always;
    /// an ended organization-refusal episode for
    /// [`ORGANIZATION_REFUSAL_RECORD_KEPT_FOR`] after it ended (so the
    /// operator sees how it was resolved), any other ended or lapsed one for
    /// [`RESOLVED_RECORD_KEPT_FOR`].
    pub fn is_kept_at(&self, now_ms: i64) -> bool {
        if self.state_at(now_ms) != HealthState::Healthy {
            return true;
        }
        let (kept_for, ended_at) = match self.resolved_refusal() {
            // Counted from the end of the episode itself, not from the
            // latest event the record holds.
            Some(recovery) => (ORGANIZATION_REFUSAL_RECORD_KEPT_FOR, recovery.at_ms),
            None => (RESOLVED_RECORD_KEPT_FOR, self.last_event_ms()),
        };
        let keep_ms = i64::try_from(kept_for.as_millis()).unwrap_or(i64::MAX);
        now_ms.saturating_sub(ended_at) <= keep_ms
    }

    /// Whether the rule marks the account at the record's last `401`.
    fn meets_persistence_rule(&self) -> bool {
        self.failures >= self.min_failures
            && self.last_failure_at_ms.saturating_sub(self.first_failure_at_ms) >= self.window_ms
    }

    fn mark_unhealthy(&mut self, cause: UnhealthyCause, now_ms: i64) {
        self.state = HealthState::Unhealthy;
        self.unhealthy_at_ms = Some(now_ms);
        self.cause = Some(cause);
    }

    /// The organization's refusal began at `now_ms` (the mark was just set):
    /// remember when, and schedule the first re-check one interval later.
    fn begin_refusal(&mut self, now_ms: i64, settings: &HealthSettings) {
        self.refused_since_ms = Some(now_ms);
        self.next_recheck_at_ms = Some(now_ms.saturating_add(settings.recheck_interval_ms()));
        self.rechecks = 0;
        self.last_recheck_at_ms = None;
        self.last_recheck_outcome = None;
        self.last_recheck_detail = None;
    }

    fn recover(&mut self, cause: RecoveryCause, now_ms: i64) {
        self.state = HealthState::Healthy;
        self.next_recheck_at_ms = None;
        self.recovered = Some(Recovery {
            cause,
            at_ms: now_ms,
        });
    }

    /// The latest event of the record (for pruning).
    fn last_event_ms(&self) -> i64 {
        let mut last = self.last_failure_at_ms;
        for at in [
            self.unhealthy_at_ms,
            self.second_channel.as_ref().map(|check| check.at_ms),
            self.recovered.map(|recovery| recovery.at_ms),
            self.last_recheck_at_ms,
        ]
        .into_iter()
        .flatten()
        {
            last = last.max(at);
        }
        last
    }

    /// One line of why the account is in its state at `now_ms`, for
    /// `ah credentials status` (`unhealthy: 5 × 401 (authentication_error)
    /// over 3m10s, window 3m`). No secret: counts, classes and durations.
    pub fn explanation(&self, now_ms: i64) -> String {
        // An organization refusal comes as a `401` or a `403`, and its
        // episode may hold plain `401`s too: counted as failures.
        let count = if self.failure_class == ORGANIZATION_REFUSED_CLASS {
            format!("{} × failure (last {})", self.failures, self.failure_class)
        } else {
            format!("{} × 401 ({})", self.failures, self.failure_class)
        };
        let span = self.last_failure_at_ms.saturating_sub(self.first_failure_at_ms);
        let window = short_duration(self.window_ms);
        match self.state_at(now_ms) {
            HealthState::Unhealthy => match self.cause {
                Some(UnhealthyCause::OrganizationRefused) => format!(
                    "refused by its organization ({ORGANIZATION_REFUSED_CLASS}): its \
                     subscription access is disabled; someone outside the fleet has to \
                     restore it, and the proxy re-checks until it does (or run \
                     `ah credentials verify` once it is)"
                ),
                Some(UnhealthyCause::Unrecognised) => {
                    format!(
                        "{count}, marked unhealthy by a newer build for a cause this one does not know"
                    )
                }
                Some(UnhealthyCause::SecondChannelConfirmed) => {
                    let method = self
                        .second_channel
                        .as_ref()
                        .map(|check| check.method.as_str())
                        .unwrap_or("second channel");
                    format!("{count}, confirmed by the second channel ({method})")
                }
                _ => format!(
                    "{count} over {}, persisting past the {window} window",
                    short_duration(span)
                ),
            },
            HealthState::Suspect => format!(
                "{count} over {}; marked unhealthy if 401s persist for {window} \
                 (at least {} of them)",
                short_duration(span),
                self.min_failures
            ),
            HealthState::Healthy => match self.recovered {
                Some(recovery) => format!(
                    "recovered by {} after {count}",
                    match recovery.cause {
                        RecoveryCause::Success => "a successful response",
                        RecoveryCause::Verified => "a successful verification",
                        RecoveryCause::Recheck => "a successful re-check",
                        RecoveryCause::Unrecognised => "a cause a newer build recorded",
                    }
                ),
                None => format!("{count} did not recur within {window}"),
            },
        }
    }
}

/// Every account's record, by account id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountHealthBook {
    records: BTreeMap<String, AccountHealthRecord>,
    /// Top-level fields of the file the book was read from that this build
    /// does not know ([`AccountHealthFile::extra`]), written back as read.
    file_extra: BTreeMap<String, serde_json::Value>,
}

/// What an event did to an account's health.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthTransition {
    /// Nothing changed that a reader acts on (a repeated `401` of a suspect
    /// or unhealthy account, a success of a healthy one).
    Unchanged,
    /// The account became suspect: a new episode began at this `401`.
    BecameSuspect,
    /// A suspect account got another `401`; still suspect.
    StillSuspect,
    /// The account was marked unhealthy now.
    BecameUnhealthy,
    /// A suspect or unhealthy account recovered.
    Recovered,
    /// A re-check of a refused account was recorded and the mark stands
    /// (RLP-AREQ7).
    Rechecked,
}

impl HealthTransition {
    /// Whether the event changed the stored record (so it is persisted).
    pub fn changed_record(self) -> bool {
        !matches!(self, Self::Unchanged)
    }
}

impl AccountHealthBook {
    /// An empty book.
    pub fn new() -> Self {
        Self::default()
    }

    /// A book holding the records of `file`.
    pub fn from_file(file: AccountHealthFile) -> Self {
        Self {
            records: file
                .accounts
                .into_iter()
                .map(|record| (record.account_id.clone(), record))
                .collect(),
            file_extra: file.extra,
        }
    }

    /// Put `record` in the book, replacing its account's record (restoring a
    /// file under records already in memory).
    pub fn insert_record(&mut self, record: AccountHealthRecord) {
        self.records.insert(record.account_id.clone(), record);
    }

    /// Record a provider `401` answered to `account_id`'s credential at
    /// `now_ms`, of the failure class `class` (see [`auth_failure_class`]).
    pub fn record_auth_failure(
        &mut self,
        account_id: &str,
        class: &str,
        now_ms: i64,
        settings: &HealthSettings,
    ) -> HealthTransition {
        let class = sanitize_class(class);
        match self.records.get_mut(account_id) {
            Some(record) if record.state == HealthState::Unhealthy => {
                // Evidence keeps accruing; the mark stands until recovery.
                // An organization refusal keeps its class: a plain `401`
                // (or a refused WebSocket upgrade, which has no body) does
                // not change why the account is marked.
                record.failures = record.failures.saturating_add(1);
                record.last_failure_at_ms = record.last_failure_at_ms.max(now_ms);
                if !record.needs_operator() {
                    record.failure_class = class;
                }
                HealthTransition::Unchanged
            }
            Some(record) if record.state == HealthState::Suspect && !record.lapsed_at(now_ms) => {
                record.failures = record.failures.saturating_add(1);
                record.last_failure_at_ms = record.last_failure_at_ms.max(now_ms);
                record.failure_class = class;
                // The settings of the open episode stay; a configuration
                // change applies from the next episode, so the evidence
                // shown matches the rule that judged it.
                if record.meets_persistence_rule() {
                    record.mark_unhealthy(UnhealthyCause::Persisted, now_ms);
                    HealthTransition::BecameUnhealthy
                } else {
                    HealthTransition::StillSuspect
                }
            }
            // No record, a healthy (recovered) one, or a lapsed episode: a
            // new episode begins.
            _ => {
                self.records.insert(
                    account_id.to_string(),
                    AccountHealthRecord::open(account_id, class, now_ms, settings),
                );
                HealthTransition::BecameSuspect
            }
        }
    }

    /// Record the organization refusal ([`is_organization_refusal`])
    /// answered to `account_id`'s credential at `now_ms`: the account is
    /// unhealthy at once, whatever its state, with
    /// [`UnhealthyCause::OrganizationRefused`]. A refusal of an account
    /// already marked unhealthy adds to its evidence, and makes the refusal
    /// its cause, without a new transition.
    pub fn record_organization_refusal(
        &mut self,
        account_id: &str,
        now_ms: i64,
        settings: &HealthSettings,
    ) -> HealthTransition {
        match self.records.get_mut(account_id) {
            // An open episode (suspect, or unhealthy for any cause) is this
            // account's: the refusal is its latest evidence and its cause.
            Some(record) if record.state_at(now_ms) != HealthState::Healthy => {
                record.failures = record.failures.saturating_add(1);
                record.last_failure_at_ms = record.last_failure_at_ms.max(now_ms);
                record.failure_class = ORGANIZATION_REFUSED_CLASS.to_string();
                let was_unhealthy = record.state == HealthState::Unhealthy;
                let was_refused = record.needs_operator();
                // The mark's time is the refusal's (also for an account
                // already unhealthy by persistence): a verification must
                // postdate it to clear the mark ([`Self::recover`]).
                record.mark_unhealthy(UnhealthyCause::OrganizationRefused, now_ms);
                if !was_refused {
                    // The refusal begins here: its re-checks are counted and
                    // scheduled from this answer, not from a later one.
                    record.begin_refusal(now_ms, settings);
                }
                if was_unhealthy {
                    HealthTransition::Unchanged
                } else {
                    HealthTransition::BecameUnhealthy
                }
            }
            // No record, a recovered one or a lapsed episode: a new episode,
            // marked at its first answer.
            _ => {
                let mut record = AccountHealthRecord::open(
                    account_id,
                    ORGANIZATION_REFUSED_CLASS.to_string(),
                    now_ms,
                    settings,
                );
                record.mark_unhealthy(UnhealthyCause::OrganizationRefused, now_ms);
                record.begin_refusal(now_ms, settings);
                self.records.insert(account_id.to_string(), record);
                HealthTransition::BecameUnhealthy
            }
        }
    }

    /// The accounts whose re-check is due at `now_ms` (RLP-AREQ7): marked
    /// unhealthy by their organization's refusal, with the next re-check
    /// scheduled at or before `now_ms` (or, for a record that schedules
    /// none, one `settings.recheck_interval` after the refusal began).
    pub fn rechecks_due(&self, now_ms: i64, settings: &HealthSettings) -> Vec<String> {
        let interval_ms = settings.recheck_interval_ms();
        self.records
            .values()
            .filter(|record| {
                record.needs_operator() && record.recheck_due_at(interval_ms) <= now_ms
            })
            .map(|record| record.account_id.clone())
            .collect()
    }

    /// Record a finished re-check of `account_id` (RLP-AREQ7): what it found
    /// (`outcome`) and its non-secret `detail` (the provider's error code or
    /// the HTTP status, or why the proxy could not make the check; anything
    /// else is dropped), at `now_ms`. The next one is scheduled one
    /// `settings.recheck_interval` later.
    ///
    /// [`RecheckOutcome::Restored`] ends the mark with
    /// [`RecoveryCause::Recheck`]: unlike the profile and usage endpoints,
    /// an inference answer is the thing the refusal withheld, so it is
    /// first-hand evidence that the access is back (it needs no verification
    /// recorded after the mark). [`RecheckOutcome::Refused`] and
    /// [`RecheckOutcome::Inconclusive`] keep it. A record no longer marked by
    /// the organization's refusal (a verification ended it while the check
    /// was in flight) is left as it is.
    pub fn record_recheck(
        &mut self,
        account_id: &str,
        outcome: RecheckOutcome,
        detail: Option<&str>,
        now_ms: i64,
        settings: &HealthSettings,
    ) -> HealthTransition {
        let Some(record) =
            self.records.get_mut(account_id).filter(|record| record.needs_operator())
        else {
            return HealthTransition::Unchanged;
        };
        record.rechecks = record.rechecks.saturating_add(1);
        record.last_recheck_at_ms = Some(now_ms);
        record.last_recheck_outcome = Some(outcome);
        record.last_recheck_detail =
            detail.filter(|detail| is_error_code(detail)).map(str::to_string);
        record.next_recheck_at_ms = Some(now_ms.saturating_add(settings.recheck_interval_ms()));
        if outcome == RecheckOutcome::Restored {
            record.recover(RecoveryCause::Recheck, now_ms);
            record.next_recheck_at_ms = None;
            HealthTransition::Recovered
        } else {
            HealthTransition::Rechecked
        }
    }

    /// Record a successful answer with `account_id`'s credential at
    /// `now_ms`: a suspect or unhealthy account recovers, except one its
    /// organization refused, which a success does not clear: the account's
    /// other endpoints (its profile, its usage) keep answering it, and only
    /// an operator can change the organization's setting.
    pub fn record_success(&mut self, account_id: &str, now_ms: i64) -> HealthTransition {
        if self.records.get(account_id).is_some_and(AccountHealthRecord::needs_operator) {
            return HealthTransition::Unchanged;
        }
        self.recover(account_id, RecoveryCause::Success, now_ms, None)
    }

    /// The registry records a successful verification of `account_id` at
    /// `verified_at_ms`: a suspect or unhealthy account whose episode began
    /// before it recovers. A verification older than the episode is no
    /// evidence about it.
    pub fn record_verified(&mut self, account_id: &str, verified_at_ms: i64) -> HealthTransition {
        self.recover(
            account_id,
            RecoveryCause::Verified,
            verified_at_ms,
            Some(verified_at_ms),
        )
    }

    /// End `account_id`'s open episode by `cause` at `now_ms`; with
    /// `evidence_at_ms`, only when that evidence postdates the episode's
    /// first `401`.
    fn recover(
        &mut self,
        account_id: &str,
        cause: RecoveryCause,
        now_ms: i64,
        evidence_at_ms: Option<i64>,
    ) -> HealthTransition {
        let Some(record) = self.records.get_mut(account_id) else {
            return HealthTransition::Unchanged;
        };
        if !matches!(record.state, HealthState::Suspect | HealthState::Unhealthy) {
            return HealthTransition::Unchanged;
        }
        // An organization refusal is cleared only by evidence from after the
        // latest refusal (the mark's time), not from after the episode's
        // first `401`, which may predate it.
        let episode_at = if record.needs_operator() {
            record.unhealthy_at_ms.unwrap_or(record.first_failure_at_ms)
        } else {
            record.first_failure_at_ms
        };
        if evidence_at_ms.is_some_and(|at| at <= episode_at) {
            return HealthTransition::Unchanged;
        }
        record.recover(cause, now_ms);
        HealthTransition::Recovered
    }

    /// Record the result of a second-channel check started for the episode
    /// that began at `episode_started_at_ms`. A `confirmed` result marks a
    /// suspect account unhealthy at once; `denied` and `unavailable` are
    /// kept as evidence and leave the persistence rule to decide. A result
    /// for an episode that has ended (recovered, or replaced by a newer one)
    /// changes nothing.
    pub fn record_second_channel(
        &mut self,
        account_id: &str,
        episode_started_at_ms: i64,
        result: SecondChannelResult,
    ) -> HealthTransition {
        let Some(record) = self.records.get_mut(account_id) else {
            return HealthTransition::Unchanged;
        };
        if record.first_failure_at_ms != episode_started_at_ms
            || record.state == HealthState::Healthy
        {
            return HealthTransition::Unchanged;
        }
        let confirmed = result.outcome == SecondChannelOutcome::Confirmed;
        let at_ms = result.at_ms;
        record.second_channel = Some(result);
        if confirmed && record.state == HealthState::Suspect {
            record.mark_unhealthy(UnhealthyCause::SecondChannelConfirmed, at_ms);
            return HealthTransition::BecameUnhealthy;
        }
        // Evidence was added; the state is unchanged.
        HealthTransition::StillSuspect
    }

    /// Whether `account_id` is unhealthy.
    pub fn is_unhealthy(&self, account_id: &str) -> bool {
        self.records
            .get(account_id)
            .is_some_and(|record| record.state == HealthState::Unhealthy)
    }

    /// The record of `account_id`.
    pub fn record(&self, account_id: &str) -> Option<&AccountHealthRecord> {
        self.records.get(account_id)
    }

    /// Every record, by account id.
    pub fn records(&self) -> impl Iterator<Item = &AccountHealthRecord> {
        self.records.values()
    }

    /// Drop the records no longer kept at `now_ms`
    /// ([`AccountHealthRecord::is_kept_at`]): episodes that ended or lapsed
    /// more than [`RESOLVED_RECORD_KEPT_FOR`] ago, and ended
    /// organization-refusal episodes more than
    /// [`ORGANIZATION_REFUSAL_RECORD_KEPT_FOR`] ago. Open episodes are never
    /// dropped. Returns how many records went.
    pub fn prune(&mut self, now_ms: i64) -> usize {
        let before = self.records.len();
        self.records.retain(|_, record| record.is_kept_at(now_ms));
        before - self.records.len()
    }

    /// The file form of the book at `now_ms` (pruned).
    pub fn to_file(&self, now_ms: i64) -> AccountHealthFile {
        let mut book = self.clone();
        book.prune(now_ms);
        AccountHealthFile {
            format: ACCOUNT_HEALTH_FORMAT.to_string(),
            written_at_ms: now_ms,
            accounts: book.records.into_values().collect(),
            extra: self.file_extra.clone(),
        }
    }
}

/// [`ACCOUNT_HEALTH_FILE`]: what the proxy leaves in its store for
/// `ah credentials status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHealthFile {
    /// [`ACCOUNT_HEALTH_FORMAT`].
    pub format: String,
    /// When the proxy wrote it (Unix ms, its health clock).
    pub written_at_ms: i64,
    /// One record per account with an open or recent episode.
    pub accounts: Vec<AccountHealthRecord>,
    /// Top-level fields a later build wrote, kept on rewrite.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The health file's path in the store `credentials_dir`.
pub fn account_health_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(ACCOUNT_HEALTH_FILE)
}

/// Read the health file of `credentials_dir`. A missing file, one that does
/// not parse or has another format, is `None`.
pub fn read_account_health(credentials_dir: &Path) -> Option<AccountHealthFile> {
    read_health_file(&account_health_path(credentials_dir))
}

/// The health file at `path`, as [`read_account_health`] reads it.
fn read_health_file(path: &Path) -> Option<AccountHealthFile> {
    read_health_file_checked(path).ok().flatten()
}

/// The health file at `path`: `Ok(None)` when there is none, `Err` with why
/// (never the file's content) when it exists but cannot be read, does not
/// parse or has another format.
fn read_health_file_checked(path: &Path) -> Result<Option<AccountHealthFile>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{} cannot be read: {error}", path.display())),
    };
    let file = serde_json::from_slice::<AccountHealthFile>(&bytes).map_err(|_| {
        format!(
            "{} is not a health file (it does not parse)",
            path.display()
        )
    })?;
    if file.format != ACCOUNT_HEALTH_FORMAT {
        return Err(format!(
            "{} has the format {:?}, not {ACCOUNT_HEALTH_FORMAT}",
            path.display(),
            file.format
        ));
    }
    Ok(Some(file))
}

/// The launch health file's path in the store `credentials_dir`
/// ([`LAUNCH_ACCOUNT_HEALTH_FILE`]).
pub fn launch_account_health_path(credentials_dir: &Path) -> PathBuf {
    credentials_dir.join(LAUNCH_ACCOUNT_HEALTH_FILE)
}

/// Record the organization refusal a local launch met on `account_id`
/// (`<agent>:<name>`) at `now_ms` in the launch health file of
/// `credentials_dir` (`specs/Credentials-Management.md` § Accounts their
/// organization refuses, rule 1). The file is read, changed and replaced
/// under its cross-process lock (`.launch-account-health.json.lock`), so
/// the capture proxies of concurrent sessions never lose each other's
/// records. Returns what the refusal did to the account's record.
pub async fn record_launch_organization_refusal(
    credentials_dir: &Path,
    account_id: &str,
    now_ms: i64,
) -> crate::Result<HealthTransition> {
    let path = launch_account_health_path(credentials_dir);
    let _lock = crate::storage::lock_login_file(&path).await?;
    let mut book = read_health_file(&path).map(AccountHealthBook::from_file).unwrap_or_default();
    let transition =
        book.record_organization_refusal(account_id, now_ms, &HealthSettings::default());
    // Written whatever the transition: a repeated refusal moves the mark's
    // time, which a verification has to postdate to end it.
    crate::storage::atomic_write_private_file(
        &path,
        &serde_json::to_vec_pretty(&book.to_file(now_ms))?,
    )
    .await?;
    Ok(transition)
}

/// The organization refusals in force on the device store `credentials_dir`,
/// by account id: the refused records of the launch health file and of the
/// remote proxy's health file, when this host serves one on the store
/// (`specs/Credentials-Management.md` § Accounts their organization refuses,
/// rule 2). Where both hold one for an account, the later refusal is kept. A
/// file that is missing or does not parse contributes nothing. Whether a
/// later verification ended one is the caller's check
/// ([`AccountHealthRecord::refusal_ended_by_verification`]), against the
/// registry it reads.
pub fn organization_refusals(credentials_dir: &Path) -> BTreeMap<String, AccountHealthRecord> {
    organization_refusals_checked(credentials_dir).0
}

/// [`organization_refusals`], with why each file of the store that exists
/// could not be read (rule 2: the caller warns, so a lost record is visible).
pub fn organization_refusals_checked(
    credentials_dir: &Path,
) -> (BTreeMap<String, AccountHealthRecord>, Vec<String>) {
    let mut refusals: BTreeMap<String, AccountHealthRecord> = BTreeMap::new();
    let mut problems = Vec::new();
    let files = [
        launch_account_health_path(credentials_dir),
        account_health_path(credentials_dir),
    ];
    let mut read = Vec::new();
    for path in &files {
        match read_health_file_checked(path) {
            Ok(Some(file)) => read.push(file),
            Ok(None) => {}
            Err(problem) => problems.push(problem),
        }
    }
    for record in read
        .into_iter()
        .flat_map(|file| file.accounts)
        .filter(AccountHealthRecord::needs_operator)
    {
        let marked_at = |record: &AccountHealthRecord| record.unhealthy_at_ms.unwrap_or_default();
        match refusals.get(&record.account_id) {
            Some(kept) if marked_at(kept) >= marked_at(&record) => {}
            _ => {
                refusals.insert(record.account_id.clone(), record);
            }
        }
    }
    (refusals, problems)
}

/// The marker a sandboxed capture proxy writes into its own capture
/// directory on the organization refusal (`specs/Credentials-Management.md`
/// § Accounts their organization refuses, rule 1, "From a sandbox").
pub const ORGANIZATION_REFUSAL_MARKER_FILE: &str = "organization-refusal.json";
/// The marker's `format`.
pub const ORGANIZATION_REFUSAL_MARKER_FORMAT: &str = "ah-organization-refusal/v1";
/// The largest marker read; a larger file is dropped unread.
pub const ORGANIZATION_REFUSAL_MARKER_MAX_BYTES: u64 = 1024;
/// The store's directory of launch records: which account each sandboxed
/// session's capture directory belongs to, written by the launcher outside
/// the sandbox.
pub const LAUNCH_CAPTURE_ACCOUNTS_DIR: &str = "launch-capture-accounts";
/// A launch record's `format`.
pub const LAUNCH_CAPTURE_RECORD_FORMAT: &str = "ah-launch-capture-account/v1";
/// The largest launch record read.
const LAUNCH_CAPTURE_RECORD_MAX_BYTES: u64 = 8 * 1024;

/// What a sandboxed capture proxy writes on the organization refusal: the
/// account it presented, when, and the provider host that answered. Nothing
/// else: no body, no message, no credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizationRefusalMarker {
    /// [`ORGANIZATION_REFUSAL_MARKER_FORMAT`].
    pub format: String,
    /// `<agent>:<name>`.
    pub account_id: String,
    /// When the refusal was met (Unix ms).
    pub at_ms: i64,
    /// The provider host that answered with it.
    pub provider_host: String,
}

/// The launcher's record of a sandboxed session: its capture directory and
/// the account it was launched with. Kept in the store, which the sandbox
/// never sees, so a marker is checked against something the agent cannot
/// write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchCaptureRecord {
    /// [`LAUNCH_CAPTURE_RECORD_FORMAT`].
    pub format: String,
    /// The session's capture directory (absolute).
    pub capture_dir: PathBuf,
    /// `<agent>:<name>`.
    pub account_id: String,
}

/// Whether `account_id` reads as an `<agent>:<name>` id of reasonable size.
fn plausible_account_id(account_id: &str) -> bool {
    account_id.len() <= 256
        && account_id.split_once(':').is_some_and(|(agent, name)| {
            !agent.is_empty() && !name.trim().is_empty() && !account_id.contains(['\n', '\r'])
        })
}

/// Write `bytes` to `path` as a private file, replacing it atomically
/// (synchronous: the capture proxy's and the launcher's small writes).
fn write_private_file_sync(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("file");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    let temp = dir.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options.open(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    match written.and_then(|()| std::fs::rename(&temp, path)) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temp);
            Err(error)
        }
    }
}

/// Write the refusal marker of `account_id` into `capture_dir`
/// ([`ORGANIZATION_REFUSAL_MARKER_FILE`]): what a sandboxed capture proxy
/// does instead of writing the store it cannot reach.
pub fn write_organization_refusal_marker(
    capture_dir: &Path,
    account_id: &str,
    at_ms: i64,
    provider_host: &str,
) -> std::io::Result<()> {
    let marker = OrganizationRefusalMarker {
        format: ORGANIZATION_REFUSAL_MARKER_FORMAT.to_string(),
        account_id: account_id.to_string(),
        at_ms,
        provider_host: provider_host.to_string(),
    };
    let bytes = serde_json::to_vec(&marker).map_err(std::io::Error::other)?;
    write_private_file_sync(&capture_dir.join(ORGANIZATION_REFUSAL_MARKER_FILE), &bytes)
}

/// The launch record's path in `credentials_dir` for `capture_dir`: named by
/// a hash of the capture directory, so no path component of it is trusted.
pub fn launch_capture_record_path(credentials_dir: &Path, capture_dir: &Path) -> PathBuf {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(capture_dir.as_os_str().as_encoded_bytes());
    credentials_dir
        .join(LAUNCH_CAPTURE_ACCOUNTS_DIR)
        .join(format!("{}.json", &hex::encode(digest)[..32]))
}

/// Record, outside the sandbox, that the session capturing into
/// `capture_dir` runs on `account_id`: the only account a marker in that
/// directory may name.
pub fn write_launch_capture_record(
    credentials_dir: &Path,
    capture_dir: &Path,
    account_id: &str,
) -> std::io::Result<()> {
    // The directory as it resolves now, on the host, before the session
    // starts: the import walks it without following any symbolic link, so a
    // legitimate one in the path (macOS's `/var`) must be resolved here.
    let capture_dir_resolved =
        std::fs::canonicalize(capture_dir).unwrap_or_else(|_| capture_dir.to_path_buf());
    let record = LaunchCaptureRecord {
        format: LAUNCH_CAPTURE_RECORD_FORMAT.to_string(),
        capture_dir: capture_dir_resolved,
        account_id: account_id.to_string(),
    };
    let bytes = serde_json::to_vec_pretty(&record).map_err(std::io::Error::other)?;
    write_private_file_sync(
        &launch_capture_record_path(credentials_dir, capture_dir),
        &bytes,
    )
}

/// What [`import_organization_refusal_markers`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MarkerImport {
    /// The account ids whose refusal a marker recorded.
    pub recorded: Vec<String>,
    /// Why each dropped marker or launch record was dropped (for a warning;
    /// never a file's content).
    pub dropped: Vec<String>,
    /// Launch records removed because their capture directory is gone.
    pub pruned: usize,
}

/// The bytes of the regular file `file` already opened, at most `max` of
/// them: it is checked through its own descriptor (`fstat`), so nothing can
/// be swapped in between the check and the read, and it is read through
/// `take`, so no file yields more than `max + 1` bytes. `Err` with why for
/// anything that is not a regular file (a FIFO, a device) or is larger.
fn read_bounded_regular(file: std::fs::File, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let meta = file.metadata().map_err(|error| error.to_string())?;
    if !meta.file_type().is_file() {
        return Err("it is not a regular file (a FIFO, a device or a directory)".to_string());
    }
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > max {
        return Err(format!("it is larger than the {max}-byte cap"));
    }
    Ok(bytes)
}

/// Why opening a marker or record failed, in words for the warning.
fn open_failure(error: &std::io::Error) -> String {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return "it is a symbolic link".to_string();
    }
    error.to_string()
}

/// A small regular file's bytes, at most `max` of them, opened without
/// following a symbolic link or blocking on a FIFO, and read through the
/// opened file ([`read_bounded_regular`]). For the store's launch records.
fn read_small_regular_file(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = options.open(path).map_err(|error| open_failure(&error))?;
    read_bounded_regular(file, max)
}

/// Open the directory `path` (absolute) without following a symbolic link in
/// ANY component: from `/`, each component is opened through the one before
/// it with `O_DIRECTORY | O_NOFOLLOW`, so a sandbox-writable parent swapped
/// for a link is refused rather than followed (`O_NOFOLLOW` alone covers only
/// the last component). A `..` or `.` component is refused too.
#[cfg(unix)]
fn open_dir_no_symlinks(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    if !path.is_absolute() {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    let mut dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open("/")?;
    for component in path.components() {
        let name = match component {
            std::path::Component::RootDir => continue,
            std::path::Component::Normal(name) => name,
            _ => return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput)),
        };
        let name = std::ffi::CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        // SAFETY: `dir` is an open directory and `name` a NUL-terminated
        // component; the descriptor, when valid, is owned by the `File` below.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by `openat` and is owned nowhere else.
        dir = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    Ok(dir)
}

/// Take the refusal marker out of `capture_dir`, a directory a sandboxed
/// agent can write: `None` when there is none, else its bytes (at most
/// `max`) or why it was refused. The directory is opened without following
/// a symbolic link in any component of its path ([`open_dir_no_symlinks`]);
/// the marker is opened through it with `O_NOFOLLOW` (a
/// planted symbolic link is refused, never followed) and `O_NONBLOCK` (a
/// FIFO in its place never blocks the open), checked and read through the
/// opened file ([`read_bounded_regular`]), and removed through the
/// directory's handle, whatever it turned out to be, so it is consumed once.
#[cfg(unix)]
fn take_marker(capture_dir: &Path, max: u64) -> Option<Result<Vec<u8>, String>> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    let dir = match open_dir_no_symlinks(capture_dir) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        // A component that is a symbolic link fails with ELOOP, or with
        // ENOTDIR where O_DIRECTORY is checked first (Linux).
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            return Some(Err(
                "its directory has a symbolic link or a non-directory in its path".to_string(),
            ));
        }
        Err(error) => return Some(Err(format!("its directory: {error}"))),
    };
    let name = std::ffi::CString::new(ORGANIZATION_REFUSAL_MARKER_FILE).expect("a file name");
    // SAFETY: `dir` is an open directory and `name` a NUL-terminated name;
    // the returned descriptor, when valid, is owned by the `File` below.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY,
        )
    };
    let read = if fd < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return None;
        }
        Err(open_failure(&error))
    } else {
        // SAFETY: `fd` was just returned by `openat` and is owned nowhere else.
        read_bounded_regular(unsafe { std::fs::File::from_raw_fd(fd) }, max)
    };
    // SAFETY: as for `openat`; flags 0 removes a non-directory entry.
    unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
    Some(read)
}

/// [`take_marker`] where the marker cannot be opened through a directory
/// handle (no sandbox writes a marker there): by path, still bounded.
#[cfg(not(unix))]
fn take_marker(capture_dir: &Path, max: u64) -> Option<Result<Vec<u8>, String>> {
    let path = capture_dir.join(ORGANIZATION_REFUSAL_MARKER_FILE);
    std::fs::symlink_metadata(&path).ok()?;
    let read = read_small_regular_file(&path, max);
    let _ = std::fs::remove_file(&path);
    Some(read)
}

/// Import the refusal markers of the store's sandboxed sessions into its
/// launch health file (`specs/Credentials-Management.md` § Accounts their
/// organization refuses, rule 1, "From a sandbox"). It walks the store's own
/// launch records, never the capture root, so another store's markers are
/// never touched. A marker counts only for the account its launch record
/// names; it is then recorded and removed. One that is oversized, not a
/// regular file, malformed or names another account is removed and reported
/// in [`MarkerImport::dropped`]. A launch record whose capture directory is
/// gone is removed. The whole import runs under the health file's lock, so
/// each marker is consumed once even when launches import together.
pub async fn import_organization_refusal_markers(
    credentials_dir: &Path,
    now_ms: i64,
) -> crate::Result<MarkerImport> {
    let mut report = MarkerImport::default();
    let records_dir = credentials_dir.join(LAUNCH_CAPTURE_ACCOUNTS_DIR);
    let entries = match std::fs::read_dir(&records_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error.into()),
    };
    let path = launch_account_health_path(credentials_dir);
    let _lock = crate::storage::lock_login_file(&path).await?;
    let mut book = match read_health_file_checked(&path) {
        Ok(file) => file.map(AccountHealthBook::from_file).unwrap_or_default(),
        Err(problem) => {
            // Never replace a file that cannot be read: the markers wait.
            report.dropped.push(problem);
            return Ok(report);
        }
    };
    for entry in entries.flatten() {
        let record_path = entry.path();
        if record_path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let record = read_small_regular_file(&record_path, LAUNCH_CAPTURE_RECORD_MAX_BYTES)
            .and_then(|bytes| {
                serde_json::from_slice::<LaunchCaptureRecord>(&bytes)
                    .map_err(|_| "it does not parse".to_string())
            })
            .and_then(|record| {
                (record.format == LAUNCH_CAPTURE_RECORD_FORMAT
                    && plausible_account_id(&record.account_id)
                    && record.capture_dir.is_absolute())
                .then_some(record)
                .ok_or_else(|| "its fields are not a launch record's".to_string())
            });
        let record = match record {
            Ok(record) => record,
            Err(why) => {
                report.dropped.push(format!("launch record {}: {why}", record_path.display()));
                let _ = std::fs::remove_file(&record_path);
                continue;
            }
        };
        if !record.capture_dir.is_dir() {
            let _ = std::fs::remove_file(&record_path);
            report.pruned += 1;
            continue;
        }
        let marker_path = record.capture_dir.join(ORGANIZATION_REFUSAL_MARKER_FILE);
        let Some(read) = take_marker(&record.capture_dir, ORGANIZATION_REFUSAL_MARKER_MAX_BYTES)
        else {
            continue;
        };
        let marker = read
            .and_then(|bytes| {
                serde_json::from_slice::<OrganizationRefusalMarker>(&bytes)
                    .map_err(|_| "it does not parse".to_string())
            })
            .and_then(|marker| {
                if marker.format != ORGANIZATION_REFUSAL_MARKER_FORMAT
                    || marker.provider_host.is_empty()
                    || marker.provider_host.len() > 253
                {
                    Err("its fields are not a marker's".to_string())
                } else if marker.account_id != record.account_id {
                    Err("it names another account than its session was launched with".to_string())
                } else {
                    Ok(marker)
                }
            });
        match marker {
            Ok(marker) => {
                let at = marker.at_ms.clamp(0, now_ms);
                book.record_organization_refusal(
                    &marker.account_id,
                    at,
                    &HealthSettings::default(),
                );
                report.recorded.push(marker.account_id);
            }
            Err(why) => {
                report.dropped.push(format!("refusal marker {}: {why}", marker_path.display()))
            }
        }
    }
    if !report.recorded.is_empty() {
        crate::storage::atomic_write_private_file(
            &path,
            &serde_json::to_vec_pretty(&book.to_file(now_ms))?,
        )
        .await?;
    }
    Ok(report)
}

/// Write `file` into `credentials_dir` (mode `0600`, replaced atomically).
pub async fn write_account_health(
    credentials_dir: &Path,
    file: &AccountHealthFile,
) -> crate::Result<()> {
    crate::storage::atomic_write_private_file(
        &account_health_path(credentials_dir),
        &serde_json::to_vec_pretty(file)?,
    )
    .await
}

/// The failure class of a `401` body: the provider's error code, never its
/// message (which may quote the request). Anthropic answers
/// `{"type":"error","error":{"type":"authentication_error",...}}`, OpenAI
/// `{"error":{"code":"invalid_api_key","type":"invalid_request_error"}}`,
/// Google `{"error":{"status":"UNAUTHENTICATED"}}`, an OAuth resource server
/// `{"error":"invalid_token"}`. [`UNCLASSIFIED_FAILURE`] when none is named.
pub fn auth_failure_class(body: &[u8]) -> String {
    provider_error_code(body).unwrap_or_else(|| UNCLASSIFIED_FAILURE.to_string())
}

/// The error code a provider's error `body` names (see
/// [`auth_failure_class`] for the shapes), never its message; `None` when it
/// names none.
pub fn provider_error_code(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let error = value.get("error");
    let candidates = [
        error.and_then(|error| error.get("code")),
        error.and_then(|error| error.get("type")),
        error.and_then(|error| error.get("status")),
        error,
        value.get("code"),
    ];
    for text in candidates.into_iter().flatten().filter_map(serde_json::Value::as_str) {
        if is_error_code(text) {
            return Some(text.to_string());
        }
    }
    None
}

/// Whether a provider answer of `status` with `body` is the organization
/// refusal: a `401` or a `403` whose body holds
/// [`ORGANIZATION_REFUSAL_PHRASE`] in the provider's own message, compared
/// without regard to case: `error.message` of Anthropic's error envelope
/// (`{"type":"error","error":{"type":...,"message":...}}`) or a top-level
/// `message`, or the whole body when it is not JSON. A JSON body that only
/// quotes the phrase elsewhere (an echoed request) is not a refusal.
pub fn is_organization_refusal(status: u16, body: &[u8]) -> bool {
    if !matches!(status, 401 | 403) {
        return false;
    }
    let says_it = |text: &str| text.to_ascii_lowercase().contains(ORGANIZATION_REFUSAL_PHRASE);
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(value) => [value.pointer("/error/message"), value.get("message")]
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .any(says_it),
        Err(_) => says_it(&String::from_utf8_lossy(body)),
    }
}

/// Whether `text` reads as an error code (`authentication_error`,
/// `invalid_api_key`, `UNAUTHENTICATED`): nothing but `[A-Za-z0-9_.-]`, at
/// most [`MAX_FAILURE_CLASS_LEN`] characters. Anything else (a sentence, or
/// a field that quotes the request: `"error": "invalid token sk-..."`) is a
/// message and is never kept, not even with its other characters stripped,
/// which would still leave a key's characters in the record.
fn is_error_code(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_FAILURE_CLASS_LEN
        && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// `class` when it is an error code ([`is_error_code`]), else
/// [`UNCLASSIFIED_FAILURE`]. A class is shown and stored, so nothing else of
/// a provider's answer may pass.
fn sanitize_class(class: &str) -> String {
    if is_error_code(class) {
        class.to_string()
    } else {
        UNCLASSIFIED_FAILURE.to_string()
    }
}

/// `3m`, `3m10s`, `45s`, `1h2m`: the two largest units.
pub fn short_duration(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    match (h, m, s) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m{s}s"),
        (h, 0, _) => format!("{h}h"),
        (h, m, _) => format!("{h}h{m}m"),
    }
}

/// A second-channel check: Credential-Automation driving the provider's
/// account page for one account (`specs/Remote-LLM-Proxy-Account-Selection.md`
/// § The second channel). An implementation:
///
/// - uses only a browser session the account already has (synced soft
///   credential); it **never signs in anew** and never types a factor: a
///   page that needs a sign-in is [`SecondChannelOutcome::Unavailable`];
/// - reads, never changes, anything on the page;
/// - returns only the outcome, a fixed method name and a secret-free
///   detail; it never logs or returns a page's content.
#[async_trait::async_trait]
pub trait SecondChannelCheck: Send + Sync {
    /// Check the account `account_id` (`<agent>:<name>`) after a `401`.
    async fn check(&self, account_id: &str) -> SecondChannelResult;
}

/// Environment variable naming a file whose content (an integer, in
/// milliseconds) [`health_now_ms`] adds to the system clock, re-read on every
/// call, so a test can move a running proxy's health clock past the
/// persistence window without waiting. Read only in a `test-support` build:
/// a shipped proxy's clock cannot be moved.
pub const TEST_CLOCK_OFFSET_FILE_ENV: &str = "AH_ACCOUNT_HEALTH_TEST_CLOCK_OFFSET_FILE";

/// The health clock (Unix ms): the system clock, plus the offset of
/// [`TEST_CLOCK_OFFSET_FILE_ENV`] in a `test-support` build.
pub fn health_now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis().saturating_add(test_clock_offset_ms())
}

/// How often the proxy looks for re-checks that are due (RLP-AREQ7). The
/// schedule itself is [`HealthSettings::recheck_interval`]; this only bounds
/// how late a due check starts.
pub const RECHECK_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// How long one re-check may take before it counts as `inconclusive` (the
/// setup-token probe's bound, `ah_account_limits::probe::PROBE_TIMEOUT`).
pub const RECHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Environment variable overriding [`RECHECK_POLL_INTERVAL`] (milliseconds).
/// Read only in a `test-support` build, so a test that moves the health clock
/// past the interval sees the check start within a moment.
pub const TEST_RECHECK_POLL_MS_ENV: &str = "AH_ORGANIZATION_REFUSAL_RECHECK_POLL_MS";

/// Environment variable overriding [`RECHECK_TIMEOUT`] (milliseconds). Read
/// only in a `test-support` build, so a test of the timeout does not wait
/// half a minute.
pub const TEST_RECHECK_TIMEOUT_MS_ENV: &str = "AH_ORGANIZATION_REFUSAL_RECHECK_TIMEOUT_MS";

/// [`RECHECK_POLL_INTERVAL`], or the test override.
pub fn recheck_poll_interval() -> Duration {
    test_duration_override(TEST_RECHECK_POLL_MS_ENV).unwrap_or(RECHECK_POLL_INTERVAL)
}

/// [`RECHECK_TIMEOUT`], or the test override.
pub fn recheck_timeout() -> Duration {
    test_duration_override(TEST_RECHECK_TIMEOUT_MS_ENV).unwrap_or(RECHECK_TIMEOUT)
}

/// The positive milliseconds in the environment variable `name`, in a
/// `test-support` build only.
fn test_duration_override(name: &str) -> Option<Duration> {
    #[cfg(feature = "test-support")]
    {
        std::env::var(name)
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .filter(|millis| *millis > 0)
            .map(Duration::from_millis)
    }
    #[cfg(not(feature = "test-support"))]
    {
        let _ = name;
        None
    }
}

fn test_clock_offset_ms() -> i64 {
    #[cfg(feature = "test-support")]
    {
        std::env::var_os(TEST_CLOCK_OFFSET_FILE_ENV)
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| text.trim().parse::<i64>().ok())
            .unwrap_or(0)
    }
    #[cfg(not(feature = "test-support"))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "claude:work-a";
    const MIN: i64 = 60_000;

    fn settings() -> HealthSettings {
        HealthSettings::default()
    }

    fn failure(book: &mut AccountHealthBook, at: i64) -> HealthTransition {
        book.record_auth_failure(ID, "authentication_error", at, &settings())
    }

    fn state(book: &AccountHealthBook, at: i64) -> HealthState {
        book.record(ID).map_or(HealthState::Healthy, |record| record.state_at(at))
    }

    /// Anthropic's organization refusal, in the error envelope it uses.
    const ORGANIZATION_REFUSAL: &[u8] = br#"{"type":"error","error":{"type":"permission_error","message":"OAuth authentication is currently not allowed for this organization."}}"#;

    #[test]
    fn the_organization_refusal_is_recognised_on_a_401_or_403_only() {
        assert!(is_organization_refusal(403, ORGANIZATION_REFUSAL));
        assert!(is_organization_refusal(401, ORGANIZATION_REFUSAL));
        assert!(!is_organization_refusal(429, ORGANIZATION_REFUSAL));
        assert!(!is_organization_refusal(200, ORGANIZATION_REFUSAL));
        assert!(!is_organization_refusal(
            403,
            br#"{"type":"error","error":{"type":"permission_error","message":"no"}}"#
        ));
        assert!(is_organization_refusal(
            403,
            b"OAUTH AUTHENTICATION IS CURRENTLY NOT ALLOWED FOR THIS ORGANIZATION"
        ));
        // A JSON answer that quotes the phrase outside its message (an
        // echoed request) is not the refusal.
        assert!(!is_organization_refusal(
            403,
            br#"{"error":{"type":"permission_error","message":"forbidden"},"request":"OAuth authentication is currently not allowed for this organization"}"#
        ));
    }

    #[test]
    fn an_organization_refusal_marks_at_once_and_only_a_verification_clears_it() {
        let mut book = AccountHealthBook::new();
        assert_eq!(
            book.record_organization_refusal(ID, 0, &settings()),
            HealthTransition::BecameUnhealthy
        );
        let record = book.record(ID).unwrap();
        assert_eq!(record.cause, Some(UnhealthyCause::OrganizationRefused));
        assert_eq!(record.failure_class, ORGANIZATION_REFUSED_CLASS);
        assert_eq!((record.failures, record.unhealthy_at_ms), (1, Some(0)));
        assert!(record.needs_operator());
        assert!(record.explanation(MIN).contains("refused by its organization"));
        // The account's other endpoints keep answering it: no success heals.
        assert_eq!(book.record_success(ID, MIN), HealthTransition::Unchanged);
        assert!(book.is_unhealthy(ID), "a success does not clear the mark");
        // Nor does time: the mark is not a suspect episode that lapses.
        assert_eq!(state(&book, 24 * 60 * MIN), HealthState::Unhealthy);
        // A second refusal adds evidence and no transition.
        assert_eq!(
            book.record_organization_refusal(ID, 2 * MIN, &settings()),
            HealthTransition::Unchanged
        );
        assert_eq!(book.record(ID).unwrap().failures, 2);
        // A verification from before the episode is no evidence about it;
        // one after it is the operator's clearance.
        assert_eq!(book.record_verified(ID, -1), HealthTransition::Unchanged);
        assert_eq!(
            book.record_verified(ID, 3 * MIN),
            HealthTransition::Recovered
        );
        assert!(!book.is_unhealthy(ID));
        // Refused again: marked again at its first answer.
        assert_eq!(
            book.record_organization_refusal(ID, 4 * MIN, &settings()),
            HealthTransition::BecameUnhealthy
        );
    }

    #[test]
    fn a_verification_from_before_the_refusal_does_not_clear_it() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        book.record_organization_refusal(ID, 2_000, &settings());
        assert_eq!(
            book.record_verified(ID, 1_000),
            HealthTransition::Unchanged,
            "verified after the episode's first 401 but before the refusal"
        );
        assert!(book.is_unhealthy(ID));
        assert_eq!(book.record_verified(ID, 3_000), HealthTransition::Recovered);
        assert!(
            book.record(ID)
                .unwrap()
                .explanation(4_000)
                .contains("2 × failure (last oauth_org_not_allowed)"),
            "{}",
            book.record(ID).unwrap().explanation(4_000)
        );
    }

    #[test]
    fn a_file_with_a_cause_this_build_does_not_know_is_still_read() {
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 0, &settings());
        let mut json = serde_json::to_value(book.to_file(1)).unwrap();
        json["accounts"][0]["cause"] = serde_json::json!("some_later_cause");
        let file: AccountHealthFile = serde_json::from_value(json).unwrap();
        let restored = AccountHealthBook::from_file(file);
        assert!(restored.is_unhealthy(ID));
        assert_eq!(
            restored.record(ID).unwrap().cause,
            Some(UnhealthyCause::Unrecognised)
        );
    }

    #[test]
    fn an_organization_refusal_overrides_an_open_episode() {
        let mut book = AccountHealthBook::new();
        assert_eq!(failure(&mut book, 0), HealthTransition::BecameSuspect);
        assert_eq!(
            book.record_organization_refusal(ID, 1_000, &settings()),
            HealthTransition::BecameUnhealthy,
            "a suspect account is marked by the refusal"
        );
        let record = book.record(ID).unwrap();
        assert_eq!(record.first_failure_at_ms, 0, "the open episode is kept");
        assert_eq!(record.failures, 2);
        assert!(record.needs_operator());

        // An account already unhealthy by persistence takes the refusal as
        // its cause, so a later success no longer clears it.
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        failure(&mut book, 2 * MIN);
        assert_eq!(
            failure(&mut book, 3 * MIN + 1),
            HealthTransition::BecameUnhealthy
        );
        assert_eq!(
            book.record_organization_refusal(ID, 4 * MIN, &settings()),
            HealthTransition::Unchanged
        );
        assert_eq!(
            book.record(ID).unwrap().cause,
            Some(UnhealthyCause::OrganizationRefused)
        );
        assert_eq!(
            book.record_success(ID, 5 * MIN),
            HealthTransition::Unchanged
        );
        assert!(book.is_unhealthy(ID));
    }

    #[test]
    fn a_single_401_then_success_is_healthy() {
        let mut book = AccountHealthBook::new();
        assert_eq!(failure(&mut book, 0), HealthTransition::BecameSuspect);
        assert_eq!(state(&book, 1_000), HealthState::Suspect);
        assert!(!book.is_unhealthy(ID));
        assert_eq!(book.record_success(ID, 2_000), HealthTransition::Recovered);
        assert_eq!(state(&book, 2_000), HealthState::Healthy);
        let record = book.record(ID).unwrap();
        assert_eq!(record.recovered.unwrap().cause, RecoveryCause::Success);
        assert!(record.explanation(2_000).contains("recovered by a successful response"));
        // A success of a healthy account changes nothing.
        assert_eq!(book.record_success(ID, 3_000), HealthTransition::Unchanged);
    }

    #[test]
    fn a_single_401_then_silence_is_never_unhealthy() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        for at in [MIN, 3 * MIN, 10 * MIN, 24 * 60 * MIN] {
            assert!(!book.is_unhealthy(ID), "never unhealthy at {at}");
        }
        assert_eq!(state(&book, 3 * MIN + 1), HealthState::Healthy, "lapsed");
        assert!(book.record(ID).unwrap().explanation(4 * MIN).contains("did not recur"));
        // A 401 long after a lapse starts a new episode rather than
        // counting as persistence.
        assert_eq!(
            failure(&mut book, 60 * MIN),
            HealthTransition::BecameSuspect
        );
        let record = book.record(ID).unwrap();
        assert_eq!((record.failures, record.first_failure_at_ms), (1, 60 * MIN));
    }

    #[test]
    fn persisting_401s_mark_the_account_after_the_window() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        // Many 401s inside the window are not enough: they must span it.
        for at in [10_000, 30_000, MIN, 2 * MIN, 2 * MIN + 59_000] {
            assert_eq!(failure(&mut book, at), HealthTransition::StillSuspect);
        }
        assert!(!book.is_unhealthy(ID));
        assert_eq!(
            failure(&mut book, 3 * MIN),
            HealthTransition::BecameUnhealthy
        );
        assert!(book.is_unhealthy(ID));
        let record = book.record(ID).unwrap();
        assert_eq!(record.cause, Some(UnhealthyCause::Persisted));
        assert_eq!(record.unhealthy_at_ms, Some(3 * MIN));
        assert_eq!(record.failures, 7);
        assert!(
            record.explanation(3 * MIN).contains("7 × 401 (authentication_error) over 3m"),
            "{}",
            record.explanation(3 * MIN)
        );
        // Unhealthy holds through silence; more 401s only add evidence.
        assert_eq!(state(&book, 60 * MIN), HealthState::Unhealthy);
        assert_eq!(failure(&mut book, 61 * MIN), HealthTransition::Unchanged);
        assert_eq!(book.record(ID).unwrap().failures, 8);
    }

    #[test]
    fn two_401s_a_window_apart_mark_but_a_gap_longer_than_the_window_does_not() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        assert_eq!(
            failure(&mut book, 3 * MIN),
            HealthTransition::BecameUnhealthy
        );

        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        assert_eq!(
            failure(&mut book, 3 * MIN + 1),
            HealthTransition::BecameSuspect,
            "the episode lapsed: a new one begins"
        );
        assert!(!book.is_unhealthy(ID));
    }

    #[test]
    fn a_success_between_401s_restarts_the_episode() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        failure(&mut book, 2 * MIN);
        book.record_success(ID, 2 * MIN + 1);
        assert_eq!(failure(&mut book, 3 * MIN), HealthTransition::BecameSuspect);
        assert_eq!(failure(&mut book, 4 * MIN), HealthTransition::StillSuspect);
        assert_eq!(
            failure(&mut book, 6 * MIN),
            HealthTransition::BecameUnhealthy
        );
    }

    #[test]
    fn second_channel_confirmation_marks_at_once_and_denial_keeps_suspect() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        let denied = SecondChannelResult {
            outcome: SecondChannelOutcome::Denied,
            at_ms: 5_000,
            method: "account_page".to_string(),
            detail: None,
        };
        assert_eq!(
            book.record_second_channel(ID, 0, denied.clone()),
            HealthTransition::StillSuspect
        );
        assert_eq!(state(&book, 6_000), HealthState::Suspect);
        assert_eq!(book.record(ID).unwrap().second_channel, Some(denied));
        // The persistence rule still applies after a denial.
        assert_eq!(
            failure(&mut book, 3 * MIN),
            HealthTransition::BecameUnhealthy
        );

        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        let confirmed = SecondChannelResult {
            outcome: SecondChannelOutcome::Confirmed,
            at_ms: 4_000,
            method: "account_page".to_string(),
            detail: Some("the key is revoked".to_string()),
        };
        assert_eq!(
            book.record_second_channel(ID, 0, confirmed),
            HealthTransition::BecameUnhealthy
        );
        let record = book.record(ID).unwrap();
        assert_eq!(record.cause, Some(UnhealthyCause::SecondChannelConfirmed));
        assert_eq!(record.unhealthy_at_ms, Some(4_000));
        assert!(record.explanation(5_000).contains("confirmed by the second channel"));
    }

    #[test]
    fn a_late_second_channel_result_of_an_ended_episode_changes_nothing() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        book.record_success(ID, 1_000);
        let confirmed = SecondChannelResult {
            outcome: SecondChannelOutcome::Confirmed,
            at_ms: 2_000,
            method: "account_page".to_string(),
            detail: None,
        };
        assert_eq!(
            book.record_second_channel(ID, 0, confirmed.clone()),
            HealthTransition::Unchanged
        );
        // Nor does one of an older episode once a newer one began.
        failure(&mut book, 10 * MIN);
        assert_eq!(
            book.record_second_channel(ID, 0, confirmed),
            HealthTransition::Unchanged
        );
        assert!(!book.is_unhealthy(ID));
        // Unavailable is kept as evidence.
        assert_eq!(
            book.record_second_channel(
                ID,
                10 * MIN,
                SecondChannelResult::unavailable(10 * MIN, "no automation")
            ),
            HealthTransition::StillSuspect
        );
        assert_eq!(
            book.record(ID).unwrap().second_channel.as_ref().unwrap().outcome,
            SecondChannelOutcome::Unavailable
        );
    }

    #[test]
    fn recovery_by_success_or_a_later_verification() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        failure(&mut book, 3 * MIN);
        assert!(book.is_unhealthy(ID));
        // A verification from before the episode is no evidence.
        assert_eq!(book.record_verified(ID, -MIN), HealthTransition::Unchanged);
        assert!(book.is_unhealthy(ID));
        assert_eq!(
            book.record_verified(ID, 5 * MIN),
            HealthTransition::Recovered
        );
        assert!(!book.is_unhealthy(ID));
        assert_eq!(
            book.record(ID).unwrap().recovered.unwrap().cause,
            RecoveryCause::Verified
        );

        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        failure(&mut book, 3 * MIN);
        assert_eq!(
            book.record_success(ID, 4 * MIN),
            HealthTransition::Recovered
        );
        assert_eq!(state(&book, 4 * MIN), HealthState::Healthy);
        // After recovery a 401 begins a fresh episode, not a continuation.
        assert_eq!(
            failure(&mut book, 4 * MIN + 1),
            HealthTransition::BecameSuspect
        );
        assert_eq!(book.record(ID).unwrap().failures, 1);
    }

    #[test]
    fn settings_are_clamped_so_one_401_never_marks() {
        let settings = HealthSettings::from_config(Some(Duration::from_secs(1)), Some(1));
        assert_eq!(settings.window, MIN_PERSISTENCE_WINDOW);
        assert_eq!(settings.min_failures, DEFAULT_MIN_AUTH_FAILURES);
        let settings = HealthSettings::from_config(Some(Duration::from_secs(86_400)), None);
        assert_eq!(settings.window, MAX_PERSISTENCE_WINDOW);
        assert_eq!(
            HealthSettings::from_config(None, None),
            HealthSettings::default()
        );

        let custom = HealthSettings::from_config(Some(Duration::from_secs(60)), Some(3));
        let mut book = AccountHealthBook::new();
        book.record_auth_failure(ID, "x", 0, &custom);
        assert_eq!(
            book.record_auth_failure(ID, "x", MIN, &custom),
            HealthTransition::StillSuspect,
            "two 401s are fewer than the configured three"
        );
        assert_eq!(
            book.record_auth_failure(ID, "x", MIN + 1, &custom),
            HealthTransition::BecameUnhealthy
        );
    }

    #[test]
    fn failure_classes_name_the_providers_code_and_nothing_else() {
        assert_eq!(
            auth_failure_class(
                br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key sk-ant-SECRET"}}"#
            ),
            "authentication_error"
        );
        assert_eq!(
            auth_failure_class(
                br#"{"error":{"message":"Incorrect API key","type":"invalid_request_error","code":"invalid_api_key"}}"#
            ),
            "invalid_api_key"
        );
        assert_eq!(
            auth_failure_class(br#"{"error":{"code":401,"status":"UNAUTHENTICATED"}}"#),
            "UNAUTHENTICATED"
        );
        assert_eq!(
            auth_failure_class(br#"{"error":"invalid_token"}"#),
            "invalid_token"
        );
        assert_eq!(
            auth_failure_class(b"<html>Unauthorized</html>"),
            UNCLASSIFIED_FAILURE
        );
        assert_eq!(
            auth_failure_class(br#"{"error":{"type":"a b<script>"}}"#),
            UNCLASSIFIED_FAILURE,
            "a value that is not an error code is never kept"
        );
        // A message in a code's place is dropped whole: stripping its spaces
        // would still keep the key it quotes.
        assert_eq!(
            auth_failure_class(br#"{"error":"Invalid bearer token: sk-ant-SECRET123"}"#),
            UNCLASSIFIED_FAILURE
        );
        assert_eq!(
            auth_failure_class(
                br#"{"error":{"code":"bad key sk-SECRET","type":"invalid_request_error"}}"#
            ),
            "invalid_request_error",
            "the next field that is a code is used"
        );
        let long = format!(r#"{{"error":{{"type":"{}"}}}}"#, "a".repeat(500));
        assert_eq!(auth_failure_class(long.as_bytes()), UNCLASSIFIED_FAILURE);
    }

    #[test]
    fn resolved_records_are_pruned_open_ones_kept() {
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        book.record_success(ID, 1_000);
        book.record_auth_failure("codex:b", "x", 0, &settings());
        book.record_auth_failure("codex:b", "x", 3 * MIN, &settings());
        let day = 24 * 60 * MIN;
        let file = book.to_file(day + 2_000);
        let ids: Vec<_> = file.accounts.iter().map(|record| record.account_id.as_str()).collect();
        assert_eq!(ids, ["codex:b"], "the unhealthy one stays however old");
        let reread = AccountHealthBook::from_file(file);
        assert!(reread.is_unhealthy("codex:b"));
    }

    #[tokio::test]
    async fn the_file_round_trips_privately_and_a_bad_file_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = AccountHealthBook::new();
        failure(&mut book, 0);
        let file = book.to_file(1_000);
        write_account_health(dir.path(), &file).await.unwrap();
        assert_eq!(read_account_health(dir.path()), Some(file));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode =
                std::fs::metadata(account_health_path(dir.path())).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(account_health_path(dir.path()), b"{\"format\":\"other\"}").unwrap();
        assert_eq!(read_account_health(dir.path()), None);
    }

    // RLP-AREQ7: the re-check's state machine.

    #[test]
    fn a_recheck_that_finds_the_account_served_ends_the_mark_with_cause_recheck() {
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 0, &settings());
        let hour = 60 * MIN;
        assert!(
            book.rechecks_due(hour - 1, &settings()).is_empty(),
            "not due before an interval"
        );
        assert_eq!(book.rechecks_due(hour, &settings()), [ID]);
        assert_eq!(
            book.record_recheck(ID, RecheckOutcome::Restored, Some("200"), hour, &settings()),
            HealthTransition::Recovered
        );
        let record = book.record(ID).unwrap();
        assert_eq!(record.state, HealthState::Healthy);
        assert_eq!(
            record.recovered.map(|recovery| recovery.cause),
            Some(RecoveryCause::Recheck)
        );
        assert_eq!(
            (record.rechecks, record.last_recheck_outcome),
            (1, Some(RecheckOutcome::Restored))
        );
        assert!(!book.is_unhealthy(ID));
        assert!(
            book.rechecks_due(100 * hour, &settings()).is_empty(),
            "an ended episode is not re-checked"
        );
    }

    #[test]
    fn a_refused_or_inconclusive_recheck_keeps_the_mark_and_schedules_the_next() {
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 0, &settings());
        let hour = 60 * MIN;
        for (round, outcome) in (1..).zip([
            RecheckOutcome::Refused,
            RecheckOutcome::Inconclusive,
            RecheckOutcome::Refused,
        ]) {
            let at = round * hour;
            assert_eq!(
                book.record_recheck(ID, outcome, Some("permission_error"), at, &settings()),
                HealthTransition::Rechecked
            );
            let record = book.record(ID).unwrap();
            assert!(record.needs_operator(), "the mark stands");
            assert_eq!(i64::from(record.rechecks), round);
            assert_eq!(record.next_recheck_at_ms, Some(at + hour));
            assert!(book.rechecks_due(at + hour - 1, &settings()).is_empty());
            assert_eq!(book.rechecks_due(at + hour, &settings()), [ID]);
        }
    }

    #[test]
    fn a_recheck_detail_that_is_not_an_error_code_is_dropped() {
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 0, &settings());
        book.record_recheck(
            ID,
            RecheckOutcome::Refused,
            Some("OAuth authentication is currently not allowed"),
            MIN,
            &settings(),
        );
        assert_eq!(book.record(ID).unwrap().last_recheck_detail, None);
    }

    #[test]
    fn the_recheck_interval_is_clamped_to_ten_minutes_and_a_day() {
        let interval = |text: Option<u64>| {
            settings().with_recheck_interval(text.map(Duration::from_secs)).recheck_interval
        };
        assert_eq!(interval(None), DEFAULT_RECHECK_INTERVAL);
        assert_eq!(interval(Some(60)), MIN_RECHECK_INTERVAL);
        assert_eq!(interval(Some(30 * 60)), Duration::from_secs(30 * 60));
        assert_eq!(interval(Some(100 * 3600)), MAX_RECHECK_INTERVAL);
    }

    #[test]
    fn a_recheck_after_a_verification_ended_the_mark_changes_nothing() {
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 0, &settings());
        book.record_verified(ID, MIN);
        assert_eq!(
            book.record_recheck(ID, RecheckOutcome::Refused, None, 2 * MIN, &settings()),
            HealthTransition::Unchanged
        );
        assert_eq!(book.record(ID).unwrap().rechecks, 0);
    }

    #[test]
    fn an_ended_refusal_is_kept_thirty_days_and_another_episode_a_day() {
        let day = 24 * 60 * MIN;
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 0, &settings());
        book.record_recheck(ID, RecheckOutcome::Restored, Some("200"), MIN, &settings());
        book.record_auth_failure("codex:b", "x", 0, &settings());
        book.record_success("codex:b", 1_000);
        assert_eq!(
            book.clone().prune(2 * day),
            1,
            "the day-old ordinary episode goes"
        );
        let mut kept = book.clone();
        kept.prune(30 * day);
        assert!(
            kept.record(ID).is_some(),
            "exactly 30 days after it ended: kept"
        );
        assert!(kept.record("codex:b").is_none());
        kept.prune(30 * day + MIN + 1);
        assert!(kept.record(ID).is_none(), "past 30 days: dropped");
    }

    #[test]
    fn fields_a_later_build_wrote_survive_a_rewrite() {
        let json = serde_json::json!({
            "format": ACCOUNT_HEALTH_FORMAT,
            "written_at_ms": 5,
            "future_top": {"a": 1},
            "accounts": [{
                "account_id": ID, "state": "unhealthy", "cause": "organization_refused",
                "failure_class": ORGANIZATION_REFUSED_CLASS, "failures": 1,
                "first_failure_at_ms": 0, "last_failure_at_ms": 0, "unhealthy_at_ms": 0,
                "window_ms": 1, "min_failures": 2, "future_field": "kept",
                "last_recheck_outcome": "something_new"
            }]
        });
        let file: AccountHealthFile = serde_json::from_value(json).unwrap();
        let book = AccountHealthBook::from_file(file);
        let rewritten = serde_json::to_value(book.to_file(10)).unwrap();
        assert_eq!(rewritten["future_top"], serde_json::json!({"a": 1}));
        assert_eq!(rewritten["accounts"][0]["future_field"], "kept");
    }

    #[test]
    fn durations_are_short() {
        assert_eq!(short_duration(180_000), "3m");
        assert_eq!(short_duration(190_000), "3m10s");
        assert_eq!(short_duration(45_000), "45s");
        assert_eq!(short_duration(3_720_000), "1h2m");
    }

    /// § Accounts their organization refuses, rule 1: concurrent capture
    /// proxies each record their refusal in the launch health file, and
    /// neither loses the other's; a repeated refusal moves the mark.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn launch_refusals_from_concurrent_sessions_are_all_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ids: Vec<String> = (0..8).map(|n| format!("claude:refused-{n}")).collect();
        let tasks: Vec<_> = ids
            .iter()
            .map(|id| {
                let (dir, id) = (dir.path().to_path_buf(), id.clone());
                tokio::spawn(async move {
                    record_launch_organization_refusal(&dir, &id, 10 * MIN).await
                })
            })
            .collect();
        for task in tasks {
            assert_eq!(
                task.await.expect("task").expect("recorded"),
                HealthTransition::BecameUnhealthy
            );
        }
        let refusals = organization_refusals(dir.path());
        assert_eq!(refusals.keys().cloned().collect::<Vec<_>>(), ids);
        let again = record_launch_organization_refusal(dir.path(), &ids[0], 20 * MIN)
            .await
            .expect("recorded");
        assert_eq!(again, HealthTransition::Unchanged);
        let record = &organization_refusals(dir.path())[&ids[0]];
        assert_eq!(record.unhealthy_at_ms, Some(20 * MIN));
        assert_eq!(record.refused_since(), 10 * MIN);
        assert_eq!(record.failure_class, ORGANIZATION_REFUSED_CLASS);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(launch_account_health_path(dir.path()))
                .expect("the file")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "the file is private");
        }
    }

    /// Rule 2: the refusals in force come from both files of the store, the
    /// later one kept where both name an account; an ordinary unhealthy
    /// account (persistent `401`s) is not one, nor is an ended refusal.
    #[tokio::test]
    async fn the_refusals_in_force_read_both_files_of_the_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut remote = AccountHealthBook::new();
        remote.record_organization_refusal("claude:both", 5 * MIN, &settings());
        remote.record_organization_refusal("claude:remote-only", 5 * MIN, &settings());
        remote.record_organization_refusal("claude:ended", 5 * MIN, &settings());
        remote.record_verified("claude:ended", 6 * MIN);
        for at in [MIN, 3 * MIN, 5 * MIN] {
            remote.record_auth_failure("claude:plain-401", "authentication_error", at, &settings());
        }
        assert!(remote.is_unhealthy("claude:plain-401"));
        write_account_health(dir.path(), &remote.to_file(7 * MIN))
            .await
            .expect("written");
        record_launch_organization_refusal(dir.path(), "claude:both", 9 * MIN)
            .await
            .expect("recorded");

        let refusals = organization_refusals(dir.path());
        assert_eq!(
            refusals.keys().map(String::as_str).collect::<Vec<_>>(),
            ["claude:both", "claude:remote-only"]
        );
        assert_eq!(refusals["claude:both"].unhealthy_at_ms, Some(9 * MIN));
    }

    /// Rule 1, "From a sandbox": a marker counts only for the account its
    /// session's launch record names, is consumed once, and the import walks
    /// the store's own launch records; anything else is dropped with a
    /// reason (oversized, malformed, a symlink, another account), and a
    /// record whose capture directory is gone is pruned.
    #[tokio::test]
    async fn refusal_markers_count_only_for_their_sessions_account_and_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("credentials");
        std::fs::create_dir_all(&store).expect("store");
        let capture = |name: &str| {
            let path = dir.path().join("capture").join(name);
            std::fs::create_dir_all(&path).expect("capture dir");
            path
        };
        let (own, other, big, bad, link, gone, stray) = (
            capture("own"),
            capture("other"),
            capture("big"),
            capture("bad"),
            capture("link"),
            capture("gone"),
            capture("stray"),
        );
        for path in [&own, &other, &big, &bad, &link, &gone] {
            write_launch_capture_record(&store, path, "claude:launched").expect("record");
        }
        write_organization_refusal_marker(&own, "claude:launched", 10 * MIN, "api.anthropic.com")
            .expect("marker");
        write_organization_refusal_marker(&other, "claude:victim", 10 * MIN, "api.anthropic.com")
            .expect("marker");
        std::fs::write(big.join(ORGANIZATION_REFUSAL_MARKER_FILE), vec![b' '; 2048]).expect("big");
        std::fs::write(
            bad.join(ORGANIZATION_REFUSAL_MARKER_FILE),
            b"{\"format\":1}",
        )
        .expect("bad");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            own.join(ORGANIZATION_REFUSAL_MARKER_FILE),
            link.join(ORGANIZATION_REFUSAL_MARKER_FILE),
        )
        .expect("symlink");
        std::fs::remove_dir_all(&gone).expect("expire");
        // A marker no launch record of this store names is another store's.
        write_organization_refusal_marker(&stray, "claude:launched", 10 * MIN, "api.anthropic.com")
            .expect("marker");

        let import = import_organization_refusal_markers(&store, 20 * MIN).await.expect("import");
        assert_eq!(import.recorded, ["claude:launched"]);
        assert_eq!(
            import.pruned, 1,
            "the record of the expired capture directory"
        );
        let dropped = import.dropped.join("\n");
        for why in ["another account", "byte cap", "does not parse"] {
            assert!(dropped.contains(why), "{why}: {dropped}");
        }
        #[cfg(unix)]
        assert!(dropped.contains("symbolic link"), "{dropped}");
        let refusals = organization_refusals(&store);
        assert_eq!(
            refusals.keys().cloned().collect::<Vec<_>>(),
            ["claude:launched"]
        );
        assert_eq!(refusals["claude:launched"].unhealthy_at_ms, Some(10 * MIN));
        for path in [&own, &other, &big, &bad] {
            assert!(
                !path.join(ORGANIZATION_REFUSAL_MARKER_FILE).exists(),
                "{path:?} consumed"
            );
        }
        assert!(
            stray.join(ORGANIZATION_REFUSAL_MARKER_FILE).exists(),
            "another store's marker"
        );
        assert!(
            dropped.lines().all(|line| !line.contains("claude:victim")),
            "no content"
        );

        // Consumed once: a second import records nothing.
        let again = import_organization_refusal_markers(&store, 30 * MIN).await.expect("import");
        assert!(again.recorded.is_empty(), "{again:?}");
    }

    /// Rule 1, "From a sandbox": what the sandboxed agent can put in its
    /// capture directory in place of a marker (a FIFO, a symbolic link to
    /// `/dev/zero`, an oversized file) is refused without blocking or
    /// reading without bound, each for its own reason, and removed. The
    /// import runs on its own thread under a deadline: a read that blocked
    /// would hang every launch's selection, which waits on this lock.
    #[cfg(unix)]
    #[test]
    fn a_marker_that_is_a_fifo_a_device_link_or_oversized_is_refused_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("credentials");
        std::fs::create_dir_all(&store).expect("store");
        let capture = |name: &str| {
            let path = dir.path().join("capture").join(name);
            std::fs::create_dir_all(&path).expect("capture dir");
            write_launch_capture_record(&store, &path, "claude:launched").expect("record");
            path
        };
        let (fifo, device, big) = (capture("fifo"), capture("device"), capture("big"));
        let fifo_marker = std::ffi::CString::new(
            fifo.join(ORGANIZATION_REFUSAL_MARKER_FILE)
                .into_os_string()
                .into_encoded_bytes(),
        )
        .expect("a path");
        // SAFETY: a NUL-terminated path; mkfifo only creates the node.
        assert_eq!(
            unsafe { libc::mkfifo(fifo_marker.as_ptr(), 0o600) },
            0,
            "mkfifo"
        );
        std::os::unix::fs::symlink("/dev/zero", device.join(ORGANIZATION_REFUSAL_MARKER_FILE))
            .expect("symlink");
        std::fs::write(
            big.join(ORGANIZATION_REFUSAL_MARKER_FILE),
            vec![b'{'; 64 * 1024],
        )
        .expect("big");

        let (sender, receiver) = std::sync::mpsc::channel();
        let store_for_import = store.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let import = runtime.block_on(import_organization_refusal_markers(
                &store_for_import,
                20 * MIN,
            ));
            let _ = sender.send(import);
        });
        let import = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the import finished: no marker blocked it")
            .expect("import");
        assert!(import.recorded.is_empty(), "{import:?}");
        let dropped = import.dropped.join("\n");
        let reason = |capture: &Path| {
            import
                .dropped
                .iter()
                .find(|line| line.contains(&*capture.to_string_lossy()))
                .cloned()
                .unwrap_or_else(|| panic!("no reason for {capture:?}: {dropped}"))
        };
        assert!(reason(&fifo).contains("not a regular file"), "{dropped}");
        assert!(reason(&device).contains("symbolic link"), "{dropped}");
        assert!(reason(&big).contains("byte cap"), "{dropped}");
        for path in [&fifo, &device, &big] {
            assert!(
                std::fs::symlink_metadata(path.join(ORGANIZATION_REFUSAL_MARKER_FILE)).is_err(),
                "{path:?}: the entry is removed"
            );
        }
    }

    /// Rule 1, "From a sandbox": the capture directory is reached without
    /// following a symbolic link in ANY component of its path. Here the
    /// sandboxed agent swaps the session's parent directory for a link to a
    /// directory of its own holding a marker for the same account: the
    /// import refuses it, records nothing, and never touches that marker.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_capture_directory_reached_through_a_symlinked_parent_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = dir.path().join("credentials");
        std::fs::create_dir_all(&store).expect("store");
        let parent = dir.path().join("cap");
        let session = parent.join("session");
        std::fs::create_dir_all(&session).expect("capture dir");
        write_launch_capture_record(&store, &session, "claude:launched").expect("record");

        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("session")).expect("the agent's directory");
        write_organization_refusal_marker(
            &elsewhere.join("session"),
            "claude:launched",
            10 * MIN,
            "api.anthropic.com",
        )
        .expect("marker");
        std::fs::rename(&parent, dir.path().join("cap-moved")).expect("move the parent away");
        std::os::unix::fs::symlink(&elsewhere, &parent).expect("a symlinked parent");

        let import = import_organization_refusal_markers(&store, 20 * MIN).await.expect("import");
        assert!(import.recorded.is_empty(), "nothing recorded: {import:?}");
        let dropped = import.dropped.join("\n");
        assert!(dropped.contains("symbolic link"), "{dropped}");
        assert!(
            elsewhere.join("session").join(ORGANIZATION_REFUSAL_MARKER_FILE).exists(),
            "the marker behind the link is never read or removed"
        );
    }

    /// Rule 2: a refusal file that exists but cannot be read is reported,
    /// never silently read as no refusals.
    #[tokio::test]
    async fn an_unreadable_refusal_file_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        record_launch_organization_refusal(dir.path(), "claude:a", 10 * MIN)
            .await
            .expect("record");
        assert!(organization_refusals_checked(dir.path()).1.is_empty());
        std::fs::write(launch_account_health_path(dir.path()), b"not json").expect("corrupt");
        let (refusals, problems) = organization_refusals_checked(dir.path());
        assert!(refusals.is_empty());
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("does not parse"), "{problems:?}");
        assert!(
            !problems[0].contains("not json"),
            "never the content: {problems:?}"
        );
        // A corrupt file is never replaced by an import: the markers wait.
        let capture = dir.path().join("capture");
        std::fs::create_dir_all(&capture).expect("capture");
        write_launch_capture_record(dir.path(), &capture, "claude:a").expect("record");
        write_organization_refusal_marker(&capture, "claude:a", 10 * MIN, "api.anthropic.com")
            .expect("marker");
        let import =
            import_organization_refusal_markers(dir.path(), 20 * MIN).await.expect("import");
        assert!(
            import.recorded.is_empty() && !import.dropped.is_empty(),
            "{import:?}"
        );
        assert!(
            capture.join(ORGANIZATION_REFUSAL_MARKER_FILE).exists(),
            "the marker waits"
        );
    }

    /// Rule 3: only a verification after the latest refusal ends it.
    #[test]
    fn a_refusal_ends_only_by_a_verification_after_its_latest_mark() {
        let mut book = AccountHealthBook::new();
        book.record_organization_refusal(ID, 10 * MIN, &settings());
        book.record_organization_refusal(ID, 20 * MIN, &settings());
        let record = book.record(ID).expect("the record");
        assert!(!record.refusal_ended_by_verification(5 * MIN));
        assert!(!record.refusal_ended_by_verification(15 * MIN));
        assert!(!record.refusal_ended_by_verification(20 * MIN));
        assert!(record.refusal_ended_by_verification(20 * MIN + 1));
    }
}
