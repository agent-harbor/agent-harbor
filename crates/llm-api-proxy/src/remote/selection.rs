// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Proxy-side account selection for capture sessions
//! (`specs/Remote-LLM-Proxy-Account-Selection.md`, decisions Q33-Q38;
//! RLP-AREQ1, RLP-AREQ6, `RAR-AREQ4`, `RAR-AREQ6`).
//!
//! The selection policy is the one local launches use
//! (`ah_credentials::selection`, `SelectionStrategy::Balanced`); this module
//! feeds it what the proxy host knows and orders the accounts a capture
//! session tries:
//!
//! 1. a named account (resolved by the caller, never here);
//! 2. the proxy's affinity record for the AH session id, then its record of
//!    the agent conversation the launch continues (decision Q119), then the
//!    device's `associated_account` hint — when still a permitted, active
//!    account;
//! 3. the scored selection over the permitted, active accounts that the
//!    [`LimitBook`] does not hold as limited, with the fleet-wide live load,
//!    the per-account cap and preference tiers (policy-preferred, then the
//!    host's configured default);
//! 4. the load fallback: the least-loaded permitted account; ties among the
//!    least-loaded go by preference tier, then earliest weekly reset, then
//!    name ([`ah_credentials::rank_load_fallback`], `MAS-AREQ7`).
//!
//! [`candidate_order_admitted`] adds the five-hour admission stage (stage 2 of
//! `MAS-INV1`) to step 3, through the selection library's own entry point
//! ([`ah_credentials::select_assignments_admitted`]), so the proxy host and
//! the local launcher decide admission with the same code (`MAS-INV7`): an
//! account the gate denies is never ranked by the score, a tier or the
//! overdue boost, and never reached by the load fallback; when nothing passes,
//! an interactive opening is overridden onto the lowest-load account
//! (`five_hour_override`) and any other opening is deferred (`409
//! remote_proxy_admission_deferred`, [`AdmittedOrder::deferred`]).
//!
//! [`candidate_order`] is pure (no I/O, no clock but `now`), so the order is
//! unit-tested here; `RegistryCredentialSource::select` (`super::injection`)
//! resolves the accounts it returns, in order, until one can be presented.
//!
//! The [`LimitBook`] is the proxy process's in-memory telemetry (Q38): the
//! latest windows parsed from the limit headers of the responses it serves,
//! and the accounts it holds as limited after a limit or credential fault.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    ObservedAccount, WindowKind, WindowObservation, WindowValues, account_id, limit_provider_for,
    parse_limit_headers,
};
use ah_credentials::account_health::HealthSettings;
use ah_credentials::config::EffectiveRepoLlmPolicy;
use ah_credentials::routing::ConfiguredAccount;
use ah_credentials::{
    Account, AccountCandidate, AccountStatus, LiveSessionCounts, LoadFallbackDecider,
    NoPermittedAccountError, OverdueBoostSettings, PolicyWeights, RotationState,
    StoreLimitSnapshots, filter_candidates_by_repo_policy, rank_load_fallback,
    reset_ordering_decided_with_tiers, select_assignments_with_tiers,
};
use ah_credentials::{
    AdmissionInputs, AdmissionWait, SlotAdmission,
    admission::{GateStateRow, GatingWindow},
    reset_ordering_decided_admitted, select_assignments_admitted,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};

use crate::account_limits::AccountLimitSink;

/// A capture session counts toward its account's live load (the
/// per-account cap and `concurrent_sessions` of the scored selection) until
/// this long after its last answered inference request (MAS-AREQ10: "a
/// session truly idle after 3 hours of no inference").
pub const LIVE_INFERENCE_WINDOW: Duration = Duration::from_secs(3 * 60 * 60);

/// A capture session that has made no inference request yet counts toward
/// its account's live load for this long after it was issued (MAS-AREQ10's
/// proposed grace).
pub const LIVE_GRACE_WITHOUT_INFERENCE: Duration = Duration::from_secs(30 * 60);

/// A reopening of an AH session continues its capture session (no new
/// binding) when that session is open and was used within this long
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` step 3); unchanged by
/// MAS-AREQ10, whatever the session's inference age.
pub const CONTINUING_SESSION_WINDOW: Duration = Duration::from_secs(30 * 60);

/// How long an account that hit a limit without a reset time, or answered
/// an account-level `403` (suspended, out of credit), is held back from
/// selection. A `401` is not held back here: account health decides on it
/// (decision Q95, [`super::health`]).
pub const BACKOFF_WITHOUT_RESET: Duration = Duration::from_secs(5 * 60);

/// Most wait-out holds of one request: replays on an account the request has
/// tried already (decision Q94). Switches are not counted here: each one
/// moves to an account the request has not tried, so they are bounded by the
/// number of accounts the session may use, and an account the limit book
/// holds as limited is skipped without an upstream request at all.
pub const MAX_HOLDS_PER_REQUEST: u32 = 4;

/// The safety bound on the replays of one request that has tried `tried`
/// distinct accounts: one attempt per account tried plus
/// [`MAX_HOLDS_PER_REQUEST`] holds (decision Q94), so one replay fewer than
/// that, as the first attempt is no replay. A request on one account is
/// held at most [`MAX_HOLDS_PER_REQUEST`] times, as before Q94. `tried` never
/// exceeds the accounts the session may use, so the bound grows with them
/// instead of stopping a roll-over at a fixed count.
pub fn replay_bound(tried: usize) -> u32 {
    u32::try_from(tried)
        .unwrap_or(u32::MAX)
        .saturating_sub(1)
        .saturating_add(MAX_HOLDS_PER_REQUEST)
}

/// Largest fault body the proxy reads to classify it; a larger one is
/// passed on untouched.
pub const MAX_INSPECTED_FAULT_BODY_BYTES: usize = 64 * 1024;

/// The device id the limit book attributes its observations to. The server
/// a reporting book posts them to ignores it and stores them under the
/// proxy's own device, `proxy:<service token id>` (milestone AL17).
pub(crate) const LIMIT_BOOK_DEVICE: &str = "remote-proxy";

/// Why a capture session is bound to its account (`selection_reason` of the
/// capture-session answer, `account_source` of `session.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReason {
    /// The device named it (`--account`).
    Named,
    /// The proxy's affinity record for the AH session id.
    SessionAffinity,
    /// The proxy's record of the agent conversation the launch continues
    /// (`continues_native_session`, decision Q119).
    NativeSessionAffinity,
    /// The device's persisted `associated_account` hint.
    AssociatedAccount,
    /// The scored selection had one candidate.
    OnlyAccount,
    /// The scored selection ranked it first.
    Policy,
    /// Every candidate was at the cap, backed off or limited; the least
    /// loaded permitted account.
    LoadFallback,
    /// A runtime switch moved the session to it.
    Switched,
    /// No account passed the five-hour admission gate and the opening is
    /// never refused (an interactive one, or a runtime re-bind): the account
    /// with the lowest gate load (`#mas-admission` § When no account passes).
    FiveHourOverride,
    /// As [`SelectionReason::FiveHourOverride`], when the gate that denied the
    /// account is its weekly one (`MAS-AREQ9`, `#mas-weekly-admission`): the
    /// library's `weekly_override`.
    WeeklyOverride,
    /// No account could take the opening within its concurrency bound (the
    /// fail-safe cap), none was refused by the gate, and the opening is
    /// interactive: the account the library chose, above its bound
    /// (`cap_override`, the reasoned override of the fail-safe; the
    /// manager's answer of 2026-11-17).
    CapOverride,
}

impl SelectionReason {
    /// Every reason, in declaration order: the closed `reason` label set of
    /// the binding families.
    pub const ALL: [Self; 11] = [
        Self::Named,
        Self::SessionAffinity,
        Self::NativeSessionAffinity,
        Self::AssociatedAccount,
        Self::OnlyAccount,
        Self::Policy,
        Self::LoadFallback,
        Self::Switched,
        Self::FiveHourOverride,
        Self::WeeklyOverride,
        Self::CapOverride,
    ];

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Named => "named",
            Self::SessionAffinity => "session_affinity",
            Self::NativeSessionAffinity => "native_session_affinity",
            Self::AssociatedAccount => "associated_account",
            Self::OnlyAccount => "only_account",
            Self::Policy => "policy",
            Self::LoadFallback => "load_fallback",
            Self::Switched => "switched",
            Self::FiveHourOverride => "five_hour_override",
            Self::WeeklyOverride => "weekly_override",
            Self::CapOverride => "cap_override",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.as_str() == text)
    }
}

/// The selection and switching settings of the proxy host's configuration
/// file (`serve-remote --credentials-config`): `[credentials.selection]`,
/// `[credentials.switching]` and `[credentials.interventions]`.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionSettings {
    /// `max-concurrent-per-account` (at least 1).
    pub max_concurrent_per_account: u32,
    /// `[credentials.selection.overdue-boost]`: the depletion target, time
    /// constant and scale per agent and the target per account of the
    /// expiry-weighted ordering (`MAS-AREQ7`). The defaults when unset or
    /// unusable.
    pub overdue: OverdueBoostSettings,
    /// `wait-out-session-limit-up-to`.
    pub wait_out_up_to: Duration,
    /// `auth-failure-persists-for` and `auth-failure-min-count`: when `401`s
    /// mark an account unhealthy (decision Q95).
    pub health: HealthSettings,
    /// `[credentials.interventions]`, the keys the proxy host reads.
    pub interventions: InterventionSettings,
}

/// The remote proxy host's `[credentials.interventions]`
/// (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration flags
/// (ACS-M2)). The default is today's behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterventionSettings {
    /// `substitution = "recorded"`: substitute only for an agent version
    /// whose strategy row records an intervention.
    pub substitution_recorded_only: bool,
    /// `borrowed-logins`: OpenCode and Goose sessions may be served by held
    /// Codex and grok logins.
    pub borrowed_logins: bool,
    /// `answer-auth`: the proxy answers the agent's auth requests, so the
    /// accounts that need them are served.
    pub answer_auth: bool,
}

impl InterventionSettings {
    /// What an unreadable configuration file, or a malformed table, is read
    /// as: recorded substitution only, no borrowed logins, no auth answers.
    pub fn strictest() -> Self {
        Self {
            substitution_recorded_only: true,
            borrowed_logins: false,
            answer_auth: false,
        }
    }
}

impl Default for InterventionSettings {
    fn default() -> Self {
        Self {
            substitution_recorded_only: false,
            borrowed_logins: true,
            answer_auth: true,
        }
    }
}

impl Default for SelectionSettings {
    fn default() -> Self {
        Self {
            max_concurrent_per_account: PolicyWeights::default().max_concurrent_per_account,
            overdue: OverdueBoostSettings::default(),
            wait_out_up_to: crate::rate_limit_wait::DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO,
            health: HealthSettings::default(),
            interventions: InterventionSettings::default(),
        }
    }
}

impl SelectionSettings {
    /// The settings of an Agent Harbor configuration document's
    /// `[credentials]` table. A missing key keeps its default; a malformed
    /// table is reported (by name only) and keeps the defaults.
    pub fn from_document(document: &toml::Table) -> Self {
        let mut settings = Self::default();
        let credentials = document.get("credentials").and_then(toml::Value::as_table);
        let table = |name: &str| credentials.and_then(|table| table.get(name)).cloned();
        if let Some(value) = table("selection") {
            match value.try_into::<ah_credentials::config::CredentialSelectionConfig>() {
                Ok(selection) => {
                    if let Some(cap) = selection.max_concurrent_per_account {
                        settings.max_concurrent_per_account = cap.max(1);
                    }
                    // A table that cannot be used keeps the defaults (the
                    // boost stays on its shipped N, τ and B); the error
                    // names the key and never quotes a value of the file.
                    match OverdueBoostSettings::from_config(selection.overdue_boost.as_ref()) {
                        Ok(overdue) => settings.overdue = overdue,
                        Err(error) => tracing::warn!(
                            %error,
                            "the proxy host's overdue-boost settings are invalid; using the defaults"
                        ),
                    }
                }
                Err(_) => tracing::warn!(
                    "[credentials.selection] of the proxy host's configuration is invalid; \
                     using the default cap and overdue-boost settings"
                ),
            }
        }
        if let Some(value) = table("switching") {
            match value.try_into::<ah_credentials::config::CredentialSwitchingConfig>() {
                Ok(switching) => {
                    if let Some(threshold) = switching.wait_out_session_limit_up_to {
                        settings.wait_out_up_to = threshold.duration();
                    }
                    settings.health = HealthSettings::from_config(
                        switching.auth_failure_persists_for.map(|window| window.duration()),
                        switching.auth_failure_min_count,
                    )
                    .with_recheck_interval(
                        switching
                            .organization_refusal_recheck_interval
                            .map(|every| every.duration()),
                    );
                }
                Err(_) => tracing::warn!(
                    "[credentials.switching] of the proxy host's configuration is invalid; \
                     using the default wait-out threshold"
                ),
            }
        }
        if let Some(value) = table("interventions") {
            match value.try_into::<ah_credentials::config::CredentialInterventionsConfig>() {
                Ok(interventions) => {
                    let defaults = InterventionSettings::default();
                    settings.interventions = InterventionSettings {
                        substitution_recorded_only: interventions.substitution
                            == Some(ah_credentials::config::SubstitutionPolicy::Recorded),
                        borrowed_logins: interventions
                            .borrowed_logins
                            .unwrap_or(defaults.borrowed_logins),
                        answer_auth: interventions.answer_auth.unwrap_or(defaults.answer_auth),
                    };
                }
                // Fail closed: an operator who wrote the table meant to
                // restrict something, and a misspelling must not read as
                // "restrict nothing".
                Err(_) => {
                    tracing::warn!(
                        "[credentials.interventions] of the proxy host's configuration is \
                         invalid; substituting for recorded versions only, without borrowed \
                         logins or auth answers"
                    );
                    settings.interventions = InterventionSettings::strictest();
                }
            }
        }
        settings
    }

    /// The settings of the configuration file at `path` (defaults when it
    /// cannot be read or parsed; the reason is logged without the content).
    pub fn from_file(path: Option<&Path>) -> Self {
        let Some(path) = path else {
            return Self::default();
        };
        match std::fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str::<toml::Table>(&text).ok())
        {
            Some(document) => Self::from_document(&document),
            None => {
                tracing::warn!(
                    path = %path.display(),
                    "cannot read the proxy host's configuration; using the default selection \
                     settings, and the strictest [credentials.interventions]"
                );
                // A half-written edit must not lift a restriction the file
                // was meant to keep (open tunnels read these per request).
                Self {
                    interventions: InterventionSettings::strictest(),
                    ..Self::default()
                }
            }
        }
    }

    /// The scored selection's weights under these settings, before any
    /// agent's overdue-boost override ([`Self::weights_for`]).
    pub fn weights(&self) -> PolicyWeights {
        // The one shared conversion of the configured cap (`MAS-INV7`): the
        // local launcher builds its base weights through it too.
        PolicyWeights::with_configured_cap(Some(self.max_concurrent_per_account))
    }

    /// The scored selection's weights for sessions of `agent`: [`Self::weights`]
    /// with the operator's overdue-boost `N`, `τ` and `B` for that agent
    /// (`MAS-AREQ7`), by the library the local launcher uses too (`MAS-INV7`).
    pub fn weights_for(&self, agent: &AgentSoftware) -> PolicyWeights {
        self.overdue.weights_for(self.weights(), agent)
    }
}

/// The proxy's in-memory account telemetry (decision Q38), and, when the
/// proxy is linked to a server, the reporter that hands every window it
/// parses to the server (sink (c), milestone AL17,
/// [`LimitBook::set_reporter`]).
#[derive(Debug, Default)]
pub struct LimitBook {
    inner: Mutex<BookInner>,
    reporter: std::sync::OnceLock<Arc<dyn AccountLimitSink>>,
    /// Account health (decision Q95): which accounts `401`s marked
    /// unhealthy. Selection holds them back like limited accounts.
    health: super::health::AccountHealthMonitor,
}

/// Identifies which hold slot of an account is held back from selection.
///
/// Account-wide plan windows (`scope.is_empty() && ah_account_limits::is_plan_limit`)
/// have independent slots keyed by [`WindowKind`], so partial recovery on one
/// window clears or shortens only that window without lifting a sibling window
/// that is still limited. Windowless limits (`LimitWithoutReset`, body-only or
/// `Retry-After`-only resets, and account-level `403` backoffs) use
/// [`Self::Windowless`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HoldKey {
    /// An account-wide plan window (`scope == ""`, `window_kind != WindowKind::Overage`).
    Window(WindowKind),
    /// A hold without a specific account-wide plan window.
    Windowless,
}

/// Wall-clock and optional monotonic timestamp of a request start or response
/// observation.
///
/// When both sides carry an [`std::time::Instant`] (live proxy traffic inside
/// one process), the monotonic `Instant` resolves sub-millisecond ordering and
/// tolerates wall-clock adjustments. Otherwise (unit tests with synthetic Unix
/// milliseconds and cross-host `LimitView` comparisons) `timestamp_ms` decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObservationTime {
    /// Unix timestamp in milliseconds.
    pub timestamp_ms: i64,
    /// Optional monotonic instant captured in this process.
    pub instant: Option<std::time::Instant>,
}

impl ObservationTime {
    /// Create a timestamp from Unix milliseconds alone (no monotonic instant).
    pub fn from_ms(timestamp_ms: i64) -> Self {
        Self {
            timestamp_ms,
            instant: None,
        }
    }

    /// Capture the current wall-clock and monotonic time.
    pub fn now() -> Self {
        Self {
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            instant: Some(std::time::Instant::now()),
        }
    }

    /// Combine a Unix millisecond timestamp with an optional monotonic instant.
    pub fn from_parts(timestamp_ms: i64, instant: Option<std::time::Instant>) -> Self {
        Self {
            timestamp_ms,
            instant,
        }
    }

    /// Whether `self` is strictly newer than `other`.
    pub fn is_strictly_after(self, other: Self) -> bool {
        match (self.instant, other.instant) {
            (Some(a), Some(b)) => a > b,
            _ => self.timestamp_ms > other.timestamp_ms,
        }
    }

    /// Whether `self` is at least as new as `other`.
    pub fn is_at_or_after(self, other: Self) -> bool {
        match (self.instant, other.instant) {
            (Some(a), Some(b)) => a >= b,
            _ => self.timestamp_ms >= other.timestamp_ms,
        }
    }
}

/// Per-window summary returned by [`LimitBook::account_plan_window_states`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanWindowState {
    /// Latest observation timestamp (Unix ms) across `windows` and `holds`.
    pub observed_at_ms: i64,
    /// Active hold deadline (Unix ms) if this window is currently held.
    pub hold_until_ms: Option<i64>,
}

/// Snapshot of an account's local plan-window and windowless holds at one
/// instant, used by `account_limited_until` to reconcile symmetrically with a
/// synced `LimitView`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountHoldState {
    /// Account-wide plan windows (`scope == ""`, excluding `overage`).
    pub plan_windows: HashMap<WindowKind, PlanWindowState>,
    /// Active windowless hold deadline (Unix ms), if any.
    pub windowless_until_ms: Option<i64>,
}

/// One timestamped hold entry inside [`LimitBook`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldRecord {
    /// When the fault or limiting reading that recorded this hold was observed.
    pub recorded_at: ObservationTime,
    /// Until when (Unix ms) this hold keeps the account out of selection.
    pub until_ms: i64,
}

#[derive(Debug, Default)]
struct BookInner {
    /// `<agent>:<name>` -> hold slot -> timestamped hold record.
    holds: HashMap<String, HashMap<HoldKey, HoldRecord>>,
    /// `<agent>:<name>` -> (window kind, scope) -> latest values.
    windows: HashMap<String, HashMap<(WindowKind, String), WindowValues>>,
    /// `<agent>:<name>` -> (window kind, scope) -> `started_at` of the request
    /// whose response populated `windows`, guarding against out-of-order slow
    /// responses overwriting newer readings while still accepting normal
    /// overlapping concurrent requests (`t0 < t1 < t2 < t3`).
    window_started_at: HashMap<String, HashMap<(WindowKind, String), ObservationTime>>,
    /// `<agent>:<name>` -> `started_at` of the latest successful (`2xx`)
    /// inference request, preventing a late/slow `429` or `403` from
    /// resurrecting a windowless hold after a newer inference succeeded.
    last_inference_success_started: HashMap<String, ObservationTime>,
    /// `<agent>:<name>` -> the account's closed state of the five-hour
    /// admission gate (`account_gate_state`, in memory at the proxy host:
    /// `specs/Credentials-Management.md` § Five-hour admission). No row is
    /// open, so a restart only forgets the hysteresis.
    gate_states: HashMap<String, GateStateRow>,
    /// `<agent>:<name>` -> the concurrency bound the admission stage held the
    /// account to at the latest selection that weighed it (OBS-AREQ17, the
    /// cap in force). Reported only; no selection reads it back.
    bounds: HashMap<String, u32>,
    /// (`<agent>:<name>`, limit-event window label) -> until when (Unix ms)
    /// the account-window is in its current limit episode (OBS-AREQ17,
    /// `account_limit_events_total`): an episode opens when the window enters
    /// a limit and ends when a reading shows it not limited, or at its
    /// `until`. Reported only; no selection reads it.
    limit_episodes: HashMap<(String, &'static str), i64>,
}

/// The `window` label of a limit event (`account_limit_events_total`) for an
/// account-wide window of `kind`.
pub fn limit_event_window(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Rolling5h => LIMIT_WINDOW_ROLLING_5H,
        WindowKind::Weekly => LIMIT_WINDOW_WEEKLY,
        _ => LIMIT_WINDOW_OTHER,
    }
}

/// The `window` label of a limit event for the window a provider's limit
/// answer named ([`ah_credentials::limit_reset::LimitReset::limiting_window`]).
pub fn limit_event_window_of(window: &ah_credentials::limit_reset::LimitWindow) -> &'static str {
    match window {
        ah_credentials::limit_reset::LimitWindow::FiveHour => LIMIT_WINDOW_ROLLING_5H,
        ah_credentials::limit_reset::LimitWindow::SevenDay => LIMIT_WINDOW_WEEKLY,
        ah_credentials::limit_reset::LimitWindow::Other(_) => LIMIT_WINDOW_OTHER,
    }
}

/// The weekly window's limit-event label.
pub const LIMIT_WINDOW_WEEKLY: &str = "weekly";
/// The 5-hour window's limit-event label.
pub const LIMIT_WINDOW_ROLLING_5H: &str = "rolling_5h";
/// Every other window's (and an unnamed one's) limit-event label.
pub const LIMIT_WINDOW_OTHER: &str = "other";
/// The closed `window` label set of `account_limit_events_total`.
pub const LIMIT_EVENT_WINDOWS: [&str; 3] = [
    LIMIT_WINDOW_WEEKLY,
    LIMIT_WINDOW_ROLLING_5H,
    LIMIT_WINDOW_OTHER,
];

/// Open the limit episode of `key` until `until_ms`: whether it is a new one
/// (none was open at `now_ms`). An open episode is extended, never shortened.
fn open_limit_episode(
    episodes: &mut HashMap<(String, &'static str), i64>,
    key: (String, &'static str),
    until_ms: i64,
    now_ms: i64,
) -> bool {
    let open = episodes.get(&key).is_some_and(|until| *until > now_ms);
    let until = episodes.entry(key).or_insert(until_ms);
    *until = if open {
        (*until).max(until_ms)
    } else {
        until_ms
    };
    !open
}

impl LimitBook {
    fn lock(&self) -> std::sync::MutexGuard<'_, BookInner> {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The process's account health (decision Q95).
    pub fn health(&self) -> &super::health::AccountHealthMonitor {
        &self.health
    }

    /// Whether `name` of `agent` (the account's own agent) is held back from
    /// selection with no reset to wait for: it is unhealthy (decision Q95).
    pub fn is_unhealthy(&self, agent: AgentSoftware, name: &str) -> bool {
        self.health.is_unhealthy(agent, name)
    }

    /// Hold `name` of `agent` back from selection until `until_ms` in the
    /// windowless slot with monotonic semantics (same-timestamp marks never
    /// shorten an active windowless hold). Production callers with an
    /// observation clock should prefer [`Self::mark_window_limited_for_request`],
    /// [`Self::mark_windowless_limited_for_request`], or
    /// [`Self::mark_time_bounded_limit`].
    pub fn mark_limited(&self, agent: AgentSoftware, name: &str, until_ms: i64) {
        let zero = ObservationTime::from_ms(0);
        self.mark_windowless_limited_for_request(agent, name, until_ms, zero, zero);
    }

    /// Record a hold for an account-wide plan window `kind` of `name` of
    /// `agent` until `until_ms` at `recorded_at` (with `started_at = recorded_at`).
    pub fn mark_window_limited(
        &self,
        agent: AgentSoftware,
        name: &str,
        kind: WindowKind,
        until_ms: i64,
        recorded_at: ObservationTime,
    ) {
        self.mark_window_limited_for_request(agent, name, kind, until_ms, recorded_at, recorded_at);
    }

    /// Record a hold for an account-wide plan window `kind` of `name` of
    /// `agent` until `until_ms` from a request that started at `started_at`
    /// and was observed at `recorded_at`.
    ///
    /// Non-plan windows ([`WindowKind::Overage`]) and already-expired resets
    /// (`until_ms <= recorded_at.timestamp_ms`) are ignored. If a request that
    /// started strictly after `started_at` has already recorded a reading for
    /// this window (e.g. a recovery `200 OK` completed while this `429` body
    /// was buffering), this stale fault does not resurrect or overwrite it.
    pub fn mark_window_limited_for_request(
        &self,
        agent: AgentSoftware,
        name: &str,
        kind: WindowKind,
        until_ms: i64,
        started_at: ObservationTime,
        recorded_at: ObservationTime,
    ) {
        if kind == WindowKind::Overage || until_ms <= recorded_at.timestamp_ms {
            return;
        }
        let id = account_id(agent, name);
        let mut inner = self.lock();
        let superseded_by_newer_window = inner
            .window_started_at
            .get(&id)
            .and_then(|times| times.get(&(kind, String::new())))
            .is_some_and(|prev_started| prev_started.is_strictly_after(started_at));
        if superseded_by_newer_window {
            return;
        }
        let account = inner.holds.entry(id).or_default();
        let key = HoldKey::Window(kind);
        match account.get_mut(&key) {
            Some(existing) => {
                if started_at.is_strictly_after(existing.recorded_at) {
                    *existing = HoldRecord {
                        recorded_at,
                        until_ms,
                    };
                } else if recorded_at.is_at_or_after(existing.recorded_at) {
                    existing.until_ms = existing.until_ms.max(until_ms);
                    if recorded_at.is_strictly_after(existing.recorded_at) {
                        existing.recorded_at = recorded_at;
                    }
                }
            }
            None => {
                account.insert(
                    key,
                    HoldRecord {
                        recorded_at,
                        until_ms,
                    },
                );
            }
        }
    }

    /// Record a windowless hold (`LimitWithoutReset`, body-only/`Retry-After`
    /// limit, or account-level `403` back-off) for `name` of `agent` until
    /// `until_ms` at `recorded_at` (with `started_at = recorded_at`).
    pub fn mark_windowless_limited(
        &self,
        agent: AgentSoftware,
        name: &str,
        until_ms: i64,
        recorded_at: ObservationTime,
    ) {
        self.mark_windowless_limited_for_request(agent, name, until_ms, recorded_at, recorded_at);
    }

    /// Record a windowless hold from a request that started at `started_at`
    /// and was observed at `recorded_at`.
    ///
    /// Already-expired marks (`until_ms <= recorded_at.timestamp_ms`) and
    /// faults superseded by an inference `2xx` that started strictly after
    /// `started_at` are ignored so a late fault never resurrects a cleared
    /// hold. Active windowless holds extend monotonically; only a newer
    /// inference `2xx` clears them early.
    pub fn mark_windowless_limited_for_request(
        &self,
        agent: AgentSoftware,
        name: &str,
        until_ms: i64,
        started_at: ObservationTime,
        recorded_at: ObservationTime,
    ) {
        if until_ms <= recorded_at.timestamp_ms {
            return;
        }
        let id = account_id(agent, name);
        let mut inner = self.lock();
        let superseded_by_newer_inference = inner
            .last_inference_success_started
            .get(&id)
            .is_some_and(|prev_started| prev_started.is_strictly_after(started_at));
        if superseded_by_newer_inference {
            return;
        }
        let account = inner.holds.entry(id).or_default();
        match account.get_mut(&HoldKey::Windowless) {
            Some(existing) => {
                if recorded_at.is_at_or_after(existing.recorded_at) {
                    let active = existing.until_ms > recorded_at.timestamp_ms;
                    existing.until_ms = if active {
                        existing.until_ms.max(until_ms)
                    } else {
                        until_ms
                    };
                    existing.recorded_at = recorded_at;
                }
            }
            None => {
                account.insert(
                    HoldKey::Windowless,
                    HoldRecord {
                        recorded_at,
                        until_ms,
                    },
                );
            }
        }
    }

    /// Record holds from a classified [`ah_credentials::LimitReset`] and the
    /// response `headers` that produced it, using the request's `started_at`
    /// and header receipt time `recorded_at`.
    ///
    /// Window-header limits are stored per account-wide plan window
    /// (`scope.is_empty() && window_kind != WindowKind::Overage`) so later
    /// headers or a newer `LimitView` reading can clear or shorten each window
    /// independently. Non-plan (`overage`) and model-scoped windows never hold
    /// the whole account. Body-only, `Retry-After`-only, and per-minute API
    /// counter limits are stored in [`HoldKey::Windowless`], which a newer
    /// inference `2xx` clears.
    pub fn mark_time_bounded_limit<'h>(
        &self,
        agent: AgentSoftware,
        name: &str,
        reset: &ah_credentials::LimitReset,
        headers: impl IntoIterator<Item = (&'h str, &'h str)>,
        started_at: ObservationTime,
        recorded_at: ObservationTime,
    ) {
        let reset_at_ms = i64::try_from(reset.reset_at_ms).unwrap_or(i64::MAX);
        match reset.source {
            ah_credentials::ResetSource::WindowHeaders => {
                let provider = limit_provider_for(agent, None);
                let parsed = parse_limit_headers(provider, headers, recorded_at.timestamp_ms);
                let mut marked_plan_window = false;
                let mut has_per_minute_limit = false;
                for window in &parsed {
                    if window.status != ah_account_limits::WindowStatus::Limited {
                        continue;
                    }
                    let Some(until_ms) = window.reset_at_ms else {
                        continue;
                    };
                    if until_ms <= recorded_at.timestamp_ms {
                        continue;
                    }
                    if window.scope.is_empty() && window.window_kind != WindowKind::Overage {
                        self.mark_window_limited_for_request(
                            agent,
                            name,
                            window.window_kind,
                            until_ms,
                            started_at,
                            recorded_at,
                        );
                        marked_plan_window = true;
                    } else if window.window_kind == WindowKind::PerMinute {
                        has_per_minute_limit = true;
                    }
                }
                if !marked_plan_window && has_per_minute_limit {
                    self.mark_windowless_limited_for_request(
                        agent,
                        name,
                        reset_at_ms,
                        started_at,
                        recorded_at,
                    );
                }
            }
            ah_credentials::ResetSource::CachedTelemetry => {
                // Only add a windowless fallback if no existing hold already
                // covers the cached reset; avoids duplicating a window hold
                // that a newer LimitView or header reading should be able to
                // clear per window.
                let already_covered = self
                    .limited_until(agent, name, recorded_at.timestamp_ms)
                    .is_some_and(|until| until >= reset_at_ms);
                if !already_covered {
                    self.mark_windowless_limited_for_request(
                        agent,
                        name,
                        reset_at_ms,
                        started_at,
                        recorded_at,
                    );
                }
            }
            ah_credentials::ResetSource::Body | ah_credentials::ResetSource::RetryAfter => {
                self.mark_windowless_limited_for_request(
                    agent,
                    name,
                    reset_at_ms,
                    started_at,
                    recorded_at,
                );
            }
        }
    }

    /// Whether `name` of `agent` is held back at `now_ms`.
    pub fn is_limited(&self, agent: AgentSoftware, name: &str, now_ms: i64) -> bool {
        self.limited_until(agent, name, now_ms).is_some()
    }

    /// Until when (Unix ms) `name` of `agent` is held back, when it is held
    /// back at `now_ms`: the maximum active hold across all hold slots.
    pub fn limited_until(&self, agent: AgentSoftware, name: &str, now_ms: i64) -> Option<i64> {
        self.lock()
            .holds
            .get(&account_id(agent, name))?
            .values()
            .map(|hold| hold.until_ms)
            .filter(|until| *until > now_ms)
            .max()
    }

    /// Active hold slots of `name` of `agent` at `now_ms` (`until_ms > now_ms`).
    pub fn active_holds(
        &self,
        agent: AgentSoftware,
        name: &str,
        now_ms: i64,
    ) -> Vec<(HoldKey, HoldRecord)> {
        self.lock()
            .holds
            .get(&account_id(agent, name))
            .map(|holds| {
                holds
                    .iter()
                    .filter(|(_, hold)| hold.until_ms > now_ms)
                    .map(|(key, hold)| (*key, *hold))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The accounts of `agent` held back at `now_ms`, by name.
    pub fn limited_names(&self, agent: AgentSoftware, now_ms: i64) -> HashSet<String> {
        let prefix = format!("{}:", agent.cli_arg());
        self.lock()
            .holds
            .iter()
            .filter(|(_, holds)| holds.values().any(|hold| hold.until_ms > now_ms))
            .filter_map(|(id, _)| id.strip_prefix(&prefix).map(str::to_string))
            .collect()
    }

    /// The book's own latest reading of the window `(kind, scope)` of
    /// `account_id` (`<agent>:<name>`): when it was observed (Unix ms) and
    /// whether it holds the account back at `now_ms` (limited, with a reset
    /// still to come). The limit view of the custodian's sync defers to a
    /// later reading of the same window (decision Q86).
    pub fn window_reading(
        &self,
        account_id: &str,
        kind: &str,
        scope: &str,
        now_ms: i64,
    ) -> Option<(i64, bool)> {
        let kind = WindowKind::parse(kind).ok()?;
        let inner = self.lock();
        let values = inner.windows.get(account_id)?.get(&(kind, scope.to_string()))?;
        let holds = values.status == ah_account_limits::WindowStatus::Limited
            && values.reset_at_ms.is_some_and(|reset| reset > now_ms);
        Some((values.observed_at_ms, holds))
    }

    /// Snapshot of every account-wide plan window this book knows for
    /// `(agent, name)` at `now_ms`, plus any active windowless hold.
    ///
    /// Used by `account_limited_until` to reconcile `LimitBook` and `LimitView`
    /// in a single symmetric pass with one consistent timestamp per window.
    pub fn account_plan_window_states(
        &self,
        agent: AgentSoftware,
        name: &str,
        now_ms: i64,
    ) -> AccountHoldState {
        let id = account_id(agent, name);
        let inner = self.lock();
        let mut plan_windows: HashMap<WindowKind, PlanWindowState> = HashMap::new();
        let mut windowless_until_ms: Option<i64> = None;

        if let Some(windows) = inner.windows.get(&id) {
            for ((kind, scope), values) in windows {
                if scope.is_empty() && *kind != WindowKind::Overage {
                    plan_windows.insert(
                        *kind,
                        PlanWindowState {
                            observed_at_ms: values.observed_at_ms,
                            hold_until_ms: None,
                        },
                    );
                }
            }
        }
        if let Some(holds) = inner.holds.get(&id) {
            for (key, hold) in holds {
                let active_until = (hold.until_ms > now_ms).then_some(hold.until_ms);
                match key {
                    HoldKey::Windowless => {
                        windowless_until_ms = active_until;
                    }
                    HoldKey::Window(kind) if *kind != WindowKind::Overage => {
                        plan_windows
                            .entry(*kind)
                            .and_modify(|state| {
                                state.observed_at_ms =
                                    state.observed_at_ms.max(hold.recorded_at.timestamp_ms);
                                state.hold_until_ms = active_until;
                            })
                            .or_insert(PlanWindowState {
                                observed_at_ms: hold.recorded_at.timestamp_ms,
                                hold_until_ms: active_until,
                            });
                    }
                    HoldKey::Window(_) => {}
                }
            }
        }

        AccountHoldState {
            plan_windows,
            windowless_until_ms,
        }
    }

    /// The closed-state rows of `accounts` (`(account agent, name)`), by
    /// name, for the admission stage of the next selection.
    pub fn gate_states<'a>(
        &self,
        accounts: impl IntoIterator<Item = (AgentSoftware, &'a str)>,
    ) -> HashMap<String, GateStateRow> {
        let inner = self.lock();
        accounts
            .into_iter()
            .filter_map(|(agent, name)| {
                let row = inner.gate_states.get(&account_id(agent, name))?;
                Some((name.to_string(), *row))
            })
            .collect()
    }

    /// Keep the concurrency bounds a selection applied
    /// ([`AdmittedOrder::bounds`]), by account name; `agent_of` gives an
    /// account's own agent, and a name it does not know is skipped.
    pub fn store_bounds(
        &self,
        bounds: &[(String, u32)],
        agent_of: impl Fn(&str) -> Option<AgentSoftware>,
    ) {
        let mut inner = self.lock();
        for (name, bound) in bounds {
            if let Some(agent) = agent_of(name) {
                inner.bounds.insert(account_id(agent, name), *bound);
            }
        }
    }

    /// The bound of `name` of `agent` at its latest selection, if one weighed
    /// it since the process started.
    pub fn bound(&self, agent: AgentSoftware, name: &str) -> Option<u32> {
        self.lock().bounds.get(&account_id(agent, name)).copied()
    }

    /// Keep the closed-state rows a selection returned: a row replaces the
    /// account's, `None` opens it. `agent_of` gives an account's own agent by
    /// name; a name it does not know is skipped.
    pub fn store_gate_states(
        &self,
        rows: &[(String, Option<GateStateRow>)],
        agent_of: impl Fn(&str) -> Option<AgentSoftware>,
    ) {
        let mut inner = self.lock();
        for (name, row) in rows {
            let Some(agent) = agent_of(name) else {
                continue;
            };
            let id = account_id(agent, name);
            match row {
                Some(row) => {
                    inner.gate_states.insert(id, *row);
                }
                None => {
                    inner.gate_states.remove(&id);
                }
            }
        }
    }

    /// Hand every window this book records from now on to `reporter` too
    /// (sink (c): the server ingest, milestone AL17). Set once; a second
    /// call is ignored and returns `false`.
    pub fn set_reporter(&self, reporter: Arc<dyn AccountLimitSink>) -> bool {
        self.reporter.set(reporter).is_ok()
    }

    /// Hand `observations` to the reporter, off the response path. A
    /// reporter failure is logged at debug level and never affects the
    /// proxied request (spec § Rank 1, "Sink").
    pub fn report(&self, observations: Vec<WindowObservation>) {
        let Some(reporter) = self.reporter.get().cloned() else {
            return;
        };
        if observations.is_empty() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = reporter.record(observations).await {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "remote proxy: the limit observations were not reported to the server"
                );
            }
        });
    }

    /// Tell the reporter that the proxy host recorded a binding in its store
    /// (milestone EWS10), off the binding path, so a reporter that uploads
    /// bindings sends it even when no observation follows. A failure is
    /// logged at debug level and never affects the session.
    pub fn report_binding_recorded(&self) {
        let Some(reporter) = self.reporter.get().cloned() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = reporter.bindings_recorded().await {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "remote proxy: the latest binding was not reported to the server"
                );
            }
        });
    }

    /// Record the limit headers of one response presented as `name` of
    /// `agent` (the AL2 header table), reconcile per-window account-wide holds
    /// when `now_ms` is strictly later than an existing hold, and return the
    /// observations recorded. Only numbers, statuses and window names are kept.
    ///
    /// Windowless holds (`HoldKey::Windowless`) are not cleared here because
    /// this helper does not know whether the response came from an inference
    /// endpoint; live proxy responses call [`Self::observe_response`].
    pub fn observe_headers<'h>(
        &self,
        agent: AgentSoftware,
        name: &str,
        headers: impl IntoIterator<Item = (&'h str, &'h str)>,
        now_ms: i64,
    ) -> Vec<WindowObservation> {
        let at = ObservationTime::from_ms(now_ms);
        self.observe_response(
            agent,
            name,
            ResponseObservationContext {
                status: 200,
                is_inference: false,
                started_at: at,
                observed_at: at,
            },
            headers,
        )
    }

    /// Record the limit headers of an upstream response presented as `name` of
    /// `agent` and reconcile the account's holds:
    ///
    /// - Responses that refuse the credential (`401`/`403`,
    ///   [`crate::account_limits::response_refuses_credential`]) never clear or
    ///   modify holds and are not recorded into `windows`.
    /// - Out-of-order responses whose upstream request started before a newer
    ///   observation or hold was recorded (`!started_at.is_strictly_after(...)`)
    ///   never clear or overwrite newer holds or readings.
    /// - For each account-wide plan window (`scope.is_empty() &&
    ///   ah_account_limits::is_plan_limit`), a strictly newer reading clears
    ///   that window's hold when `status != Limited` (or `reset_at_ms <=
    ///   observed_at`), and updates/supersedes its `until_ms` when
    ///   `status == Limited` with a future reset. Non-plan (`overage`) and
    ///   model-scoped windows are ignored for holds.
    /// - For a windowless hold (`LimitWithoutReset`, body-only/`Retry-After`,
    ///   or account-level `403` backoff), only a `2xx` answer to an actual
    ///   inference endpoint whose request started strictly after the hold was
    ///   recorded clears it.
    pub fn observe_response<'h>(
        &self,
        agent: AgentSoftware,
        name: &str,
        ctx: ResponseObservationContext,
        headers: impl IntoIterator<Item = (&'h str, &'h str)>,
    ) -> Vec<WindowObservation> {
        if crate::account_limits::response_refuses_credential(ctx.status) {
            return Vec::new();
        }
        let observed = ObservedAccount {
            account_id: account_id(agent, name),
            agent: agent.cli_arg().to_string(),
            limit_provider: limit_provider_for(agent, None),
        };
        let windows = parse_limit_headers(
            observed.limit_provider,
            headers,
            ctx.observed_at.timestamp_ms,
        );
        let observations: Vec<WindowObservation> = windows
            .into_iter()
            .map(|window| {
                window.into_observation(&observed, LIMIT_BOOK_DEVICE, ctx.observed_at.timestamp_ms)
            })
            .collect();
        let mut inner = self.lock();
        let mut fresh_observations = Vec::with_capacity(observations.len());

        for observation in observations {
            let values = &observation.values;
            let win_key = (values.window_kind, values.scope.clone());
            // Reject truly out-of-order responses whose request started
            // strictly before the request that populated `windows`. Normal
            // overlapping concurrent requests (`t0 < t1 < t2 < t3`) satisfy
            // `started_at >= prev_started` and are accepted.
            let stale_window = inner
                .window_started_at
                .get(&observed.account_id)
                .and_then(|times| times.get(&win_key))
                .is_some_and(|prev_started| !ctx.started_at.is_at_or_after(*prev_started));
            if stale_window {
                continue;
            }
            // Additionally, an overlapping non-limiting reading for an
            // account-wide plan window whose request started at or before an
            // active hold was recorded must neither clear that hold nor
            // clobber `windows` with stale `allowed` data.
            let is_account_plan_window =
                values.scope.is_empty() && ah_account_limits::is_plan_limit(values);
            if is_account_plan_window {
                let incoming_holds = values.status == ah_account_limits::WindowStatus::Limited
                    && values.reset_at_ms.is_none_or(|r| r > ctx.observed_at.timestamp_ms);
                if !incoming_holds {
                    let blocked_by_newer_hold = inner
                        .holds
                        .get(&observed.account_id)
                        .and_then(|holds| holds.get(&HoldKey::Window(values.window_kind)))
                        .is_some_and(|hold| {
                            hold.until_ms > ctx.observed_at.timestamp_ms
                                && !ctx.started_at.is_strictly_after(hold.recorded_at)
                        });
                    if blocked_by_newer_hold {
                        continue;
                    }
                }
            }
            inner
                .windows
                .entry(observed.account_id.clone())
                .or_default()
                .insert(win_key.clone(), values.clone());
            inner
                .window_started_at
                .entry(observed.account_id.clone())
                .or_default()
                .insert(win_key, ctx.started_at);

            if is_account_plan_window {
                let hold_key = HoldKey::Window(values.window_kind);
                reconcile_window_hold(
                    &mut inner.holds,
                    &observed.account_id,
                    hold_key,
                    values.status,
                    values.reset_at_ms,
                    ctx.started_at,
                    ctx.observed_at,
                );
            }
            fresh_observations.push(observation);
        }

        // Only a 2xx answer from an actual inference endpoint may clear a
        // windowless hold, and only when the request started strictly after
        // the hold was recorded. Also record the latest successful inference
        // start time so a late/buffering fault started earlier cannot
        // resurrect a cleared windowless hold.
        if (200..300).contains(&ctx.status) && ctx.is_inference {
            inner
                .last_inference_success_started
                .entry(observed.account_id.clone())
                .and_modify(|prev| {
                    if ctx.started_at.is_strictly_after(*prev) {
                        *prev = ctx.started_at;
                    }
                })
                .or_insert(ctx.started_at);
            if let Some(account_holds) = inner.holds.get_mut(&observed.account_id) {
                let clear_windowless = account_holds
                    .get(&HoldKey::Windowless)
                    .is_some_and(|hold| ctx.started_at.is_strictly_after(hold.recorded_at));
                if clear_windowless {
                    account_holds.remove(&HoldKey::Windowless);
                }
                if account_holds.is_empty() {
                    inner.holds.remove(&observed.account_id);
                }
            }
        }

        fresh_observations
    }

    /// The account-wide windows of `name` of `agent` that `observations` (one
    /// response's readings, [`Self::observe_headers`]) show entering a limit
    /// at `now_ms`, by limit-event label, each once: a window read as limited
    /// opens an episode until its reset (no reset: until a reading shows it
    /// not limited), and a window read as not limited ends its episode, so
    /// the repeats while it stays limited enter nothing (OBS-AREQ17). Scoped
    /// windows (one model's) do not hold the account and are not read, and
    /// neither is the overage window: its `limited` (the provider's
    /// `rejected`, carried by a successful response to an account without
    /// extra usage) says extra usage is unavailable, not that the account is
    /// limited ([`ah_account_limits::is_plan_limit`]).
    pub fn limit_entries_of_readings(
        &self,
        agent: AgentSoftware,
        name: &str,
        observations: &[WindowObservation],
        now_ms: i64,
    ) -> Vec<&'static str> {
        let id = account_id(agent, name);
        let mut inner = self.lock();
        let mut entered = Vec::new();
        for values in observations
            .iter()
            .map(|o| &o.values)
            .filter(|v| v.scope.is_empty() && ah_account_limits::is_plan_limit(v))
        {
            let label = limit_event_window(values.window_kind);
            let key = (id.clone(), label);
            if values.status == ah_account_limits::WindowStatus::Limited {
                let until = values.reset_at_ms.unwrap_or(i64::MAX);
                if open_limit_episode(&mut inner.limit_episodes, key, until, now_ms)
                    && !entered.contains(&label)
                {
                    entered.push(label);
                }
            } else {
                inner.limit_episodes.remove(&key);
            }
        }
        entered
    }

    /// The limit-event label `name` of `agent` enters at `now_ms` with a
    /// provider limit answer (a `429` that held it back until `until_ms`),
    /// `window` being the window the answer named: `None` when that window's
    /// episode was already open (the response's own readings opened it, or an
    /// earlier answer did). An answer that names no window enters `other`, and
    /// only when no episode of the account is open at all.
    pub fn limit_entry_of_answer(
        &self,
        agent: AgentSoftware,
        name: &str,
        window: Option<&'static str>,
        until_ms: i64,
        now_ms: i64,
    ) -> Option<&'static str> {
        let id = account_id(agent, name);
        let mut inner = self.lock();
        let label = match window {
            Some(label) => label,
            None => {
                let any_open = inner
                    .limit_episodes
                    .iter()
                    .any(|((account, _), until)| *account == id && *until > now_ms);
                if any_open {
                    return None;
                }
                LIMIT_WINDOW_OTHER
            }
        };
        open_limit_episode(&mut inner.limit_episodes, (id, label), until_ms, now_ms)
            .then_some(label)
    }

    /// What the book holds now, for the admin surface
    /// (`crate::remote::observability`): the accounts held back at `now_ms`
    /// with until when (Unix ms), and the latest reading of every window.
    pub fn observed(&self, now_ms: i64) -> LimitBookSnapshot {
        let inner = self.lock();
        let mut limited: Vec<(String, i64)> = inner
            .holds
            .iter()
            .filter_map(|(id, holds)| {
                let max_until = holds
                    .values()
                    .map(|hold| hold.until_ms)
                    .filter(|until| *until > now_ms)
                    .max()?;
                Some((id.clone(), max_until))
            })
            .collect();
        limited.sort();
        let mut windows: Vec<WindowValues> =
            inner.windows.values().flat_map(|windows| windows.values().cloned()).collect();
        windows.sort_by(|a, b| {
            (&a.account_id, a.window_kind, &a.scope).cmp(&(&b.account_id, b.window_kind, &b.scope))
        });
        LimitBookSnapshot { limited, windows }
    }

    /// The reporter's buffer counters, when the reporter buffers
    /// (`crate::account_limits::IngestBufferSink`).
    pub fn ingest_snapshot(&self) -> Option<crate::account_limits::IngestSnapshot> {
        self.reporter.get().and_then(|reporter| reporter.ingest_snapshot())
    }

    /// The latest windows, as the selection's and the switcher's
    /// `LimitSnapshotSource`.
    pub fn snapshots(&self) -> StoreLimitSnapshots {
        self.snapshots_with_view(None)
    }

    /// The latest windows reconciled against a synced `LimitView` (Q86): any
    /// local window superseded by a strictly newer reading of the same
    /// `(account_id, window_kind, scope)` in `view` reflects the view's newer
    /// status, utilization, reset, and observation time (clearing stale raw
    /// `used`/`limit_value` counters), and account-wide plan windows present
    /// only in `view` are included so selection's `LimitSnapshotSource` agrees
    /// with `account_limited_until`.
    pub fn snapshots_with_view(
        &self,
        view: Option<&ah_credentials::account_limits::view::LimitView>,
    ) -> StoreLimitSnapshots {
        let inner = self.lock();
        let mut windows: Vec<WindowValues> =
            inner.windows.values().flat_map(|w| w.values().cloned()).collect();
        if let Some(view) = view {
            let mut latest_view: HashMap<
                (&str, WindowKind, &str),
                &ah_credentials::account_limits::view::ViewWindow,
            > = HashMap::new();
            for vw in &view.windows {
                let Ok(kind) = WindowKind::parse(&vw.window_kind) else {
                    continue;
                };
                if ah_account_limits::is_load_window(kind, &vw.scope) {
                    continue;
                }
                let key = (vw.account_id.as_str(), kind, vw.scope.as_str());
                latest_view
                    .entry(key)
                    .and_modify(|existing| {
                        if vw.observed_at_ms > existing.observed_at_ms {
                            *existing = vw;
                        }
                    })
                    .or_insert(vw);
            }
            let mut present_keys: HashSet<(String, WindowKind, String)> =
                HashSet::with_capacity(windows.len());
            for values in &mut windows {
                present_keys.insert((
                    values.account_id.clone(),
                    values.window_kind,
                    values.scope.clone(),
                ));
                let key = (
                    values.account_id.as_str(),
                    values.window_kind,
                    values.scope.as_str(),
                );
                if let Some(vw) = latest_view.get(&key) {
                    if vw.observed_at_ms > values.observed_at_ms {
                        if let Ok(status) = ah_account_limits::WindowStatus::parse(&vw.status) {
                            values.status = status;
                            values.used_percent = vw.used_percent;
                            values.used = None;
                            values.limit_value = None;
                            values.reset_at_ms = vw.reset_at_ms;
                            values.observed_at_ms = vw.observed_at_ms;
                        }
                    }
                }
            }
            for ((account_id_str, kind, scope_str), vw) in latest_view {
                if !scope_str.is_empty() || kind == WindowKind::Overage {
                    continue;
                }
                if present_keys.contains(&(account_id_str.to_string(), kind, scope_str.to_string()))
                {
                    continue;
                }
                let Ok(status) = ah_account_limits::WindowStatus::parse(&vw.status) else {
                    continue;
                };
                let agent_str = account_id_str.split_once(':').map_or("", |(a, _)| a);
                let limit_provider = agent_str
                    .parse::<AgentSoftware>()
                    .map_or(ah_account_limits::LimitProvider::Unknown, |agent| {
                        limit_provider_for(agent, None)
                    });
                let seed = format!("{account_id_str}:{kind}:{scope_str}:{}", vw.observed_at_ms);
                windows.push(WindowValues {
                    account_id: account_id_str.to_string(),
                    agent: agent_str.to_string(),
                    limit_provider,
                    window_kind: kind,
                    scope: scope_str.to_string(),
                    label: None,
                    used_percent: vw.used_percent,
                    used: None,
                    limit_value: None,
                    unit: None,
                    status,
                    reset_at_ms: vw.reset_at_ms,
                    window_seconds: kind.bucket_ms().map(|ms| ms / 1000),
                    observed_at_ms: vw.observed_at_ms,
                    source: ah_account_limits::LimitSource::ProviderApi,
                    source_detail: None,
                    device_id: vw.device_id.clone(),
                    observation_id: ah_account_limits::ObservationId::derived(
                        vw.observed_at_ms,
                        seed.as_bytes(),
                    ),
                });
            }
        }
        StoreLimitSnapshots::from_windows(windows)
    }
}

/// Metadata of an upstream response passed to [`LimitBook::observe_response`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResponseObservationContext {
    /// Upstream HTTP status code.
    pub status: u16,
    /// Whether the request targeted an actual LLM inference endpoint.
    pub is_inference: bool,
    /// When the upstream request attempt started.
    pub started_at: ObservationTime,
    /// When the upstream response was observed.
    pub observed_at: ObservationTime,
}

/// Reconcile a single account-wide plan window's hold in `holds` against a new
/// header observation.
fn reconcile_window_hold(
    holds: &mut HashMap<String, HashMap<HoldKey, HoldRecord>>,
    account_id: &str,
    hold_key: HoldKey,
    status: ah_account_limits::WindowStatus,
    reset_at_ms: Option<i64>,
    started_at: ObservationTime,
    observed_at: ObservationTime,
) {
    if status == ah_account_limits::WindowStatus::Limited {
        match reset_at_ms {
            Some(reset_ms) if reset_ms > observed_at.timestamp_ms => {
                let account_holds = holds.entry(account_id.to_string()).or_default();
                match account_holds.get_mut(&hold_key) {
                    Some(existing) => {
                        if started_at.is_strictly_after(existing.recorded_at) {
                            // Strictly newer reading of the same window supersedes the
                            // older reset timestamp (allowing shortening or extension).
                            *existing = HoldRecord {
                                recorded_at: observed_at,
                                until_ms: reset_ms,
                            };
                        } else if started_at.is_at_or_after(existing.recorded_at) {
                            existing.until_ms = existing.until_ms.max(reset_ms);
                            if observed_at.is_strictly_after(existing.recorded_at) {
                                existing.recorded_at = observed_at;
                            }
                        }
                    }
                    None => {
                        account_holds.insert(
                            hold_key,
                            HoldRecord {
                                recorded_at: observed_at,
                                until_ms: reset_ms,
                            },
                        );
                    }
                }
            }
            Some(_) => {
                // Reset already passed (`reset_ms <= observed_at`): clear if strictly newer.
                if let Some(account_holds) = holds.get_mut(account_id) {
                    let clear = account_holds
                        .get(&hold_key)
                        .is_some_and(|existing| started_at.is_strictly_after(existing.recorded_at));
                    if clear {
                        account_holds.remove(&hold_key);
                    }
                    if account_holds.is_empty() {
                        holds.remove(account_id);
                    }
                }
            }
            None => {
                // Limited without a reset timestamp: keep the existing hold and
                // advance its recorded_at if this observation is strictly newer
                // so `holds` stays in sync with `windows`.
                if let Some(existing) = holds.get_mut(account_id).and_then(|h| h.get_mut(&hold_key))
                {
                    if started_at.is_strictly_after(existing.recorded_at) {
                        existing.recorded_at = observed_at;
                    }
                }
            }
        }
    } else if let Some(account_holds) = holds.get_mut(account_id) {
        // Window is no longer limited: clear if the observation started strictly
        // after the hold was recorded.
        let clear = account_holds
            .get(&hold_key)
            .is_some_and(|existing| started_at.is_strictly_after(existing.recorded_at));
        if clear {
            account_holds.remove(&hold_key);
        }
        if account_holds.is_empty() {
            holds.remove(account_id);
        }
    }
}

/// What a [`LimitBook`] holds at one instant ([`LimitBook::observed`]).
#[derive(Debug, Clone, Default)]
pub struct LimitBookSnapshot {
    /// `(<agent>:<name>, until Unix ms)` of the accounts held back.
    pub limited: Vec<(String, i64)>,
    /// The latest reading of every window of every account.
    pub windows: Vec<WindowValues>,
}

/// Everything [`candidate_order`] decides on.
pub struct OrderInputs<'a> {
    /// The agent.
    pub agent: AgentSoftware,
    /// The proxy host's registry accounts of the agent (any status).
    pub accounts: &'a [Account],
    /// The session's policy evaluated against the proxy host's accounts, or
    /// `None` when the session has none (or it restricts nothing).
    pub policy: Option<&'a EffectiveRepoLlmPolicy>,
    /// The proxy host's configured default account for the agent.
    pub default_account: Option<&'a str>,
    /// The proxy's affinity record for the session's AH session id.
    pub session_affinity: Option<&'a str>,
    /// The AH session still has a live capture session on the
    /// [`Self::session_affinity`] account (used within
    /// [`CONTINUING_SESSION_WINDOW`]): the opening continues a session already
    /// live there (a relay that reopens it, crash restore, `switch-os`), so it
    /// is no new binding and is never refused by the account's concurrency
    /// bound or its gate. `false` makes the affinity a new binding like any
    /// other hint.
    pub session_affinity_live: bool,
    /// The proxy's record of the agent conversation the session continues.
    pub native_session_affinity: Option<&'a str>,
    /// The affinity record of the parent a fork child names in
    /// `forked_from` (ABG-M1, step 2 after the conversation record): bound
    /// with reason `session_affinity`, but a new session on its account,
    /// held to the bound and the admission stage like the other hints;
    /// [`Self::session_affinity_live`] never applies to it.
    pub forked_from_affinity: Option<&'a str>,
    /// The device's `associated_account` hint.
    pub associated_account: Option<&'a str>,
    /// Accounts never to return (a runtime switch's current account).
    pub exclude: &'a [String],
    /// A runtime switch: only alternates that are not limited, no affinity
    /// steps and no load fallback.
    pub alternates_only: bool,
    /// Live sessions per account name.
    pub live: &'a LiveSessionCounts,
    /// The accounts the limit book holds back now, by name.
    pub limited: &'a HashSet<String>,
    /// Usage windows.
    pub limits: &'a dyn ah_credentials::LimitSnapshotSource,
    /// Weights (with the configured cap and the agent's overdue-boost settings).
    pub weights: &'a PolicyWeights,
    /// The operator's per-account overdue targets (`N`); the default sets none.
    pub overdue: &'a OverdueBoostSettings,
    /// Rotation tie-break state.
    pub rotation: &'a RotationState,
    /// Now.
    pub now: DateTime<Utc>,
}

/// One account of the order [`candidate_order_explained`] returns.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedAccount {
    /// The account name.
    pub name: String,
    /// Why it is tried (the wire `selection_reason` when it is bound).
    pub reason: SelectionReason,
    /// For a [`SelectionReason::LoadFallback`] account, the key of the
    /// fallback order that put it ahead of the next account: the decision
    /// reason that says when the weekly reset ordering decided
    /// ([`LoadFallbackDecider::WeeklyReset`]). `None` for every other reason.
    pub decided_by: Option<LoadFallbackDecider>,
    /// The decision reason of `MAS-AREQ7`: the reset ordering decided this
    /// account's place. For a scored pick that is
    /// [`ah_credentials::reset_ordering_decided_with_tiers`] (the overdue boost
    /// changed the choice, the same question the local launcher asks); for a
    /// load-fallback account it is `decided_by == Some(WeeklyReset)`. It is
    /// not on the wire: the capture-session answer's `selection_reason` is
    /// unchanged.
    pub reset_ordering_decided: bool,
    /// The account's weekly expiry when it was ranked: the reset of its
    /// account-wide **weekly** window, the unspent share and the days to the
    /// reset ([`ah_credentials::weekly_expiry`]). `None` without a weekly
    /// reading (neutral, `MAS-INV4`).
    pub weekly_expiry: Option<ah_account_limits::WeeklyExpiry>,
    /// How a scored account passed the admission stage, five-hour or weekly
    /// ([`candidate_order_admitted`]): `Admitted`, `Unavailable` (the shipped
    /// cap applied) or
    /// `Overridden` (with its warning). `None` for an account
    /// the stage did not rank (a named, affinity or hint binding, the load
    /// fallback) and for every account of [`candidate_order_explained`].
    pub admission: Option<SlotAdmission>,
}

/// What [`candidate_order_admitted`] decided for one opening.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdmittedOrder {
    /// The accounts to try, in order, each with why.
    pub ranked: Vec<RankedAccount>,
    /// Set when nothing passed the gate, no hint applies and the opening is
    /// not interactive: the opening is answered `409
    /// remote_proxy_admission_deferred` with this wait, and `ranked` is
    /// empty.
    pub deferred: Option<AdmissionWait>,
    /// The closed-state rows after the decision, by account name (`None`:
    /// open), for the proxy host's in-memory gate state.
    pub gate_states: Vec<(String, Option<GateStateRow>)>,
    /// The population the weekly reset ordering is measured on, for the
    /// reset-order outcome of whichever account the opening binds
    /// ([`ResetOrderFacts::outcome`], OBS-AREQ17). It decides nothing.
    pub reset_order: ResetOrderFacts,
    /// The concurrency bound the admission stage held each candidate past the
    /// hard exclusions to, by account name (the library's
    /// [`ah_credentials::AdmittedSelection::bounds`]); empty without the stage.
    pub bounds: Vec<(String, u32)>,
    /// The gate's decision on every account it tested for this opening (the
    /// library's [`ah_credentials::AdmittedSelection::evaluations`] of the
    /// first pass, on the opening's snapshot), for the proxy host's store of
    /// each account's latest admission (`ah_credentials::account_admissions`,
    /// `MAS-AREQ9` Observation). It decides nothing.
    pub evaluations: Vec<ah_credentials::AccountEvaluation>,
}

/// What `rank_candidates` collects beside the order.
#[derive(Default)]
struct RankNotes {
    decided: HashMap<String, LoadFallbackDecider>,
    scored_by_reset: HashSet<String>,
    admission: HashMap<String, SlotAdmission>,
    deferred: Option<AdmissionWait>,
    gate_states: Vec<(String, Option<GateStateRow>)>,
    reset_order: ResetOrderFacts,
    bounds: Vec<(String, u32)>,
    evaluations: Vec<ah_credentials::AccountEvaluation>,
}

// --- The reset-order outcome of a binding (OBS-AREQ17 § 4.9 item 1, EWS11). ---

/// The least unspent share of its weekly window a candidate must hold to be a
/// competitor of the reset ordering (`MAS-AREQ7` measure (a): "at least 10%
/// unspent weekly quota").
pub const RESET_ORDER_MIN_UNSPENT_SHARE: f64 = 0.10;

/// The rounding a weekly share read from a percentage may carry
/// ([`reset_competitors`]): far below the 0.01 of one reported percent.
const RESET_ORDER_SHARE_TOLERANCE: f64 = 1e-9;

/// How far apart two weekly resets must be for the ordering to tell them apart
/// (`MAS-AREQ7` measure (a): "their weekly resets differ by at least 6 hours").
pub const RESET_ORDER_MIN_SEPARATION_MS: i64 = 6 * 60 * 60 * 1000;

/// How one new binding stands against the weekly reset ordering
/// (`ah_llm_proxy_account_reset_order_bindings_total{outcome}`,
/// `specs/Remote-LLM-Proxy.md` § Selection and admission counters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResetOrderOutcome {
    /// Bound to the competitor with the earliest weekly reset.
    Earliest,
    /// Bound elsewhere because admission denied the earliest-reset
    /// competitor or it was at its concurrency bound (the spill the spec
    /// allows).
    Blocked,
    /// Bound elsewhere with no such refusal: a miss of the ordering.
    Other,
    /// Outside the measure: a binding the ordering does not choose (named,
    /// affinity, associated, only account, switch), or fewer than two
    /// competitors.
    NotApplicable,
}

impl ResetOrderOutcome {
    /// Every outcome, in exposition order: the closed label set.
    pub const ALL: [Self; 4] = [
        Self::Earliest,
        Self::Blocked,
        Self::Other,
        Self::NotApplicable,
    ];

    /// The `outcome` label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Earliest => "earliest",
            Self::Blocked => "blocked",
            Self::Other => "other",
            Self::NotApplicable => "not_applicable",
        }
    }
}

// --- Admission decisions per opening (OBS-AREQ17 § 4.9 item 2, EWS11). ---

/// The decision recorded for one capture-session opening
/// (`ah_llm_proxy_admission_decisions_total{decision}`): the outcome names of
/// `specs/Credentials-Management.md` § Five-hour admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdmissionDecision {
    /// The gate admitted the bound account.
    Admitted,
    /// The opening was refused with no account and no wait.
    Denied,
    /// The opening was answered `409 remote_proxy_admission_deferred`.
    Deferred,
    /// The opening was bound over a refusal: a `five_hour_override`, or the
    /// load fallback.
    Overridden,
    /// The bound account's gate could not decide (the shipped cap applied).
    Unavailable,
}

impl AdmissionDecision {
    /// Every decision, in exposition order: the closed label set.
    pub const ALL: [Self; 5] = [
        Self::Admitted,
        Self::Denied,
        Self::Deferred,
        Self::Overridden,
        Self::Unavailable,
    ];

    /// The `decision` label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Denied => "denied",
            Self::Deferred => "deferred",
            Self::Overridden => "overridden",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Why an opening was decided as it was
/// (`ah_llm_proxy_admission_decisions_total{cause}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdmissionCause {
    /// The 5-hour gate.
    FiveHour,
    /// The weekly gate (`MAS-AREQ9`).
    Weekly,
    /// The concurrency cap.
    MaxConcurrent,
    /// An account whose model entitlement is unknown (`MAS-INV17`). No code
    /// path produces it yet; it is in the closed set so that the series exists
    /// at 0 from the start.
    EntitlementUnknown,
    /// Anything else.
    Other,
    /// No refusal (`admitted`).
    None,
}

impl AdmissionCause {
    /// Every cause, in exposition order: the closed label set.
    pub const ALL: [Self; 6] = [
        Self::FiveHour,
        Self::Weekly,
        Self::MaxConcurrent,
        Self::EntitlementUnknown,
        Self::Other,
        Self::None,
    ];

    /// The `cause` label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FiveHour => "five_hour",
            Self::Weekly => "weekly",
            Self::MaxConcurrent => "max_concurrent",
            Self::EntitlementUnknown => "entitlement_unknown",
            Self::Other => "other",
            Self::None => "none",
        }
    }

    /// The cause of a gate decision on `window`.
    pub fn of_window(window: ah_credentials::admission::GatingWindow) -> Self {
        match window {
            ah_credentials::admission::GatingWindow::FiveHour => Self::FiveHour,
            ah_credentials::admission::GatingWindow::Weekly => Self::Weekly,
        }
    }

    /// The cause of a deferred opening from its wait's `cause`
    /// ([`ah_credentials::ADMISSION_DEFERRED_CAUSE`],
    /// [`ah_credentials::WEEKLY_ADMISSION_DEFERRED_CAUSE`], and
    /// [`ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE`] for an opening that
    /// waits because every account it could bind is at its bound).
    pub fn of_deferral(cause: &str) -> Self {
        if cause == ah_credentials::ADMISSION_DEFERRED_CAUSE {
            Self::FiveHour
        } else if cause == ah_credentials::WEEKLY_ADMISSION_DEFERRED_CAUSE {
            Self::Weekly
        } else if cause == ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE {
            Self::MaxConcurrent
        } else {
            Self::Other
        }
    }
}

/// The window that gated the account an opening's decision is about
/// (`ah_llm_proxy_admission_decisions_total{window}`, `MAS-AREQ9`
/// Observation: admissions and refusals by gating window).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AdmissionWindow {
    /// The 5-hour gate decided the account.
    FiveHour,
    /// The weekly gate decided the account.
    Weekly,
    /// The decision is about no one account's gate: an opening refused with
    /// no account (`denied`), the wait of an opening whose every account is
    /// at its bound (`deferred` with `max_concurrent`), or a load-fallback
    /// binding the admission stage did not rank.
    None,
}

impl AdmissionWindow {
    /// Every window, in exposition order: the closed label set.
    pub const ALL: [Self; 3] = [Self::FiveHour, Self::Weekly, Self::None];

    /// The `window` label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FiveHour => "five_hour",
            Self::Weekly => "weekly",
            Self::None => "none",
        }
    }

    /// The label of a gate decision on `window`, or of no gate decision.
    pub fn of(window: Option<ah_credentials::admission::GatingWindow>) -> Self {
        match window {
            Some(ah_credentials::admission::GatingWindow::FiveHour) => Self::FiveHour,
            Some(ah_credentials::admission::GatingWindow::Weekly) => Self::Weekly,
            None => Self::None,
        }
    }

    /// The window of a deferred opening, from its wait's cause
    /// ([`AdmissionCause::of_deferral`]): the gate that denied the account the
    /// eta belongs to, none for the concurrency-cap wait.
    pub fn of_deferral(cause: &str) -> Self {
        match AdmissionCause::of_deferral(cause) {
            AdmissionCause::FiveHour => Self::FiveHour,
            AdmissionCause::Weekly => Self::Weekly,
            _ => Self::None,
        }
    }
}

/// Why an account entered a limit (`account_limit_events_total{cause}`,
/// `MAS-AREQ2`'s Observation), from the sessions live on it at that instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LimitCause {
    /// At least one live session was bound by Agent Harbor's choice.
    Placed,
    /// Every live session was forced: a named account or an override
    /// ([`SelectionReason::is_forced`]).
    Forced,
    /// No live session: spending outside Agent Harbor.
    Outside,
}

impl LimitCause {
    /// Every cause, in exposition order: the closed label set.
    pub const ALL: [Self; 3] = [Self::Placed, Self::Forced, Self::Outside];

    /// The `cause` label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Placed => "placed",
            Self::Forced => "forced",
            Self::Outside => "outside",
        }
    }

    /// The cause of a limit entered with `placed` and `forced` sessions live.
    pub fn of_live(placed: u32, forced: u32) -> Self {
        if placed > 0 {
            Self::Placed
        } else if forced > 0 {
            Self::Forced
        } else {
            Self::Outside
        }
    }
}

impl SelectionReason {
    /// Whether a session bound for this reason was forced on its account, as
    /// `MAS-AREQ2`'s Measure counts forced launches: a named account or an
    /// explicit override after a warning. Every other reason is Agent
    /// Harbor's placement, affinity and associated accounts included (they
    /// continue a placement it made or follow its repository policy; counting
    /// them as forced would flatter the selection in the measure that audits
    /// it, the manager's decision of 2026-11-22). The overrides are forced
    /// whichever bound they go past: `five_hour_override` and its weekly twin
    /// `weekly_override` past a gate's denial, `cap_override` past the
    /// fail-safe cap, each launched with a warning (`#mas-admission`).
    pub fn is_forced(self) -> bool {
        match self {
            Self::Named | Self::FiveHourOverride | Self::WeeklyOverride | Self::CapOverride => true,
            Self::SessionAffinity
            | Self::NativeSessionAffinity
            | Self::AssociatedAccount
            | Self::OnlyAccount
            | Self::Policy
            | Self::LoadFallback
            | Self::Switched => false,
        }
    }

    /// Whether a binding made for this reason is chosen by the scored
    /// selection or the load fallback, the bindings `MAS-AREQ7` measure (a)
    /// covers. A named account, a session or native-session affinity, an
    /// associated account (`MAS-AREQ4`, `MAS-INV5`), the only account and a
    /// runtime switch are not: the weekly ordering never chose them. The
    /// overrides are: the library picks the overridden account among the
    /// candidates, whether the gate that refused them is the five-hour or the
    /// weekly one, or every candidate stood at its concurrency bound.
    pub fn is_ordered_by_selection(self) -> bool {
        match self {
            Self::Policy
            | Self::LoadFallback
            | Self::FiveHourOverride
            | Self::WeeklyOverride
            | Self::CapOverride => true,
            Self::Named
            | Self::SessionAffinity
            | Self::NativeSessionAffinity
            | Self::AssociatedAccount
            | Self::OnlyAccount
            | Self::Switched => false,
        }
    }
}

/// One competitor of the reset ordering at one opening: a candidate that
/// passed the hard exclusions and holds at least
/// [`RESET_ORDER_MIN_UNSPENT_SHARE`] of its weekly window.
#[derive(Debug, Clone, PartialEq)]
pub struct ResetCompetitor {
    /// The account name.
    pub name: String,
    /// When its account-wide weekly window resets (Unix ms).
    pub reset_at_ms: i64,
    /// Whether admission denied it, or it was at its concurrency bound, at
    /// this opening.
    pub refused: bool,
}

/// The competitors of the reset ordering at one opening
/// ([`AdmittedOrder::reset_order`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResetOrderFacts {
    /// Every competitor, in no particular order.
    pub competitors: Vec<ResetCompetitor>,
}

impl ResetOrderFacts {
    /// The outcome of binding `bound` for `reason`.
    ///
    /// The measure applies when the reason is one the selection orders
    /// ([`SelectionReason::is_ordered_by_selection`]) and some competitor
    /// resets at least [`RESET_ORDER_MIN_SEPARATION_MS`] after the earliest
    /// one: two competitors whose resets the ordering can tell apart. A
    /// competitor within that separation of the earliest reset is not told
    /// apart from it, so binding any of that leading group is `earliest`; a
    /// binding outside it is `blocked` when every account of the group was
    /// refused (by admission or its concurrency bound), and `other` when one
    /// of them was not.
    pub fn outcome(&self, bound: &str, reason: SelectionReason) -> ResetOrderOutcome {
        if !reason.is_ordered_by_selection() {
            return ResetOrderOutcome::NotApplicable;
        }
        let Some(earliest) = self.competitors.iter().map(|c| c.reset_at_ms).min() else {
            return ResetOrderOutcome::NotApplicable;
        };
        let horizon = earliest.saturating_add(RESET_ORDER_MIN_SEPARATION_MS);
        if !self.competitors.iter().any(|c| c.reset_at_ms >= horizon) {
            return ResetOrderOutcome::NotApplicable;
        }
        let mut leading = self.competitors.iter().filter(|c| c.reset_at_ms < horizon);
        if leading.clone().any(|c| c.name == bound) {
            ResetOrderOutcome::Earliest
        } else if leading.all(|c| c.refused) {
            ResetOrderOutcome::Blocked
        } else {
            ResetOrderOutcome::Other
        }
    }
}

/// The competitors among `permitted` (the candidates the repository policy
/// permits) at `now`: not held back by the limit book or a known limit,
/// passing the selection's hard exclusions
/// ([`ah_credentials::passes_hard_exclusions`]), with a weekly reading that
/// holds at least [`RESET_ORDER_MIN_UNSPENT_SHARE`] unspent. `refused` is the
/// admission stage's denial or the concurrency bound the selection applied
/// (`bounds`, else `default_bound`).
fn reset_competitors(
    permitted: &[AccountCandidate],
    limited: &HashSet<String>,
    denied: &HashSet<String>,
    bounds: &HashMap<String, u32>,
    default_bound: u32,
    now: DateTime<Utc>,
) -> ResetOrderFacts {
    let competitors = permitted
        .iter()
        .filter(|candidate| !limited.contains(&candidate.account.name))
        .filter(|candidate| candidate.limits.limited_until(now).is_none())
        .filter(|candidate| ah_credentials::passes_hard_exclusions(&candidate.account, now))
        .filter_map(|candidate| {
            let expiry = ah_credentials::weekly_expiry(&candidate.limits, now)?;
            let unspent = expiry.unspent_share?;
            // The share is `1 - used/100` in binary floating point: a window
            // reported 90% used reads 0.09999999999999998, and the measure
            // means it to hold exactly 10%.
            if unspent + RESET_ORDER_SHARE_TOLERANCE < RESET_ORDER_MIN_UNSPENT_SHARE {
                return None;
            }
            let name = &candidate.account.name;
            let bound = bounds.get(name).copied().unwrap_or(default_bound);
            Some(ResetCompetitor {
                name: name.clone(),
                reset_at_ms: expiry.reset_at_ms,
                refused: denied.contains(name) || candidate.concurrent_sessions >= bound,
            })
        })
        .collect();
    ResetOrderFacts { competitors }
}

/// How one capture session came to be bound to its account, as the
/// observability of `MAS-AREQ7` exports it: the decision reason (the
/// `selection_reason` of the answer), whether the weekly reset ordering decided
/// it, and the account's weekly expiry at that moment. None of it names an
/// account; the metric carries the existing account label only.
#[derive(Debug, Clone, PartialEq)]
pub struct BindingDecision {
    /// The decision reason: why this account.
    pub reason: SelectionReason,
    /// The weekly reset ordering decided the binding
    /// ([`RankedAccount::reset_ordering_decided`]).
    pub reset_ordering_decided: bool,
    /// The account's weekly window at the binding.
    pub weekly_expiry: Option<ah_account_limits::WeeklyExpiry>,
    /// How the binding stands against the weekly reset ordering
    /// ([`ResetOrderFacts::outcome`]); `NotApplicable` unless the ranking
    /// that produced it measured it ([`Self::with_reset_order`]).
    pub reset_order: ResetOrderOutcome,
    /// How the admission stage passed the account (`None`: the stage did not
    /// rank it: a named, affinity or hint binding, the load fallback).
    pub admission: Option<SlotAdmission>,
    /// The account's live sessions and its cap in force when it was bound,
    /// when the site that built the decision read them ([`Self::with_load`]).
    pub load: Option<AccountLoad>,
}

/// An account's live sessions and the concurrency cap in force for it at one
/// binding (OBS-AREQ17: `account_over_cap_bindings_total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountLoad {
    /// Live sessions bound to it before this binding.
    pub live: u32,
    /// The cap in force: the bound the admission stage applied, else the
    /// configured `max-concurrent-per-account`.
    pub cap: u32,
}

impl AccountLoad {
    /// Whether the account was already at or above its cap.
    pub fn at_or_over_cap(self) -> bool {
        self.live >= self.cap
    }
}

impl BindingDecision {
    /// The decision of binding `ranked`.
    pub fn of(ranked: &RankedAccount) -> Self {
        Self {
            reason: ranked.reason,
            reset_ordering_decided: ranked.reset_ordering_decided,
            weekly_expiry: ranked.weekly_expiry,
            reset_order: ResetOrderOutcome::NotApplicable,
            admission: ranked.admission,
            load: None,
        }
    }

    /// The decision of binding `ranked`, with its reset-order outcome among
    /// `facts` (the opening's [`AdmittedOrder::reset_order`]).
    pub fn of_admitted(ranked: &RankedAccount, facts: &ResetOrderFacts) -> Self {
        Self {
            reset_order: facts.outcome(&ranked.name, ranked.reason),
            ..Self::of(ranked)
        }
    }

    /// A binding no ranking decided (a named account), with the account's
    /// weekly window as read now.
    pub fn unranked(
        reason: SelectionReason,
        weekly_expiry: Option<ah_account_limits::WeeklyExpiry>,
    ) -> Self {
        Self {
            reason,
            reset_ordering_decided: false,
            weekly_expiry,
            reset_order: ResetOrderOutcome::NotApplicable,
            admission: None,
            load: None,
        }
    }

    /// This decision with the account's `load` at the binding.
    pub fn with_load(self, load: AccountLoad) -> Self {
        Self {
            load: Some(load),
            ..self
        }
    }

    /// The admission decision this binding records
    /// (`admission_decisions_total`, `specs/Remote-LLM-Proxy.md` § Selection
    /// and admission counters), or `None` for a binding made without admission
    /// (`MAS-INV5`: named, affinity and associated bindings; a switch is no
    /// opening) and for one of a ranking without the stage.
    ///
    /// - `five_hour_override` and `weekly_override`: `overridden`, with the
    ///   window whose gate denied the account.
    /// - `cap_override`: `overridden` with `max_concurrent`, the fail-safe cap
    ///   it goes above.
    /// - `load_fallback`: `overridden`; the cause is `max_concurrent` when the
    ///   account was at or above its cap (the path on which the cap is not
    ///   enforced), `other` otherwise (every candidate was backed off or
    ///   limited).
    /// - `policy` and `only_account`: the account's own gate outcome:
    ///   `admitted` (cause `none`) or `unavailable` (cause its window).
    pub fn admission_decision(&self) -> Option<(AdmissionDecision, AdmissionCause)> {
        match self.reason {
            SelectionReason::Named
            | SelectionReason::SessionAffinity
            | SelectionReason::NativeSessionAffinity
            | SelectionReason::AssociatedAccount
            | SelectionReason::Switched => None,
            SelectionReason::FiveHourOverride | SelectionReason::WeeklyOverride => Some((
                AdmissionDecision::Overridden,
                self.admission.map_or(AdmissionCause::Other, |a| {
                    AdmissionCause::of_window(a.window())
                }),
            )),
            SelectionReason::CapOverride => {
                Some((AdmissionDecision::Overridden, AdmissionCause::MaxConcurrent))
            }
            SelectionReason::LoadFallback => Some((
                AdmissionDecision::Overridden,
                if self.load.is_some_and(AccountLoad::at_or_over_cap) {
                    AdmissionCause::MaxConcurrent
                } else {
                    AdmissionCause::Other
                },
            )),
            SelectionReason::Policy | SelectionReason::OnlyAccount => match self.admission? {
                SlotAdmission::Admitted { .. } => {
                    Some((AdmissionDecision::Admitted, AdmissionCause::None))
                }
                SlotAdmission::Unavailable { window, .. } => Some((
                    AdmissionDecision::Unavailable,
                    AdmissionCause::of_window(window),
                )),
                SlotAdmission::Overridden { window, .. } => Some((
                    AdmissionDecision::Overridden,
                    AdmissionCause::of_window(window),
                )),
                SlotAdmission::CapOverridden { .. } => {
                    Some((AdmissionDecision::Overridden, AdmissionCause::MaxConcurrent))
                }
            },
        }
    }

    /// The `window` label of the admission decision this binding records
    /// ([`Self::admission_decision`]): the window that gated the bound
    /// account when the admission stage ranked it (whatever the outcome,
    /// `cap_override` included), [`AdmissionWindow::None`] for a binding the
    /// stage did not rank (the load fallback).
    pub fn admission_window(&self) -> AdmissionWindow {
        AdmissionWindow::of(self.admission.map(|admission| admission.window()))
    }

    /// The days-to-reset bucket of the account's **weekly** window: the metric
    /// label ([`ah_account_limits::DAYS_TO_RESET_BUCKETS`]).
    pub fn days_to_reset_bucket(&self) -> &'static str {
        self.weekly_expiry.as_ref().map_or(
            ah_account_limits::DAYS_UNKNOWN,
            ah_account_limits::WeeklyExpiry::bucket,
        )
    }
}

/// The pool's admission hook (VAR-AREQ3, milestone M27.2; Q120, Q121, Q86):
/// the [`OrderInputs::limited`] set of a selection whose held accounts are
/// `holds`, each with its cause.
///
/// Without `pool` (no claim owner's view of the members in use: the pool is
/// disabled) the set is every held account, as before the pool, and no
/// verdict is returned. With it, an account held only for its tried
/// member's own fault leaves the set while its pool has an unused, usable
/// member ([`ah_credentials::pool_admission::apply_pool_admission`]); an
/// account held for its shared limit never does. Either way only the set
/// changes: the ranking that consumes it is the same (no second
/// dispatcher, Q121).
pub fn held_after_pool(
    accounts: &[Account],
    holds: &std::collections::BTreeMap<String, ah_credentials::pool_admission::HoldCause>,
    pool: Option<&dyn ah_credentials::pool_admission::PoolMemberUse>,
) -> (
    HashSet<String>,
    Option<ah_credentials::pool_admission::PoolAdmission>,
) {
    match pool {
        None => (holds.keys().cloned().collect(), None),
        Some(in_use) => {
            let pooled =
                ah_credentials::pool_admission::apply_pool_admission(accounts, holds, &|name| {
                    in_use.members_in_use(name)
                });
            (pooled.held.clone(), Some(pooled))
        }
    }
}

/// The accounts to try for a capture session, in order, each with why.
///
/// Empty when the agent has no active account outside `exclude`. A
/// [`NoPermittedAccountError`] when it has some but the policy permits none
/// (the fail-closed `disjoint-repository-llm-policy`, decision Q36).
pub fn candidate_order(
    inputs: &OrderInputs<'_>,
) -> Result<Vec<(String, SelectionReason)>, NoPermittedAccountError> {
    Ok(candidate_order_explained(inputs)?
        .into_iter()
        .map(|ranked| (ranked.name, ranked.reason))
        .collect())
}

/// [`candidate_order`] with the decision reason of each load-fallback
/// account ([`RankedAccount::decided_by`]). The first account's reason is
/// also logged, so an operator can see when the reset ordering decided a
/// binding.
pub fn candidate_order_explained(
    inputs: &OrderInputs<'_>,
) -> Result<Vec<RankedAccount>, NoPermittedAccountError> {
    Ok(explain(inputs, None)?.ranked)
}

/// [`candidate_order_explained`] with the five-hour admission stage
/// (`MAS-INV1` stage 2, `specs/Remote-LLM-Proxy-Account-Selection.md` step 4,
/// `specs/Credentials-Management.md` § Five-hour admission) applied to the
/// scored selection by the selection library itself
/// ([`ah_credentials::select_assignments_admitted`]):
///
/// - the gate tests every eligible account before the score and the overdue
///   boost rank them; the accounts it denies are never ranked and never
///   reached by the load fallback (`MAS-INV2`, `MAS-INV28`);
/// - named, affinity and hint bindings (steps 1 to 3) are not gated, and the
///   load fallback of step 5 is not either (`MAS-INV5`); they reach the gate
///   as live load through `inputs.live` at the next opening;
/// - when nothing passes: an interactive opening, or a runtime re-bind
///   (`alternates_only`, which fails open: SEL-T-114), is offered the denied
///   accounts by lowest load with [`SelectionReason::FiveHourOverride`] and
///   the warning in [`RankedAccount::admission`]; any other opening with no
///   hint is [`AdmittedOrder::deferred`].
///
/// `admission.launch_class` is the opening's class; the clock is
/// `inputs.now`.
pub fn candidate_order_admitted(
    inputs: &OrderInputs<'_>,
    admission: &AdmissionInputs,
) -> Result<AdmittedOrder, NoPermittedAccountError> {
    explain(inputs, Some(admission))
}

fn explain(
    inputs: &OrderInputs<'_>,
    admission: Option<&AdmissionInputs>,
) -> Result<AdmittedOrder, NoPermittedAccountError> {
    let mut notes = RankNotes::default();
    let order = rank_candidates(inputs, admission, &mut notes)?;
    let ranked: Vec<RankedAccount> = order
        .into_iter()
        .map(|(name, reason)| {
            let decided_by = notes
                .decided
                .get(&name)
                .copied()
                .filter(|_| reason == SelectionReason::LoadFallback);
            let reset_ordering_decided = decided_by == Some(LoadFallbackDecider::WeeklyReset)
                || notes.scored_by_reset.contains(&name);
            let weekly_expiry =
                inputs.accounts.iter().find(|account| account.name == name).and_then(|account| {
                    ah_credentials::weekly_expiry(
                        &inputs.limits.account_limits(account),
                        inputs.now,
                    )
                });
            let admission = notes.admission.get(&name).copied();
            RankedAccount {
                name,
                reason,
                decided_by,
                reset_ordering_decided,
                weekly_expiry,
                admission,
            }
        })
        .collect();
    if let Some(first) = ranked.first() {
        if let Some(outcome) = first.admission {
            match outcome.warning() {
                Some(warning) => tracing::warn!(
                    agent = inputs.agent.cli_arg(),
                    account = %first.name,
                    admission = outcome.as_str(),
                    %warning,
                    "remote proxy: no account passes admission or has room under its concurrency cap; overriding"
                ),
                None => tracing::info!(
                    agent = inputs.agent.cli_arg(),
                    account = %first.name,
                    admission = outcome.as_str(),
                    "remote proxy: the admission stage passed the session's account"
                ),
            }
        }
    }
    if let Some(wait) = &notes.deferred {
        tracing::info!(
            agent = inputs.agent.cli_arg(),
            retry_after_ms = wait.retry_after_ms,
            eta_account = %wait.account_name,
            cause = wait.cause,
            "remote proxy: no account passes admission or has room under its concurrency cap; the opening waits"
        );
    }
    if let Some(first) = ranked.first().filter(|first| first.reset_ordering_decided) {
        tracing::info!(
            agent = inputs.agent.cli_arg(),
            account = %first.name,
            selection_reason = first.reason.as_str(),
            decided_by = first.decided_by.map_or("overdue_boost", LoadFallbackDecider::as_str),
            "remote proxy: the weekly reset ordering decided the session's account"
        );
    }
    Ok(AdmittedOrder {
        ranked,
        deferred: notes.deferred,
        gate_states: notes.gate_states,
        reset_order: notes.reset_order,
        bounds: notes.bounds,
        evaluations: notes.evaluations,
    })
}

fn rank_candidates(
    inputs: &OrderInputs<'_>,
    admission: Option<&AdmissionInputs>,
    notes: &mut RankNotes,
) -> Result<Vec<(String, SelectionReason)>, NoPermittedAccountError> {
    let eligible: Vec<&Account> = inputs
        .accounts
        .iter()
        .filter(|account| account.status == AccountStatus::Active && !account.encrypted)
        .filter(|account| !inputs.exclude.contains(&account.name))
        .collect();
    let as_candidates = |accounts: &[&Account]| -> Vec<AccountCandidate> {
        let mut candidates: Vec<AccountCandidate> = accounts
            .iter()
            .map(|account| AccountCandidate {
                account: (*account).clone(),
                limits: inputs.limits.account_limits(account),
                concurrent_sessions: inputs.live.get(&account.name).copied().unwrap_or(0),
                overdue_target_seconds: None,
            })
            .collect();
        // The operator's per-account depletion targets (`MAS-AREQ7`).
        inputs.overdue.apply_to_candidates(&mut candidates);
        candidates
    };
    // Policy first: nothing it excludes is ever returned.
    let permitted: Vec<AccountCandidate> = match inputs.policy {
        Some(policy) => {
            filter_candidates_by_repo_policy(&as_candidates(&eligible), policy, &inputs.agent)?
                .candidates
        }
        None => as_candidates(&eligible),
    };
    let tier = |account: &Account| -> usize {
        let policy_tier = inputs
            .policy
            .map(|policy| policy.preference_tier(&ConfiguredAccount::from_account(account)))
            .unwrap_or(0);
        policy_tier * 2 + usize::from(inputs.default_account != Some(account.name.as_str()))
    };

    let mut order: Vec<(String, SelectionReason)> = Vec::new();
    let push = |order: &mut Vec<(String, SelectionReason)>, name: &str, reason| {
        if !order.iter().any(|(existing, _)| existing == name) {
            order.push((name.to_string(), reason));
        }
    };
    let is_permitted = |name: &str| permitted.iter().any(|c| c.account.name == name);

    // FC10: affinity and the device's hint are preferences; neither binds a
    // session to an account the limit book holds as limited while a permitted
    // account is free. Such an account then ranks with the other limited ones
    // below (a last resort). With no free account, they still lead.
    let any_free = permitted.iter().any(|c| !inputs.limited.contains(&c.account.name));
    let hint_applies = |name: &str| !(any_free && inputs.limited.contains(name));
    // Each hint with its reason and whether it is the AH session's own
    // record, the only one that can continue a live session (`MAS-INV5`).
    let hints: Vec<(&str, SelectionReason, bool)> = if inputs.alternates_only {
        Vec::new()
    } else {
        [
            (
                inputs.session_affinity,
                SelectionReason::SessionAffinity,
                true,
            ),
            (
                inputs.native_session_affinity,
                SelectionReason::NativeSessionAffinity,
                false,
            ),
            (
                inputs.forked_from_affinity,
                SelectionReason::SessionAffinity,
                false,
            ),
            (
                inputs.associated_account,
                SelectionReason::AssociatedAccount,
                false,
            ),
        ]
        .into_iter()
        .filter_map(|(hint, reason, own)| {
            hint.filter(|name| is_permitted(name) && hint_applies(name))
                .map(|name| (name, reason, own))
        })
        .collect()
    };

    // The scored selection, repeated to rank every eligible candidate.
    let mut pool: Vec<AccountCandidate> = permitted
        .iter()
        .filter(|candidate| !inputs.limited.contains(&candidate.account.name))
        .cloned()
        .collect();
    let scored_reason = if permitted.len() == 1 {
        SelectionReason::OnlyAccount
    } else {
        SelectionReason::Policy
    };
    // A runtime re-bind fails open: a limited account cannot continue, so the
    // switch never fails for admission (`#mas-admission` § What the gate does
    // not touch, SEL-T-114).
    let admission: Option<AdmissionInputs> = admission.map(|admission| AdmissionInputs {
        launch_class: if inputs.alternates_only {
            ah_credentials::LaunchClass::Interactive
        } else {
            admission.launch_class
        },
        ..admission.clone()
    });
    // The admission of a NEW binding outside the scored selection: the hints
    // and the load fallback bind no account at its concurrency bound, and no
    // account stage 2 refused (the manager's direction of 2026-11-17,
    // `#mas-admission` § Every binding path). Not for a runtime switch, which
    // moves a live session and never fails (`alternates_only`), and not
    // without the stage (the shipped order, which binds nothing:
    // `candidate_order_explained` lists what a session may use).
    let new_binding = admission.as_ref().filter(|_| !inputs.alternates_only);
    let within_bound = |candidate: &AccountCandidate| match new_binding {
        Some(admission) => ah_credentials::within_new_binding_bound(
            candidate,
            inputs.weights,
            admission,
            inputs.now,
        ),
        None => true,
    };
    // Whether the hint of `reason` to `name` may bind the opening, given the
    // accounts stage 2 refused: the AH session's own continuing affinity
    // always (it is no new session, `MAS-INV5`); any other hint only below
    // its account's bound and when stage 2 did not refuse it.
    let honoured = |name: &str, own: bool, denied: &HashSet<String>| -> bool {
        if new_binding.is_none() || (own && inputs.session_affinity_live) {
            return true;
        }
        !denied.contains(name)
            && permitted.iter().find(|c| c.account.name == name).is_some_and(&within_bound)
    };
    // The accounts stage 2 denied: never ranked, never a hint, never a load
    // fallback.
    let mut denied: HashSet<String> = HashSet::new();
    // The hints go first. Without the stage they need no refusal to be
    // known; with it they are placed after the first pass, which tells which
    // accounts stage 2 refused.
    let mut hints_placed = false;
    let place_hints = |order: &mut Vec<(String, SelectionReason)>, denied: &HashSet<String>| {
        for (name, reason, own) in &hints {
            if honoured(name, *own, denied) {
                push(order, name, *reason);
            } else {
                tracing::info!(
                    agent = inputs.agent.cli_arg(),
                    account = %name,
                    hint = reason.as_str(),
                    "remote proxy: the hint's account is at its concurrency bound or refused by \
                     admission; the opening spills to the scored selection"
                );
            }
        }
    };
    if new_binding.is_none() {
        place_hints(&mut order, &denied);
        hints_placed = true;
    }
    // The concurrency bound the first pass held each candidate to, for the
    // reset-order facts (reported by the library, never applied here).
    let mut bounds: HashMap<String, u32> = HashMap::new();
    let mut first_pass = true;
    let mut admitted_any = false;
    while !pool.is_empty() {
        let tiers: Vec<usize> = pool.iter().map(|candidate| tier(&candidate.account)).collect();
        let (picked, admitted_as) = match &admission {
            None => (
                select_assignments_with_tiers(
                    &pool,
                    1,
                    inputs.weights,
                    inputs.rotation,
                    &inputs.agent,
                    inputs.now,
                    &tiers,
                )
                .into_iter()
                .next(),
                None,
            ),
            Some(admission) => {
                let selection = select_assignments_admitted(
                    &pool,
                    1,
                    inputs.weights,
                    inputs.rotation,
                    &inputs.agent,
                    inputs.now,
                    &tiers,
                    admission,
                );
                // The first pass tests every account of the pool on the
                // opening's snapshot; later passes repeat it on fewer.
                if first_pass {
                    denied.extend(selection.denied.iter().map(|(name, _)| name.clone()));
                    bounds.extend(selection.bounds.iter().cloned());
                    notes.bounds = selection.bounds.clone();
                    notes.gate_states = selection.gate_states.clone();
                    notes.evaluations = selection.evaluations.clone();
                }
                if !hints_placed {
                    place_hints(&mut order, &denied);
                    hints_placed = true;
                }
                if let Some(wait) = selection.deferred {
                    // Nothing passed: an opening with an account already in
                    // the order (a hint, or an admitted account an earlier
                    // pass ranked) is bound to it; otherwise it waits.
                    if order.is_empty() {
                        notes.deferred = Some(wait);
                        return Ok(Vec::new());
                    }
                    break;
                }
                (
                    selection.assignments.into_iter().next(),
                    selection.admissions.into_iter().next(),
                )
            }
        };
        first_pass = false;
        let Some(first) = picked else {
            break;
        };
        let reset_decided = match &admission {
            None => reset_ordering_decided_with_tiers(
                &pool,
                inputs.weights,
                inputs.rotation,
                &inputs.agent,
                inputs.now,
                &tiers,
                &first.account_name,
            ),
            Some(admission) => reset_ordering_decided_admitted(
                &pool,
                inputs.weights,
                inputs.rotation,
                &inputs.agent,
                inputs.now,
                &tiers,
                admission,
                &first.account_name,
            ),
        };
        if reset_decided {
            notes.scored_by_reset.insert(first.account_name.clone());
        }
        let reason = match admitted_as {
            Some(SlotAdmission::Overridden { window, .. }) => {
                // An override is the fail-open of a launch nothing admits;
                // once the gate admitted an account, the accounts it denied
                // are not alternates of it.
                if admitted_any {
                    break;
                }
                // The reason names the window whose gate refused, as the
                // library's outcome does (`MAS-AREQ9`).
                match window {
                    GatingWindow::FiveHour => SelectionReason::FiveHourOverride,
                    GatingWindow::Weekly => SelectionReason::WeeklyOverride,
                }
            }
            Some(_) => {
                admitted_any = true;
                scored_reason
            }
            None => scored_reason,
        };
        if let Some(admitted_as) = admitted_as {
            notes.admission.insert(first.account_name.clone(), admitted_as);
        }
        push(&mut order, &first.account_name, reason);
        pool.retain(|candidate| candidate.account.name != first.account_name);
    }
    // With an empty pool (every permitted account limited) no pass ran: no
    // account was refused, and the hints are placed now.
    if !hints_placed {
        place_hints(&mut order, &denied);
    }

    // The reset ordering's population at this opening (OBS-AREQ17): read
    // from what the passes above decided, changing none of it.
    notes.reset_order = reset_competitors(
        &permitted,
        inputs.limited,
        &denied,
        &bounds,
        inputs.weights.max_concurrent_per_account,
        inputs.now,
    );

    // What the scored selection excluded (at the cap, backed off, limited).
    // An account the gate denied is not among them (`MAS-INV2`): it is
    // reached only by the reasoned override above.
    let rest: Vec<AccountCandidate> = permitted
        .iter()
        .filter(|candidate| !order.iter().any(|(name, _)| *name == candidate.account.name))
        .filter(|candidate| !denied.contains(&candidate.account.name))
        .cloned()
        .collect();
    // Step 5 binds a new session only below its account's bound (the
    // fail-safe cap holds at every binding path); what is at its bound is
    // kept for the outcome of `OD-25` below.
    let (mut rest, at_bound): (Vec<AccountCandidate>, Vec<AccountCandidate>) =
        rest.into_iter().partition(|candidate| within_bound(candidate));
    // A held (limited) account is a last resort for a new session only while
    // no account that is not held is merely at its bound: binding a session
    // to an account that cannot serve it (FC10, Q98) is no way around the
    // cap, and its first request would only switch it onto that account.
    if new_binding.is_some()
        && at_bound
            .iter()
            .any(|candidate| !inputs.limited.contains(&candidate.account.name))
    {
        rest.retain(|candidate| !inputs.limited.contains(&candidate.account.name));
    }
    let limited: Vec<bool> = rest
        .iter()
        .map(|candidate| inputs.limited.contains(&candidate.account.name))
        .collect();
    let tiers: Vec<usize> = rest.iter().map(|candidate| tier(&candidate.account)).collect();
    // The one ranking library decides: limited last, least loaded, tier,
    // earliest weekly reset, name.
    for (index, decider) in rank_load_fallback(&rest, &limited, &tiers, inputs.weights) {
        let candidate = &rest[index];
        // A switch never moves to a limited account; at the cap it may.
        if inputs.alternates_only && inputs.limited.contains(&candidate.account.name) {
            continue;
        }
        let reason = if inputs.alternates_only {
            scored_reason
        } else {
            SelectionReason::LoadFallback
        };
        notes.decided.insert(candidate.account.name.clone(), decider);
        push(&mut order, &candidate.account.name, reason);
    }

    // Every account the opening could still be bound to is at its bound, and
    // none was refused (a refusal took the gate's own outcome above): the
    // outcome of `OD-25`, decided by the library both sites call
    // (`MAS-CON1`). An interactive opening goes above the bound with the
    // reasoned `cap_override`; any other waits (`concurrency_cap`).
    if let Some(admission) = new_binding.filter(|_| order.is_empty() && !at_bound.is_empty()) {
        let limited: Vec<bool> = at_bound
            .iter()
            .map(|candidate| inputs.limited.contains(&candidate.account.name))
            .collect();
        let tiers: Vec<usize> = at_bound.iter().map(|candidate| tier(&candidate.account)).collect();
        match ah_credentials::bound_exhausted_outcome(
            &at_bound,
            &limited,
            &tiers,
            inputs.weights,
            admission,
            inputs.now,
        ) {
            Some(ah_credentials::BoundExhausted::Override { index, admission }) => {
                let name = at_bound[index].account.name.clone();
                notes.admission.insert(name.clone(), admission);
                push(&mut order, &name, SelectionReason::CapOverride);
            }
            Some(ah_credentials::BoundExhausted::Wait(wait)) => {
                notes.deferred = Some(wait);
                return Ok(Vec::new());
            }
            None => {}
        }
    }
    Ok(order)
}

/// What a selection strategy other than the default reads of each account
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1).
pub struct StrategyReadings<'a> {
    /// The share of an account's binding window still unspent, 0-1: the
    /// smaller remaining share of its account-wide `rolling_5h` and `weekly`
    /// windows ([`binding_headroom`]); `None` when the limit book holds no
    /// reading of either.
    pub headroom: &'a dyn Fn(&str) -> Option<f64>,
    /// When each account was last used by a session of this proxy host
    /// (the latest `last_used` of the capture sessions bound to it); an
    /// account no session is bound to is absent.
    pub last_used: &'a HashMap<String, DateTime<Utc>>,
}

/// The headroom of an account in its binding window: the smaller share still
/// unspent of its account-wide `rolling_5h` window (unless the 5-hour limit is
/// absent, AL48) and `weekly` window, which is what limits it first. `None`
/// when neither window has a reading.
pub fn binding_headroom(limits: &ah_credentials::AccountLimits) -> Option<f64> {
    let five_hour = limits
        .rolling_5h
        .as_ref()
        .filter(|_| !limits.five_hour_superseded())
        .and_then(ah_credentials::remaining_fraction);
    let weekly = limits.weekly.as_ref().and_then(ah_credentials::remaining_fraction);
    match (five_hour, weekly) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// `order` (the ranking of the scored selection, [`RankedAccount`]) with the
/// scored accounts reordered by `strategy`: a strategy replaces only the
/// ordering of step 4 (ASTR-AREQ1), so the accounts a hint named come first
/// as before, the load fallback follows as before, and the candidates, the
/// per-account cap and the five-hour admission are exactly those of the
/// scored selection, because only accounts it ranked are reordered, among
/// the places it gave them. Ties keep the scored order (`sort_by` is stable),
/// "ties as `balanced`".
///
/// - `balanced`: `order` unchanged.
/// - `highest-limit`: the account with the most headroom in its binding window
///   ([`binding_headroom`]) first; an account with no reading after every
///   account with one.
/// - `round-robin`: the account used least recently by this proxy host's
///   sessions first, one no session of the host is bound to before all.
///
/// An account whose place a strategy decided is not one the weekly reset
/// ordering decided, so that flag is cleared for the reordered accounts.
pub fn order_by_strategy(
    mut order: Vec<RankedAccount>,
    strategy: ah_domain_types::AccountStrategy,
    readings: &StrategyReadings<'_>,
) -> Vec<RankedAccount> {
    use ah_domain_types::AccountStrategy;
    use std::cmp::Ordering;
    if strategy == AccountStrategy::Balanced {
        return order;
    }
    let scored = |ranked: &RankedAccount| {
        matches!(
            ranked.reason,
            SelectionReason::Policy | SelectionReason::OnlyAccount
        )
    };
    let slots: Vec<usize> = (0..order.len()).filter(|index| scored(&order[*index])).collect();
    let mut picked: Vec<RankedAccount> = slots.iter().map(|index| order[*index].clone()).collect();
    picked.sort_by(|a, b| match strategy {
        AccountStrategy::Balanced => Ordering::Equal,
        AccountStrategy::HighestLimit => {
            match ((readings.headroom)(&a.name), (readings.headroom)(&b.name)) {
                (Some(a), Some(b)) => b.total_cmp(&a),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        // `None` (never used) sorts before every `Some`.
        AccountStrategy::RoundRobin => {
            readings.last_used.get(&a.name).cmp(&readings.last_used.get(&b.name))
        }
    });
    for (slot, mut ranked) in slots.into_iter().zip(picked) {
        ranked.reset_ordering_decided = false;
        order[slot] = ranked;
    }
    order
}

/// Live sessions per session agent and bound account name, every device
/// (decision Q39: an account of a login family is bound by sessions of more
/// than one agent; `super::injection::live_load` turns it into the load of
/// each candidate account).
pub type LiveBindings = HashMap<(AgentSoftware, String), u32>;

/// Whether a capture session is live load at `now` (MAS-AREQ10): its last
/// answered inference is less than [`LIVE_INFERENCE_WINDOW`] old, or, with
/// none yet, it was issued less than [`LIVE_GRACE_WITHOUT_INFERENCE`] ago.
/// The grace is only for a session without inference: one whose inference is
/// older than the window is idle however recently it was issued.
pub fn is_live_load(
    last_inference_at: Option<DateTime<Utc>>,
    issued_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let within = |since: DateTime<Utc>, window: Duration| {
        now.signed_duration_since(since)
            < chrono::Duration::from_std(window).unwrap_or(chrono::Duration::MAX)
    };
    match last_inference_at {
        Some(at) => within(at, LIVE_INFERENCE_WINDOW),
        None => within(issued_at, LIVE_GRACE_WITHOUT_INFERENCE),
    }
}

/// A bucket of the `account_live_sessions_by_idle` gauge (EWS14 D4): the
/// time since a live session's last answered inference. The buckets are
/// cumulative (a session 4 minutes after its inference is in all three) and
/// the set is closed: these three are the only `idle` label values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdleBucket {
    /// Less than 5 minutes.
    Lt5m,
    /// Less than 30 minutes.
    Lt30m,
    /// Less than [`LIVE_INFERENCE_WINDOW`] (3 hours).
    Lt3h,
}

/// Sessions per idle bucket, in the order of [`IdleBucket::ALL`].
pub type IdleCounts = [u32; 3];

impl IdleBucket {
    /// Every bucket, narrowest first.
    pub const ALL: [IdleBucket; 3] = [IdleBucket::Lt5m, IdleBucket::Lt30m, IdleBucket::Lt3h];

    /// The `idle` label value.
    pub fn label(self) -> &'static str {
        match self {
            IdleBucket::Lt5m => "lt_5m",
            IdleBucket::Lt30m => "lt_30m",
            IdleBucket::Lt3h => "lt_3h",
        }
    }

    /// The bucket's exclusive upper bound on the time since the inference.
    pub fn bound(self) -> Duration {
        match self {
            IdleBucket::Lt5m => Duration::from_secs(5 * 60),
            IdleBucket::Lt30m => Duration::from_secs(30 * 60),
            IdleBucket::Lt3h => LIVE_INFERENCE_WINDOW,
        }
    }

    /// Whether a session whose last answered inference was at
    /// `last_inference_at` is in this bucket at `now`. A session with no
    /// inference yet (live only by [`LIVE_GRACE_WITHOUT_INFERENCE`]) is in
    /// none.
    pub fn contains(self, last_inference_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
        last_inference_at.is_some_and(|at| {
            now.signed_duration_since(at)
                < chrono::Duration::from_std(self.bound()).unwrap_or(chrono::Duration::MAX)
        })
    }
}

/// The live load of a capture session table: how many sessions bound to
/// each account are live load at `now` ([`is_live_load`]), from each bound
/// session's (account, last inference, issue time).
pub fn live_counts<'a>(
    bound: impl IntoIterator<Item = (&'a str, Option<DateTime<Utc>>, DateTime<Utc>)>,
    now: DateTime<Utc>,
) -> LiveSessionCounts {
    let mut counts = LiveSessionCounts::new();
    for (account, last_inference_at, issued_at) in bound {
        if is_live_load(last_inference_at, issued_at, now) {
            *counts.entry(account.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::remote_policy::{PortableRepoConstraint, PortableRepoLlmPolicy};

    fn account(name: &str) -> Account {
        Account::new(name.to_string(), AgentSoftware::Claude)
    }

    fn now() -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000, 0).expect("timestamp")
    }

    struct Fixture {
        accounts: Vec<Account>,
        live: LiveSessionCounts,
        limited: HashSet<String>,
        limits: StoreLimitSnapshots,
        weights: PolicyWeights,
        overdue: OverdueBoostSettings,
        rotation: RotationState,
    }

    impl Fixture {
        fn new(names: &[&str], cap: u32) -> Self {
            Self {
                accounts: names.iter().map(|name| account(name)).collect(),
                live: LiveSessionCounts::new(),
                limited: HashSet::new(),
                limits: StoreLimitSnapshots::default(),
                weights: SelectionSettings {
                    max_concurrent_per_account: cap,
                    ..SelectionSettings::default()
                }
                .weights(),
                overdue: OverdueBoostSettings::default(),
                rotation: RotationState::default(),
            }
        }

        fn inputs<'a>(
            &'a self,
            policy: Option<&'a EffectiveRepoLlmPolicy>,
            default_account: Option<&'a str>,
        ) -> OrderInputs<'a> {
            OrderInputs {
                agent: AgentSoftware::Claude,
                accounts: &self.accounts,
                policy,
                default_account,
                session_affinity: None,
                session_affinity_live: false,
                native_session_affinity: None,
                forked_from_affinity: None,
                associated_account: None,
                exclude: &[],
                alternates_only: false,
                live: &self.live,
                limited: &self.limited,
                limits: &self.limits,
                weights: &self.weights,
                overdue: &self.overdue,
                rotation: &self.rotation,
                now: now(),
            }
        }
    }

    fn names(order: &[(String, SelectionReason)]) -> Vec<&str> {
        order.iter().map(|(name, _)| name.as_str()).collect()
    }

    fn policy_of(
        accounts: &[Account],
        tokens: &[&str],
        preferred: &[&str],
    ) -> EffectiveRepoLlmPolicy {
        PortableRepoLlmPolicy {
            repositories: vec![PortableRepoConstraint {
                id: "governed".into(),
                allowed_providers: None,
                account_sets: vec![tokens.iter().map(|t| t.to_string()).collect()],
            }],
            preferred_accounts: preferred.iter().map(|t| t.to_string()).collect(),
        }
        .evaluate(&accounts.iter().map(ConfiguredAccount::from_account).collect::<Vec<_>>())
        .expect("permitted")
    }

    #[test]
    fn the_least_loaded_account_ranks_first_and_the_cap_falls_back_to_load() {
        let mut fixture = Fixture::new(&["a", "b", "c"], 2);
        fixture.live.insert("a".into(), 1);
        fixture.live.insert("b".into(), 0);
        fixture.live.insert("c".into(), 2);
        let order = candidate_order(&fixture.inputs(None, None)).expect("order");
        // c is at the cap: last, as the load fallback.
        assert_eq!(names(&order), vec!["b", "a", "c"]);
        assert_eq!(order[0].1, SelectionReason::Policy);
        assert_eq!(order[2].1, SelectionReason::LoadFallback);

        // Every account at the cap: the least loaded first.
        fixture.live.insert("a".into(), 3);
        fixture.live.insert("b".into(), 2);
        let order = candidate_order(&fixture.inputs(None, None)).expect("order");
        assert_eq!(names(&order), vec!["b", "c", "a"]);
        assert!(order.iter().all(|(_, reason)| *reason == SelectionReason::LoadFallback));
    }

    #[test]
    fn the_default_is_a_preference_and_affinity_comes_first() {
        let mut fixture = Fixture::new(&["a", "b", "c"], 2);
        let order = candidate_order(&fixture.inputs(None, Some("c"))).expect("order");
        assert_eq!(order[0].0, "c", "the default ranks first among equals");
        // ...but not past the cap.
        fixture.live.insert("c".into(), 2);
        let order = candidate_order(&fixture.inputs(None, Some("c"))).expect("order");
        assert_ne!(order[0].0, "c");

        // Affinity first, the device's hint second, even at the cap.
        let mut inputs = fixture.inputs(None, None);
        inputs.session_affinity = Some("c");
        inputs.associated_account = Some("b");
        let order = candidate_order(&inputs).expect("order");
        assert_eq!(&names(&order)[..2], &["c", "b"]);
        assert_eq!(order[0].1, SelectionReason::SessionAffinity);
        assert_eq!(order[1].1, SelectionReason::AssociatedAccount);
    }

    /// Decision Q119: the conversation record ranks after the AH session's
    /// affinity record and before the device's hint, even at the cap; it
    /// yields to a free account when the limit book holds its account as
    /// limited, like every affinity step; and its reason round-trips.
    #[test]
    fn the_conversation_record_ranks_between_affinity_and_the_hint() {
        let mut fixture = Fixture::new(&["a", "b", "c"], 2);
        fixture.live.insert("a".into(), 2);
        let mut inputs = fixture.inputs(None, None);
        inputs.session_affinity = Some("c");
        inputs.native_session_affinity = Some("a");
        inputs.associated_account = Some("b");
        let order = candidate_order(&inputs).expect("order");
        assert_eq!(&names(&order)[..3], &["c", "a", "b"]);
        assert_eq!(order[1].1, SelectionReason::NativeSessionAffinity);

        let mut inputs = fixture.inputs(None, None);
        inputs.native_session_affinity = Some("a");
        inputs.associated_account = Some("b");
        let order = candidate_order(&inputs).expect("order");
        assert_eq!(
            order[0],
            ("a".to_string(), SelectionReason::NativeSessionAffinity)
        );

        fixture.limited.insert("a".into());
        let mut inputs = fixture.inputs(None, None);
        inputs.native_session_affinity = Some("a");
        let order = candidate_order(&inputs).expect("order");
        assert_ne!(order[0].0, "a", "{order:?}");

        assert_eq!(
            SelectionReason::parse("native_session_affinity"),
            Some(SelectionReason::NativeSessionAffinity)
        );
    }

    /// FC10, requirement 3: neither the session's affinity record nor the
    /// device's hint binds a session to an account the limit book holds as
    /// limited while another account is free; both still lead when the
    /// account is not limited. With every account limited, the affinity
    /// account still leads (the order must name one, and a wait-out on it
    /// keeps the session's prompt cache).
    #[test]
    fn affinity_and_the_hint_never_lead_with_a_limited_account() {
        let mut fixture = Fixture::new(&["a", "b", "c"], 2);
        fixture.limited.insert("c".into());
        let mut inputs = fixture.inputs(None, None);
        inputs.session_affinity = Some("c");
        let order = candidate_order(&inputs).expect("order");
        assert_ne!(order[0].0, "c", "{order:?}");
        assert_eq!(order[0].1, SelectionReason::Policy);
        assert!(
            names(&order).contains(&"c"),
            "still a last resort: {order:?}"
        );

        let mut inputs = fixture.inputs(None, None);
        inputs.associated_account = Some("c");
        let order = candidate_order(&inputs).expect("order");
        assert_ne!(order[0].0, "c", "{order:?}");

        // Every account limited: the affinity account leads.
        fixture.limited.extend(["a".to_string(), "b".to_string()]);
        let mut inputs = fixture.inputs(None, None);
        inputs.session_affinity = Some("c");
        let order = candidate_order(&inputs).expect("order");
        assert_eq!(
            order[0],
            ("c".to_string(), SelectionReason::SessionAffinity)
        );
    }

    /// The fleet's mix of 2026-11-04 (issue
    /// `2026-11-04-a-launch-with-every-account-at-its-limit-hangs-blank-and-never-says-why`)
    /// on the proxy host: two accounts the limit book or the custodian's view
    /// holds as limited (full), an account at 2 % of its week read hours ago
    /// (stale: unknown) and one with no data. A capture session never ranks a
    /// full account ahead of an unknown one: not when the unknown accounts
    /// are at the per-account cap, not when their access token's recorded
    /// expiry has passed (both hard exclusions of the scored policy), and not
    /// when the full accounts are the less loaded.
    #[test]
    fn a_full_account_never_ranks_ahead_of_a_stale_or_unobserved_one() {
        let mut fixture = Fixture::new(&["full-soon", "full-late", "stale-2pct", "no-data"], 2);
        fixture.limited.extend(["full-soon".to_string(), "full-late".to_string()]);
        let first_two = |fixture: &Fixture| {
            let order = candidate_order(&fixture.inputs(None, None)).expect("order");
            let mut first: Vec<String> = order.iter().take(2).map(|(n, _)| n.clone()).collect();
            first.sort();
            (first, order)
        };
        let unknown = vec!["no-data".to_string(), "stale-2pct".to_string()];

        let (first, order) = first_two(&fixture);
        assert_eq!(first, unknown, "{order:?}");

        // The unknown accounts at the cap, the full ones idle.
        fixture.live.insert("stale-2pct".into(), 3);
        fixture.live.insert("no-data".into(), 2);
        let (first, order) = first_two(&fixture);
        assert_eq!(first, unknown, "at the cap: {order:?}");

        // Their recorded access-token expiry passed (unused for hours).
        fixture.live.clear();
        for account in &mut fixture.accounts {
            if !account.name.starts_with("full-") {
                account.telemetry.expires_at = Some(now() - chrono::Duration::hours(1));
            }
        }
        let (first, order) = first_two(&fixture);
        assert_eq!(first, unknown, "past the recorded expiry: {order:?}");
    }

    #[test]
    fn the_policy_filters_before_everything_and_ranks_preferred_first() {
        let fixture = Fixture::new(&["a", "b", "c"], 2);
        let policy = policy_of(&fixture.accounts, &["b", "c"], &["c"]);
        let mut inputs = fixture.inputs(Some(&policy), Some("b"));
        inputs.session_affinity = Some("a");
        let order = candidate_order(&inputs).expect("order");
        // a is excluded even as the affinity account; the preferred c beats
        // the default b.
        assert_eq!(names(&order), vec!["c", "b"]);

        // A policy permitting none of the agent's accounts fails closed.
        let other = Fixture::new(&["x"], 2);
        let error = candidate_order(&other.inputs(Some(&policy), None)).expect_err("disjoint");
        assert_eq!(error.candidates, vec!["x".to_string()]);
        assert!(error.to_string().starts_with("disjoint-repository-llm-policy"));
    }

    #[test]
    fn a_switch_takes_only_unlimited_alternates_and_inactive_accounts_never_count() {
        let mut fixture = Fixture::new(&["a", "b", "c", "d"], 2);
        fixture.accounts[3].status = AccountStatus::Inactive;
        fixture.limited.insert("b".into());
        fixture.live.insert("c".into(), 5);
        let exclude = vec!["a".to_string()];
        let mut inputs = fixture.inputs(None, None);
        inputs.exclude = &exclude;
        inputs.alternates_only = true;
        inputs.session_affinity = Some("a");
        let order = candidate_order(&inputs).expect("order");
        // a is the current account, b is limited, d inactive: only c, though
        // it is over the cap.
        assert_eq!(names(&order), vec!["c"]);

        // A fresh session may still fall back to the limited b, last.
        let order = candidate_order(&fixture.inputs(None, None)).expect("order");
        assert_eq!(names(&order), vec!["a", "c", "b"]);
        assert!(
            candidate_order(&Fixture::new(&[], 2).inputs(None, None))
                .expect("empty")
                .is_empty()
        );
    }

    #[test]
    fn limit_book_marks_back_off_and_keeps_windows() {
        let book = LimitBook::default();
        book.mark_limited(AgentSoftware::Claude, "a", 2_000);
        book.mark_limited(AgentSoftware::Claude, "a", 1_000);
        assert!(
            book.is_limited(AgentSoftware::Claude, "a", 1_500),
            "never shortened"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", 1_500),
            Some(2_000)
        );
        assert_eq!(book.limited_until(AgentSoftware::Claude, "a", 2_000), None);
        assert!(!book.is_limited(AgentSoftware::Claude, "a", 2_000));
        assert!(!book.is_limited(AgentSoftware::Codex, "a", 1_500));
        assert_eq!(
            book.limited_names(AgentSoftware::Claude, 1_500),
            HashSet::from(["a".to_string()])
        );

        let reset = 1_800_000_000_i64 + 3_600;
        let reset_text = reset.to_string();
        book.observe_headers(
            AgentSoftware::Claude,
            "a",
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.25"),
                ("anthropic-ratelimit-unified-5h-reset", reset_text.as_str()),
                ("content-type", "application/json"),
            ],
            1_800_000_000_000,
        );
        let limits =
            ah_credentials::LimitSnapshotSource::account_limits(&book.snapshots(), &account("a"));
        assert!(limits.rolling_5h.is_some(), "{limits:?}");
    }

    /// Decision Q94: the replay bound grows with the accounts a request has
    /// tried (one attempt each) plus the holds, instead of a fixed count.
    #[test]
    fn the_replay_bound_grows_with_the_accounts_tried() {
        // One account: its first attempt and at most the holds.
        assert_eq!(replay_bound(1), MAX_HOLDS_PER_REQUEST);
        assert_eq!(replay_bound(0), MAX_HOLDS_PER_REQUEST);
        // Nine accounts: eight switches and the holds.
        assert_eq!(replay_bound(9), 8 + MAX_HOLDS_PER_REQUEST);
        assert!(
            replay_bound(40) >= 39,
            "every account of a large fleet is tried"
        );
        assert_eq!(replay_bound(usize::MAX), u32::MAX);
    }

    /// ACS-M2: `[credentials.interventions]` is read; unset keys keep
    /// today's behaviour, and a malformed table restricts everything rather
    /// than nothing.
    #[test]
    fn settings_read_the_intervention_flags_and_fail_closed() {
        let read = |text: &str| {
            SelectionSettings::from_document(&toml::from_str(text).expect("toml")).interventions
        };
        assert_eq!(read(""), InterventionSettings::default());
        assert_eq!(
            read("[credentials.interventions]\ncloaking = \"off\"\n"),
            InterventionSettings::default(),
            "the device's keys change nothing here"
        );
        assert_eq!(
            read(
                "[credentials.interventions]\nsubstitution = \"recorded\"\n\
                 borrowed-logins = false\nanswer-auth = false\n"
            ),
            InterventionSettings {
                substitution_recorded_only: true,
                borrowed_logins: false,
                answer_auth: false,
            }
        );
        assert_eq!(
            read("[credentials.interventions]\nsubstitution = \"unrestricted\"\n"),
            InterventionSettings::default()
        );
        let strict = InterventionSettings::strictest();
        assert_eq!(
            read("[credentials.interventions]\nsubstitution = \"recordd\"\n"),
            strict
        );
        assert_eq!(
            read("[credentials.interventions]\nborowed-logins = false\n"),
            strict
        );
    }

    #[test]
    fn settings_read_the_cap_and_the_threshold() {
        let document: toml::Table = toml::from_str(
            "[credentials.selection]\nmax-concurrent-per-account = 4\n\
             [credentials.switching]\nwait-out-session-limit-up-to = \"2m\"\n\
             [credentials.default-accounts]\nclaude = \"a\"\n",
        )
        .expect("toml");
        let settings = SelectionSettings::from_document(&document);
        assert_eq!(settings.max_concurrent_per_account, 4);
        assert_eq!(settings.wait_out_up_to, Duration::from_secs(120));
        assert_eq!(settings.weights().max_concurrent_per_account, 4);
        assert_eq!(
            settings.health,
            HealthSettings::default(),
            "no health keys: 3m, at least two 401s"
        );
        // Decision Q95: the persistence window and count are configurable.
        let health: toml::Table = toml::from_str(
            "[credentials.switching]\nauth-failure-persists-for = \"5m\"\n\
             auth-failure-min-count = 4\n",
        )
        .expect("toml");
        let health = SelectionSettings::from_document(&health).health;
        assert_eq!(health.window, Duration::from_secs(300));
        assert_eq!(health.min_failures, 4);
        let zero: toml::Table =
            toml::from_str("[credentials.selection]\nmax-concurrent-per-account = 0\n")
                .expect("toml");
        assert_eq!(
            SelectionSettings::from_document(&zero).max_concurrent_per_account,
            1
        );
        assert_eq!(
            SelectionSettings::from_document(&toml::Table::new()),
            SelectionSettings::default()
        );

        // MAS-AREQ10: by the last inference within 3 hours; with none, by
        // the issue time within the 30-minute grace.
        let t = |minutes: i64| now() - chrono::Duration::minutes(minutes);
        let long_ago = t(10 * 60);
        let counts = live_counts(
            [
                ("a", Some(t(1)), long_ago),
                ("a", Some(t(179)), long_ago),
                ("a", Some(t(180)), long_ago),
                ("a", Some(t(181)), t(1)),
                ("b", None, t(29)),
                ("b", None, t(30)),
            ],
            now(),
        );
        assert_eq!(counts.get("a"), Some(&2));
        assert_eq!(counts.get("b"), Some(&1));
    }

    fn ranked(name: &str, reason: SelectionReason) -> RankedAccount {
        RankedAccount {
            name: name.to_string(),
            reason,
            decided_by: None,
            reset_ordering_decided: true,
            weekly_expiry: None,
            admission: None,
        }
    }

    fn ranked_names(order: &[RankedAccount]) -> Vec<&str> {
        order.iter().map(|ranked| ranked.name.as_str()).collect()
    }

    /// ASTR-AREQ1: the strategies order only the scored accounts (the places
    /// the scored selection gave them), and ties keep the scored order.
    #[test]
    fn strategies_reorder_only_the_scored_accounts() {
        use ah_domain_types::AccountStrategy;
        // A hint account first, three scored accounts, a load-fallback account.
        let scored = vec![
            ranked("hinted", SelectionReason::SessionAffinity),
            ranked("a", SelectionReason::Policy),
            ranked("b", SelectionReason::Policy),
            ranked("c", SelectionReason::Policy),
            ranked("busy", SelectionReason::LoadFallback),
        ];
        // Remaining shares worked out by hand: a 0.25, b 0.75, c unknown.
        let headroom = |name: &str| match name {
            "a" => Some(0.25),
            "b" => Some(0.75),
            _ => None,
        };
        let t = |minutes: i64| now() - chrono::Duration::minutes(minutes);
        // a used 5 minutes ago, b 50 minutes ago, c never.
        let last_used: HashMap<String, DateTime<Utc>> =
            [("a".to_string(), t(5)), ("b".to_string(), t(50))].into_iter().collect();
        let readings = StrategyReadings {
            headroom: &headroom,
            last_used: &last_used,
        };

        let balanced = order_by_strategy(scored.clone(), AccountStrategy::Balanced, &readings);
        assert_eq!(ranked_names(&balanced), ["hinted", "a", "b", "c", "busy"]);
        assert!(balanced.iter().all(|ranked| ranked.reset_ordering_decided));

        // Most headroom first: b (0.75), a (0.25), then c (no reading).
        let highest = order_by_strategy(scored.clone(), AccountStrategy::HighestLimit, &readings);
        assert_eq!(ranked_names(&highest), ["hinted", "b", "a", "c", "busy"]);
        // Least recently used first: c (never), b (50 min), a (5 min).
        let round_robin = order_by_strategy(scored.clone(), AccountStrategy::RoundRobin, &readings);
        assert_eq!(
            ranked_names(&round_robin),
            ["hinted", "c", "b", "a", "busy"]
        );
        // The reordered accounts are no longer decided by the reset ordering;
        // the ones in their own places keep what the scored selection said.
        assert!(highest[1..4].iter().all(|ranked| !ranked.reset_ordering_decided));
        assert!(highest[0].reset_ordering_decided && highest[4].reset_ordering_decided);

        // Ties keep the scored order: equal headroom, the scored order stands.
        let flat = |_: &str| Some(0.5);
        let tied = StrategyReadings {
            headroom: &flat,
            last_used: &last_used,
        };
        let highest = order_by_strategy(scored, AccountStrategy::HighestLimit, &tied);
        assert_eq!(ranked_names(&highest), ["hinted", "a", "b", "c", "busy"]);
    }

    /// The binding window of an account is the one with the smaller share
    /// left, and an absent 5-hour limit leaves the 5-hour reading out.
    #[test]
    fn headroom_is_the_smaller_remaining_share_of_the_two_windows() {
        let window = |used: u8| -> ah_credentials::RateLimitInfo {
            serde_json::from_value(serde_json::json!({ "usage-percent": used }))
                .expect("a window that reports only a usage percentage")
        };
        let limits = ah_credentials::AccountLimits {
            rolling_5h: Some(window(40)),
            weekly: Some(window(70)),
            ..Default::default()
        };
        // 60 % left of the 5-hour window, 30 % of the weekly: 0.3.
        let headroom = binding_headroom(&limits).expect("a reading");
        assert!((headroom - 0.3).abs() < 1e-9, "{headroom}");
        let absent = ah_credentials::AccountLimits {
            five_hour_limit: ah_account_limits::FiveHourLimitState::Absent,
            ..limits.clone()
        };
        let headroom = binding_headroom(&absent).expect("the weekly reading");
        assert!((headroom - 0.3).abs() < 1e-9);
        let only_five_hour = ah_credentials::AccountLimits {
            weekly: None,
            ..limits
        };
        let headroom = binding_headroom(&only_five_hour).expect("the 5-hour reading");
        assert!((headroom - 0.6).abs() < 1e-9);
        assert_eq!(
            binding_headroom(&ah_credentials::AccountLimits::default()),
            None
        );
    }

    #[test]
    fn limit_book_early_lift_clears_stale_window_holds() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let reset_5h_s = t0 / 1000 + 5 * 3600;
        let reset_7d_s = t0 / 1000 + 3 * 86_400;
        let reset_5h_str = reset_5h_s.to_string();
        let reset_7d_str = reset_7d_s.to_string();

        book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 429,
                is_inference: true,
                started_at: ObservationTime::from_ms(t0),
                observed_at: ObservationTime::from_ms(t0),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    reset_5h_str.as_str(),
                ),
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    reset_7d_str.as_str(),
                ),
            ],
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "alpha", t0),
            Some(reset_7d_s * 1000)
        );
        assert!(book.limited_names(AgentSoftware::Claude, t0).contains("alpha"));
        assert!(
            book.observed(t0)
                .limited
                .contains(&("claude:alpha".to_string(), reset_7d_s * 1000))
        );

        // Early recovery: 200 OK with allowed headers clears the hold before reset.
        let t1 = t0 + 1_000;
        book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t1),
                observed_at: ObservationTime::from_ms(t1),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.10"),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    reset_5h_str.as_str(),
                ),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-utilization", "0.54"),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    reset_7d_str.as_str(),
                ),
            ],
        );
        assert_eq!(book.limited_until(AgentSoftware::Claude, "alpha", t1), None);
        assert!(!book.is_limited(AgentSoftware::Claude, "alpha", t1));
        assert!(!book.limited_names(AgentSoftware::Claude, t1).contains("alpha"));
        assert!(book.observed(t1).limited.is_empty());
    }

    #[test]
    fn limit_book_multi_window_partial_recovery_both_ways() {
        let t0 = 1_800_000_000_000_i64;
        let reset_5h_s = t0 / 1000 + 5 * 3600;
        let reset_7d_s = t0 / 1000 + 3 * 86_400;
        let reset_5h_str = reset_5h_s.to_string();
        let reset_7d_str = reset_7d_s.to_string();

        // Way 1: 5h recovers while 7d stays limited -> must NOT over-clear.
        let book = LimitBook::default();
        book.mark_window_limited(
            AgentSoftware::Claude,
            "a",
            WindowKind::Rolling5h,
            reset_5h_s * 1000,
            ObservationTime::from_ms(t0),
        );
        book.mark_window_limited(
            AgentSoftware::Claude,
            "a",
            WindowKind::Weekly,
            reset_7d_s * 1000,
            ObservationTime::from_ms(t0),
        );
        book.observe_headers(
            AgentSoftware::Claude,
            "a",
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-7d-reset",
                    reset_7d_str.as_str(),
                ),
            ],
            t0 + 1_000,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0 + 1_000),
            Some(reset_7d_s * 1000),
            "5h recovery must not clear a still-limited weekly window"
        );
        // Also when 7d is omitted entirely from the 5h-only headers:
        book.observe_headers(
            AgentSoftware::Claude,
            "a",
            [("anthropic-ratelimit-unified-5h-status", "allowed")],
            t0 + 2_000,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0 + 2_000),
            Some(reset_7d_s * 1000),
            "omitting weekly headers must leave weekly hold intact"
        );

        // Way 2: 7d recovers while 5h stays limited -> MUST shorten to 5h reset.
        let book2 = LimitBook::default();
        book2.mark_window_limited(
            AgentSoftware::Claude,
            "b",
            WindowKind::Rolling5h,
            reset_5h_s * 1000,
            ObservationTime::from_ms(t0),
        );
        book2.mark_window_limited(
            AgentSoftware::Claude,
            "b",
            WindowKind::Weekly,
            reset_7d_s * 1000,
            ObservationTime::from_ms(t0),
        );
        book2.observe_headers(
            AgentSoftware::Claude,
            "b",
            [
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    reset_5h_str.as_str(),
                ),
            ],
            t0 + 1_000,
        );
        assert_eq!(
            book2.limited_until(AgentSoftware::Claude, "b", t0 + 1_000),
            Some(reset_5h_s * 1000),
            "lifting the longer weekly window shortens limited_until to the 5h reset"
        );
    }

    #[test]
    fn limit_book_same_episode_monotonicity_across_distinct_windows() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let reset_5h_ms = t0 + 5 * 3600 * 1000;
        let reset_7d_ms = t0 + 3 * 86_400 * 1000;

        // First 429 holds weekly until +3d; second 429 holds 5h until +5h with
        // no clearing reading for weekly: weekly hold must stand.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "a",
            WindowKind::Weekly,
            reset_7d_ms,
            ObservationTime::from_ms(t0),
        );
        book.mark_window_limited(
            AgentSoftware::Claude,
            "a",
            WindowKind::Rolling5h,
            reset_5h_ms,
            ObservationTime::from_ms(t0 + 500),
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0 + 500),
            Some(reset_7d_ms),
            "distinct-window 429 must keep the longer weekly hold"
        );
    }

    #[test]
    fn limit_book_same_window_reset_shortened_by_newer_observation() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let far_s = t0 / 1000 + 3 * 86_400;
        let closer_s = t0 / 1000 + 86_400;
        let past_s = t0 / 1000 - 1;

        book.mark_window_limited(
            AgentSoftware::Claude,
            "a",
            WindowKind::Weekly,
            far_s * 1000,
            ObservationTime::from_ms(t0),
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0),
            Some(far_s * 1000)
        );

        // Newer limited observation of the same window with an earlier reset
        // supersedes the older reset timestamp.
        let closer_str = closer_s.to_string();
        book.observe_headers(
            AgentSoftware::Claude,
            "a",
            [
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                ("anthropic-ratelimit-unified-7d-reset", closer_str.as_str()),
            ],
            t0 + 1_000,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0 + 1_000),
            Some(closer_s * 1000)
        );

        // Newer limited observation whose reset has already passed clears it.
        let past_str = past_s.to_string();
        book.observe_headers(
            AgentSoftware::Claude,
            "a",
            [
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                ("anthropic-ratelimit-unified-7d-reset", past_str.as_str()),
            ],
            t0 + 2_000,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0 + 2_000),
            None
        );
    }

    #[test]
    fn limit_book_ignores_overage_rejected_and_model_scoped_windows() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let reset_7d_s = t0 / 1000 + 3 * 86_400;
        let reset_30d_s = t0 / 1000 + 30 * 86_400;
        let reset_7d_str = reset_7d_s.to_string();
        let reset_30d_str = reset_30d_s.to_string();

        // Fresh account seeing overage=rejected + model-scoped 7d_opus=rejected
        // must never be held account-wide.
        book.observe_headers(
            AgentSoftware::Claude,
            "fresh",
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-overage-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-overage-reset",
                    reset_30d_str.as_str(),
                ),
                ("anthropic-ratelimit-unified-7d_opus-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-7d_opus-reset",
                    reset_7d_str.as_str(),
                ),
            ],
            t0,
        );
        assert_eq!(book.limited_until(AgentSoftware::Claude, "fresh", t0), None);

        // Held account receiving allowed 5h/7d alongside overage=rejected and
        // 7d_opus=rejected must clear completely.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "held",
            WindowKind::Weekly,
            reset_7d_s * 1000,
            ObservationTime::from_ms(t0),
        );
        book.observe_headers(
            AgentSoftware::Claude,
            "held",
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-overage-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-overage-reset",
                    reset_30d_str.as_str(),
                ),
                ("anthropic-ratelimit-unified-7d_opus-status", "rejected"),
                (
                    "anthropic-ratelimit-unified-7d_opus-reset",
                    reset_7d_str.as_str(),
                ),
            ],
            t0 + 1_000,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "held", t0 + 1_000),
            None
        );
    }

    #[test]
    fn limit_book_headerless_non_inference_vs_inference_200_windowless_hold() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let backoff_until = t0 + 300_000;
        let weekly_until = t0 + 3 * 86_400 * 1000;

        // Windowless hold (LimitWithoutReset / body-only reset) + separate weekly hold.
        book.mark_windowless_limited(
            AgentSoftware::Claude,
            "windowless",
            backoff_until,
            ObservationTime::from_ms(t0),
        );
        book.mark_window_limited(
            AgentSoftware::Claude,
            "windowed",
            WindowKind::Weekly,
            weekly_until,
            ObservationTime::from_ms(t0),
        );

        // Headerless 200 OK on a non-inference endpoint (e.g. /api/event_logging/v2/batch
        // or /api/oauth/profile) MUST NOT clear either hold.
        for name in ["windowless", "windowed"] {
            book.observe_response(
                AgentSoftware::Claude,
                name,
                ResponseObservationContext {
                    status: 200,
                    is_inference: false,
                    started_at: ObservationTime::from_ms(t0 + 1_000),
                    observed_at: ObservationTime::from_ms(t0 + 1_000),
                },
                std::iter::empty::<(&str, &str)>(),
            );
        }
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "windowless", t0 + 1_000),
            Some(backoff_until),
            "headerless non-inference 200 must not clear windowless hold"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "windowed", t0 + 1_000),
            Some(weekly_until),
            "headerless non-inference 200 must not clear windowed hold"
        );

        // Headerless 200 OK on an inference endpoint clears the windowless hold
        // (started strictly after the hold), while leaving a windowed hold alone.
        for name in ["windowless", "windowed"] {
            book.observe_response(
                AgentSoftware::Claude,
                name,
                ResponseObservationContext {
                    status: 200,
                    is_inference: true,
                    started_at: ObservationTime::from_ms(t0 + 2_000),
                    observed_at: ObservationTime::from_ms(t0 + 2_000),
                },
                std::iter::empty::<(&str, &str)>(),
            );
        }
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "windowless", t0 + 2_000),
            None,
            "headerless inference 200 must clear windowless hold"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "windowed", t0 + 2_000),
            Some(weekly_until),
            "headerless inference 200 without headers leaves windowed hold intact"
        );
    }

    #[test]
    fn limit_book_out_of_order_slow_200_does_not_clear_newer_429_hold() {
        let book = LimitBook::default();
        let t_start_slow = 1_800_000_000_000_i64;
        let t_429 = t_start_slow + 50;
        let t_finish_slow = t_start_slow + 200;
        let reset_s = t_429 / 1000 + 3600;
        let reset_str = reset_s.to_string();

        // Fast 429 records both a windowed hold and a windowless hold at t_429.
        book.observe_response(
            AgentSoftware::Claude,
            "a",
            ResponseObservationContext {
                status: 429,
                is_inference: true,
                started_at: ObservationTime::from_ms(t_429 - 10),
                observed_at: ObservationTime::from_ms(t_429),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        book.mark_windowless_limited(
            AgentSoftware::Claude,
            "b",
            t_429 + 300_000,
            ObservationTime::from_ms(t_429),
        );

        // Slow 200 OK started BEFORE t_429 finishes afterward: must NOT clear
        // either hold and must NOT overwrite `windows` with stale allowed data.
        book.observe_response(
            AgentSoftware::Claude,
            "a",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t_start_slow),
                observed_at: ObservationTime::from_ms(t_finish_slow),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.10"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        book.observe_response(
            AgentSoftware::Claude,
            "b",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t_start_slow),
                observed_at: ObservationTime::from_ms(t_finish_slow),
            },
            std::iter::empty::<(&str, &str)>(),
        );

        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t_finish_slow),
            Some(reset_s * 1000),
            "slow 200 started before 429 must not clear windowed hold"
        );
        assert_eq!(
            book.window_reading("claude:a", "rolling_5h", "", t_finish_slow),
            Some((t_429, true)),
            "slow 200 started before 429 must not overwrite newer window reading"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "b", t_finish_slow),
            Some(t_429 + 300_000),
            "slow inference 200 started before 429 must not clear windowless hold"
        );
    }

    #[test]
    fn limit_book_refused_401_403_guard_and_health_isolation() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let reset_ms = t0 + 3_600_000;

        book.mark_window_limited(
            AgentSoftware::Claude,
            "a",
            WindowKind::Rolling5h,
            reset_ms,
            ObservationTime::from_ms(t0),
        );
        book.mark_windowless_limited(
            AgentSoftware::Claude,
            "a",
            t0 + 300_000,
            ObservationTime::from_ms(t0),
        );

        // 401 and 403 carrying allowed headers MUST NOT clear any holds.
        for status in [401_u16, 403_u16] {
            let obs = book.observe_response(
                AgentSoftware::Claude,
                "a",
                ResponseObservationContext {
                    status,
                    is_inference: true,
                    started_at: ObservationTime::from_ms(t0 + 1_000),
                    observed_at: ObservationTime::from_ms(t0 + 1_000),
                },
                [("anthropic-ratelimit-unified-5h-status", "allowed")],
            );
            assert!(
                obs.is_empty(),
                "refused {status} must produce no window observations"
            );
            assert_eq!(
                book.limited_until(AgentSoftware::Claude, "a", t0 + 1_000),
                Some(reset_ms),
                "refused {status} must not clear holds"
            );
        }

        // Unhealthy account (Q95 / organization refusal) stays unhealthy even
        // when its quota limit holds are cleared by a later 200 OK.
        book.health().record_organization_refusal(
            AgentSoftware::Claude,
            "a",
            &HealthSettings::default(),
        );
        assert!(book.is_unhealthy(AgentSoftware::Claude, "a"));
        book.observe_response(
            AgentSoftware::Claude,
            "a",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t0 + 2_000),
                observed_at: ObservationTime::from_ms(t0 + 2_000),
            },
            [("anthropic-ratelimit-unified-5h-status", "allowed")],
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "a", t0 + 2_000),
            None,
            "quota hold cleared"
        );
        assert!(
            book.is_unhealthy(AgentSoftware::Claude, "a"),
            "Q95 unhealthy mark remains independent of quota-limit clearing"
        );
    }

    #[test]
    fn limit_book_agent_namespace_isolation_and_exact_timestamp_boundary() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let reset_ms = t0 + 3_600_000;

        book.mark_window_limited(
            AgentSoftware::Claude,
            "shared",
            WindowKind::Rolling5h,
            reset_ms,
            ObservationTime::from_ms(t0),
        );
        book.mark_window_limited(
            AgentSoftware::Codex,
            "shared",
            WindowKind::Rolling5h,
            reset_ms,
            ObservationTime::from_ms(t0),
        );

        // Exact timestamp boundary: started_at == recorded_at MUST NOT clear.
        book.observe_headers(
            AgentSoftware::Claude,
            "shared",
            [("anthropic-ratelimit-unified-5h-status", "allowed")],
            t0,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "shared", t0),
            Some(reset_ms),
            "observation at exact recorded_at timestamp must not clear hold"
        );

        // Strictly newer (+1 ms) clears claude:shared, leaving codex:shared held.
        book.observe_headers(
            AgentSoftware::Claude,
            "shared",
            [("anthropic-ratelimit-unified-5h-status", "allowed")],
            t0 + 1,
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "shared", t0 + 1),
            None,
            "strictly newer observation (+1 ms) clears hold"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Codex, "shared", t0 + 1),
            Some(reset_ms),
            "clearing claude:shared must not affect codex:shared"
        );
        // Expiration boundary: until_ms - 1 holds, until_ms releases.
        assert_eq!(
            book.limited_until(AgentSoftware::Codex, "shared", reset_ms - 1),
            Some(reset_ms)
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Codex, "shared", reset_ms),
            None
        );
    }

    #[test]
    fn limit_book_overlapping_concurrent_requests_do_not_drop_later_429() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let t1 = t0 + 2_000;
        let t2 = t0 + 10_000;
        let t3 = t0 + 11_000;
        let reset_s = t3 / 1000 + 3600;
        let reset_str = reset_s.to_string();

        // Req 1 (200 OK): started at t0, finished at t2.
        let obs1 = book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t0),
                observed_at: ObservationTime::from_ms(t2),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.98"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        assert_eq!(obs1.len(), 1);
        assert_eq!(book.limited_until(AgentSoftware::Claude, "alpha", t2), None);

        // Req 2 (429): started at t1 (after t0, before t2), finished at t3 (after t2).
        // Normal overlapping concurrent request: MUST update windows, holds,
        // and return non-empty observations for server reporting.
        let obs2 = book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 429,
                is_inference: true,
                started_at: ObservationTime::from_ms(t1),
                observed_at: ObservationTime::from_ms(t3),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-utilization", "1.0"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        assert_eq!(
            obs2.len(),
            1,
            "overlapping concurrent 429 must be returned for server reporting"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "alpha", t3),
            Some(reset_s * 1000),
            "overlapping concurrent 429 must establish hold"
        );
        assert_eq!(
            book.window_reading("claude:alpha", "rolling_5h", "", t3),
            Some((t3, true)),
            "overlapping concurrent 429 must update windows"
        );

        // Req 3 (overlapping slow 200 OK started at t1+500 <= t3, finished at t3+5000):
        // must NOT clobber the active 429 hold or overwrite `windows` with allowed.
        let obs3 = book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t1 + 500),
                observed_at: ObservationTime::from_ms(t3 + 5_000),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.90"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        assert!(
            obs3.is_empty(),
            "overlapping 200 started before 429 was recorded must not clobber windows"
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "alpha", t3 + 5_000),
            Some(reset_s * 1000)
        );
        assert_eq!(
            book.window_reading("claude:alpha", "rolling_5h", "", t3 + 5_000),
            Some((t3, true))
        );
    }

    #[test]
    fn limit_book_late_429_does_not_resurrect_hold_cleared_by_newer_200() {
        let book = LimitBook::default();
        let t0 = 1_800_000_000_000_i64;
        let t1 = t0 + 10;
        let t2 = t0 + 20;
        let t3 = t0 + 30;
        let reset_s = t0 / 1000 + 3600;
        let reset_str = reset_s.to_string();

        // Scenario 1: interleaved recovery during buffer_fault_body on a windowed 429.
        // 429 headers arrive at t1 (started at t0).
        book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 429,
                is_inference: true,
                started_at: ObservationTime::from_ms(t0),
                observed_at: ObservationTime::from_ms(t1),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "alpha", t1),
            Some(reset_s * 1000)
        );

        // Fresh recovery 200 OK starts at t2 (> t1), completes at t3, clearing the hold.
        book.observe_response(
            AgentSoftware::Claude,
            "alpha",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t2),
                observed_at: ObservationTime::from_ms(t3),
            },
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
        );
        assert_eq!(book.limited_until(AgentSoftware::Claude, "alpha", t3), None);

        // Now decide_replay finishes buffering the old 429 body and calls
        // mark_time_bounded_limit with the original (started_at = t0, recorded_at = t1):
        // it MUST NOT resurrect the already-cleared hold!
        let reset = ah_credentials::LimitReset {
            reset_at_ms: (reset_s * 1000) as u64,
            exhausted: vec![ah_credentials::ExhaustedWindow {
                window: ah_credentials::LimitWindow::FiveHour,
                reset_at_ms: (reset_s * 1000) as u64,
            }],
            source: ah_credentials::ResetSource::WindowHeaders,
        };
        book.mark_time_bounded_limit(
            AgentSoftware::Claude,
            "alpha",
            &reset,
            [
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", reset_str.as_str()),
            ],
            ObservationTime::from_ms(t0),
            ObservationTime::from_ms(t1),
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "alpha", t3),
            None,
            "late decide_replay for an older 429 must not resurrect a cleared windowed hold"
        );

        // Scenario 2: slow windowless 429 started at t0 completes after a newer
        // inference 200 OK started at t2 succeeded -> must NOT create a windowless hold.
        book.observe_response(
            AgentSoftware::Claude,
            "beta",
            ResponseObservationContext {
                status: 200,
                is_inference: true,
                started_at: ObservationTime::from_ms(t2),
                observed_at: ObservationTime::from_ms(t3),
            },
            std::iter::empty::<(&str, &str)>(),
        );
        book.mark_windowless_limited_for_request(
            AgentSoftware::Claude,
            "beta",
            t3 + 300_000,
            ObservationTime::from_ms(t0),
            ObservationTime::from_ms(t3 + 5),
        );
        assert_eq!(
            book.limited_until(AgentSoftware::Claude, "beta", t3 + 5),
            None,
            "late windowless 429 started before a newer inference 200 must not resurrect a hold"
        );
    }
}
