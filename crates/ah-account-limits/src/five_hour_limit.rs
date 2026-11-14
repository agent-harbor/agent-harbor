// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Accounts with no 5-hour limit (`specs/Account-Limits-Dashboard.md` §
//! "Accounts with no 5-hour limit (AL48, operator 2026-11-03)"; milestone
//! AL48).
//!
//! Anthropic announced on 2026-10-30 (relayed by the operator; unverified
//! live) that a **verified** Ultra account (formerly Max 20x) has no 5-hour
//! limit, while an unverified Ultra and every Max (formerly Max 5x) and Pro
//! account keep theirs. So an account's 5-hour limit can be **absent**, which
//! is not 0 %, not 100 %, and not an unknown or stale reading.
//!
//! The evidence is stored as a **marker row** of `account_limit_windows`
//! (kind `other`, scope [`FIVE_HOUR_LIMIT_API_SCOPE`] or
//! [`FIVE_HOUR_LIMIT_PAGE_SCOPE`], `label` the verdict), so it merges,
//! synchronizes and keeps history like any window without a migration. The
//! state is derived when the rows are read ([`five_hour_limit_state`]) and is
//! never stored. The derivation is conservative: a reading without a 5-hour
//! window changes nothing, signals that disagree read as unknown, and any
//! 5-hour reading newer than an absent verdict flips the state back to
//! present. Absent is never the default.
//!
//! The plan tier the announcement renames (Pro, Max, Ultra) is read from the
//! stored plan string by [`ClaudePlanTier::of`].

use serde::{Deserialize, Serialize};

use crate::headers::{HeaderFamily, ObservedAccount};
use crate::model::{
    LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation, WindowStatus,
    WindowValues,
};

/// The scope prefix of every 5-hour-limit marker row.
pub const FIVE_HOUR_LIMIT_SCOPE_PREFIX: &str = "five_hour_limit/";

/// The marker of signal (a), the usage API body (`/api/oauth/usage` and
/// claude.ai's in-page `/api/organizations/{org}/usage`).
pub const FIVE_HOUR_LIMIT_API_SCOPE: &str = "five_hour_limit/api";

/// The marker of signal (b), the claude.ai Settings > Usage page's DOM
/// meters (the "Current session" bar).
pub const FIVE_HOUR_LIMIT_PAGE_SCOPE: &str = "five_hour_limit/page";

/// Whether a window row of `kind` and `scope` is a 5-hour-limit marker: no
/// surface renders it as a window and no limit rule reads it.
pub fn is_five_hour_limit_marker(kind: WindowKind, scope: &str) -> bool {
    kind == WindowKind::Other && scope.starts_with(FIVE_HOUR_LIMIT_SCOPE_PREFIX)
}

/// [`is_five_hour_limit_marker`] for a kind spelled as stored (`"other"`).
pub fn is_five_hour_limit_marker_str(kind: &str, scope: &str) -> bool {
    kind == WindowKind::Other.as_str() && scope.starts_with(FIVE_HOUR_LIMIT_SCOPE_PREFIX)
}

/// What one reading says about the account's 5-hour limit (a marker row's
/// `label`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiveHourVerdict {
    /// The reading shows a 5-hour limit.
    Present,
    /// The reading shows the account's limits, and no 5-hour limit among them.
    Absent,
}

impl FiveHourVerdict {
    /// The stored spelling (`present`, `absent`).
    pub fn as_str(self) -> &'static str {
        match self {
            FiveHourVerdict::Present => "present",
            FiveHourVerdict::Absent => "absent",
        }
    }

    /// The verdict a stored `label` names; `None` for any other text (a
    /// marker of a later version, or a damaged row), which is no evidence.
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "present" => Some(FiveHourVerdict::Present),
            "absent" => Some(FiveHourVerdict::Absent),
            _ => None,
        }
    }
}

/// Which signal a marker carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiveHourSignal {
    /// (a) The usage API body. Preferred: it is the provider's own data.
    UsageApi,
    /// (b) The Settings > Usage page's "Current session" bar.
    UsagePage,
}

impl FiveHourSignal {
    /// The served spelling (`usage_api`, `usage_page`).
    pub fn as_str(self) -> &'static str {
        match self {
            FiveHourSignal::UsageApi => "usage_api",
            FiveHourSignal::UsagePage => "usage_page",
        }
    }

    /// The marker row's scope.
    pub fn scope(self) -> &'static str {
        match self {
            FiveHourSignal::UsageApi => FIVE_HOUR_LIMIT_API_SCOPE,
            FiveHourSignal::UsagePage => FIVE_HOUR_LIMIT_PAGE_SCOPE,
        }
    }

    /// The signal a marker scope names; `None` for any other scope.
    pub fn of_scope(scope: &str) -> Option<Self> {
        match scope {
            FIVE_HOUR_LIMIT_API_SCOPE => Some(FiveHourSignal::UsageApi),
            FIVE_HOUR_LIMIT_PAGE_SCOPE => Some(FiveHourSignal::UsagePage),
            _ => None,
        }
    }
}

/// The marker row of `verdict` from `signal`, as a [`WindowObservation`] of
/// `account` read by `device_id` at `observed_at_ms` from `source`
/// (`source_detail` the reading's endpoint or page). Kind `other`, status
/// `ok`, no value: the verdict is the `label`.
pub fn five_hour_marker_observation(
    account: &ObservedAccount,
    signal: FiveHourSignal,
    verdict: FiveHourVerdict,
    source: LimitSource,
    source_detail: Option<String>,
    device_id: &str,
    observed_at_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account.account_id.clone(),
            agent: account.agent.clone(),
            limit_provider: account.limit_provider,
            window_kind: WindowKind::Other,
            scope: signal.scope().to_string(),
            label: Some(verdict.as_str().to_string()),
            used_percent: None,
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: None,
            window_seconds: None,
            observed_at_ms,
            source,
            source_detail,
            device_id: device_id.to_string(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// One stored marker as the derivation reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FiveHourMarker {
    /// The verdict.
    pub verdict: FiveHourVerdict,
    /// When the reading that carried it was observed (skew-corrected).
    pub observed_at_ms: i64,
}

impl FiveHourMarker {
    /// The marker a stored row of `kind`, `scope` and `label` is, with its
    /// signal; `None` for a row that is not a marker or names no verdict.
    pub fn of_row(
        kind: WindowKind,
        scope: &str,
        label: Option<&str>,
        observed_at_ms: i64,
    ) -> Option<(FiveHourSignal, FiveHourMarker)> {
        if kind != WindowKind::Other {
            return None;
        }
        let signal = FiveHourSignal::of_scope(scope)?;
        let verdict = FiveHourVerdict::parse(label?)?;
        Some((
            signal,
            FiveHourMarker {
                verdict,
                observed_at_ms,
            },
        ))
    }
}

/// An account's 5-hour limit as served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiveHourLimitState {
    /// A 5-hour limit is enforced (or a 5-hour window is read with no marker
    /// against it): the window is read as before AL48.
    Present,
    /// No 5-hour limit: the weekly window is the sole binding, and the
    /// account-wide `rolling_5h` row is superseded.
    Absent,
    /// No evidence either way, or signals that disagree: read as before AL48.
    Unknown,
}

impl FiveHourLimitState {
    /// The served spelling (`present`, `absent`, `unknown`).
    pub fn as_str(self) -> &'static str {
        match self {
            FiveHourLimitState::Present => "present",
            FiveHourLimitState::Absent => "absent",
            FiveHourLimitState::Unknown => "unknown",
        }
    }

    /// The state a served spelling names; any other text (a later
    /// version's) reads as [`FiveHourLimitState::Unknown`], which is the
    /// behavior before AL48.
    pub fn parse(text: &str) -> Self {
        match text {
            "present" => FiveHourLimitState::Present,
            "absent" => FiveHourLimitState::Absent,
            _ => FiveHourLimitState::Unknown,
        }
    }
}

/// Why the state is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiveHourUnknownReason {
    /// No marker and no 5-hour window.
    NoEvidence,
    /// A newer page marker says absent and the usage API said present.
    SignalsDisagree,
}

impl FiveHourUnknownReason {
    /// The served spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            FiveHourUnknownReason::NoEvidence => "no_evidence",
            FiveHourUnknownReason::SignalsDisagree => "signals_disagree",
        }
    }
}

/// Which evidence decided the state: one of the markers, or the account's
/// 5-hour window (a reading newer than an absent verdict, or a window with no
/// marker at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FiveHourEvidence {
    /// A marker of this signal.
    Marker(FiveHourSignal),
    /// The account-wide `rolling_5h` window.
    Window,
}

/// The derived 5-hour limit of an account ([`five_hour_limit_state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FiveHourLimit {
    /// The state.
    pub state: FiveHourLimitState,
    /// Why, when the state is unknown.
    pub reason: Option<FiveHourUnknownReason>,
    /// The evidence that decided it; `None` when nothing did.
    pub decided_by: Option<FiveHourEvidence>,
}

impl FiveHourLimit {
    /// Whether the account-wide `rolling_5h` row is superseded: read nowhere.
    pub fn is_absent(&self) -> bool {
        self.state == FiveHourLimitState::Absent
    }
}

/// Whether a reading of `source` with `source_detail` was read from a
/// response's rate-limit headers: the proxy's passive reading and the quota
/// probe (`proxy_header`), or `ah credentials verify`'s probe, which records
/// its header windows as `provider_api` with the header family as
/// `source_detail` (`ah_credentials::account_limits::probe_observations`).
pub fn is_header_reading(source: LimitSource, source_detail: Option<&str>) -> bool {
    source == LimitSource::ProxyHeader
        || source_detail
            .is_some_and(|detail| HeaderFamily::ALL.iter().any(|family| family.as_str() == detail))
}

/// The account's account-wide `rolling_5h` row as [`five_hour_limit_state`]
/// reads it: when it was observed, and how much it can say against an
/// `absent` verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FiveHourReading {
    /// When the reading was observed (skew-corrected).
    pub observed_at_ms: i64,
    /// Read from response headers ([`is_header_reading`]): the
    /// `anthropic-ratelimit-unified-5h-*` family.
    pub from_headers: bool,
    /// The reading's status is `limited`: the provider refused requests on
    /// the 5-hour window.
    pub limited: bool,
}

impl FiveHourReading {
    /// The reading a stored `rolling_5h` row is.
    pub fn of_values(values: &WindowValues) -> Self {
        Self {
            observed_at_ms: values.observed_at_ms,
            from_headers: is_header_reading(values.source, values.source_detail.as_deref()),
            limited: values.status == WindowStatus::Limited,
        }
    }

    /// Whether this reading, observed after a deciding `absent` marker,
    /// flips the state back to present (spec § "Accounts with no 5-hour
    /// limit", step 3, and Open Question 25): any reading but a header one,
    /// and a header one only when it says the window is limited. Whether the
    /// unified 5-hour headers keep coming on a verified account's responses
    /// is not known; if they do, they would flip an `absent` back on every
    /// response through the proxy, so a header reading, a weaker source than
    /// the usage API or the page, cannot do it alone. A refusal on the
    /// 5-hour window is the exception: a limit that refuses requests exists.
    pub fn can_flip_absent(&self) -> bool {
        !self.from_headers || self.limited
    }
}

/// An account's 5-hour limit from its latest `api` and `page` markers and its
/// account-wide `rolling_5h` row ([`FiveHourReading`]) (spec § "Accounts
/// with no 5-hour limit", "The served state, its precedence and its flips"):
///
/// 1. the deciding marker: the `api` one, unless the `page` one is strictly
///    newer; a newer `page` marker that agrees decides, one that says
///    present decides (the bar reappeared), one that says absent against a
///    present `api` one is a disagreement;
/// 2. a disagreement is `unknown` (`signals_disagree`), never absent;
/// 3. a deciding absent holds only while no 5-hour window was observed after
///    it that can flip it ([`FiveHourReading::can_flip_absent`]: not a
///    header reading, unless that says the window is limited); a later one
///    flips the state back to present;
/// 4. only that flips it to absent: a reading with no 5-hour window writes no
///    marker and changes nothing;
/// 5. with no marker, present when a 5-hour window exists (from any source),
///    else unknown.
pub fn five_hour_limit_state(
    api: Option<FiveHourMarker>,
    page: Option<FiveHourMarker>,
    five_hour_window: Option<FiveHourReading>,
) -> FiveHourLimit {
    let deciding = match (api, page) {
        (None, None) => None,
        (Some(api), None) => Some((FiveHourSignal::UsageApi, api)),
        (None, Some(page)) => Some((FiveHourSignal::UsagePage, page)),
        (Some(api), Some(page)) => {
            if page.observed_at_ms <= api.observed_at_ms {
                // The usage API is preferred: it is the provider's own data.
                Some((FiveHourSignal::UsageApi, api))
            } else if page.verdict == api.verdict || page.verdict == FiveHourVerdict::Present {
                // A newer page that agrees, or whose bar reappeared after
                // the API said absent.
                Some((FiveHourSignal::UsagePage, page))
            } else {
                // A newer page without the bar against an API that showed
                // the limit: never read as absent.
                return FiveHourLimit {
                    state: FiveHourLimitState::Unknown,
                    reason: Some(FiveHourUnknownReason::SignalsDisagree),
                    decided_by: None,
                };
            }
        }
    };
    let present_by_window = || FiveHourLimit {
        state: FiveHourLimitState::Present,
        reason: None,
        decided_by: Some(FiveHourEvidence::Window),
    };
    match deciding {
        None => match five_hour_window {
            Some(_) => present_by_window(),
            None => FiveHourLimit {
                state: FiveHourLimitState::Unknown,
                reason: Some(FiveHourUnknownReason::NoEvidence),
                decided_by: None,
            },
        },
        Some((signal, marker)) => match marker.verdict {
            FiveHourVerdict::Present => FiveHourLimit {
                state: FiveHourLimitState::Present,
                reason: None,
                decided_by: Some(FiveHourEvidence::Marker(signal)),
            },
            FiveHourVerdict::Absent => {
                if five_hour_window.is_some_and(|reading| {
                    reading.observed_at_ms > marker.observed_at_ms && reading.can_flip_absent()
                }) {
                    present_by_window()
                } else {
                    FiveHourLimit {
                        state: FiveHourLimitState::Absent,
                        reason: None,
                        decided_by: Some(FiveHourEvidence::Marker(signal)),
                    }
                }
            }
        },
    }
}

/// A Claude subscription's plan tier after the 2026-10-30 rename: Max 5x is
/// Max, Max 20x is Ultra (spec § "Accounts with no 5-hour limit", the plan
/// tier table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudePlanTier {
    /// Pro: keeps its 5-hour limit.
    Pro,
    /// Max ($100, formerly Max 5x): keeps its 5-hour limit.
    Max,
    /// Ultra ($200, formerly Max 20x): no 5-hour limit once verified.
    Ultra,
    /// Not known, including the bare `max` that spans both Max plans.
    Unknown,
}

impl ClaudePlanTier {
    /// The tier a stored `plan_tier` names. Only the spellings the spec's
    /// table lists are read; `max` alone is [`ClaudePlanTier::Unknown`],
    /// since Claude's `subscriptionType` says `max` for both Max plans.
    pub fn of(plan_tier: Option<&str>) -> Self {
        match plan_tier.map(str::trim) {
            Some("pro") => ClaudePlanTier::Pro,
            Some("max_5x" | "default_claude_max_5x") => ClaudePlanTier::Max,
            Some("max_20x" | "default_claude_max_20x" | "ultra") => ClaudePlanTier::Ultra,
            _ => ClaudePlanTier::Unknown,
        }
    }

    /// The served spelling (`pro`, `max`, `ultra`, `unknown`).
    pub fn as_str(self) -> &'static str {
        match self {
            ClaudePlanTier::Pro => "pro",
            ClaudePlanTier::Max => "max",
            ClaudePlanTier::Ultra => "ultra",
            ClaudePlanTier::Unknown => "unknown",
        }
    }

    /// The label surfaces show for `plan_tier`: `Pro`, `Max`, `Ultra`; for
    /// an unknown tier `Max or Ultra` for the bare `max`, else the plan as
    /// stated, else `None`.
    pub fn label(plan_tier: Option<&str>) -> Option<String> {
        match Self::of(plan_tier) {
            ClaudePlanTier::Pro => Some("Pro".to_string()),
            ClaudePlanTier::Max => Some("Max".to_string()),
            ClaudePlanTier::Ultra => Some("Ultra".to_string()),
            ClaudePlanTier::Unknown => match plan_tier.map(str::trim) {
                Some("max") => Some("Max or Ultra".to_string()),
                Some(raw) if !raw.is_empty() => Some(raw.to_string()),
                _ => None,
            },
        }
    }
}

/// Whether the account is verified, as far as the evidence says: `true` when
/// its 5-hour limit is absent (only a verified Ultra has none), `false` when
/// it is present on an Ultra (the temporary cap), else `None` (verification
/// changes nothing visible on Pro or Max).
pub fn verified(state: FiveHourLimitState, tier: ClaudePlanTier) -> Option<bool> {
    match (state, tier) {
        (FiveHourLimitState::Absent, _) => Some(true),
        (FiveHourLimitState::Present, ClaudePlanTier::Ultra) => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(verdict: FiveHourVerdict, at: i64) -> Option<FiveHourMarker> {
        Some(FiveHourMarker {
            verdict,
            observed_at_ms: at,
        })
    }

    use FiveHourVerdict::{Absent, Present};

    /// A 5-hour reading at `at` from a source that is not a header (a body,
    /// a page meter, an agent's screen).
    fn reading(at: i64) -> Option<FiveHourReading> {
        Some(FiveHourReading {
            observed_at_ms: at,
            from_headers: false,
            limited: false,
        })
    }

    /// A 5-hour reading at `at` from the unified headers, `limited` or not.
    fn header(at: i64, limited: bool) -> Option<FiveHourReading> {
        Some(FiveHourReading {
            observed_at_ms: at,
            from_headers: true,
            limited,
        })
    }

    #[test]
    fn test_al48_the_marker_scopes_and_labels_round_trip() {
        assert!(is_five_hour_limit_marker(
            WindowKind::Other,
            FIVE_HOUR_LIMIT_API_SCOPE
        ));
        assert!(is_five_hour_limit_marker_str(
            "other",
            FIVE_HOUR_LIMIT_PAGE_SCOPE
        ));
        assert!(!is_five_hour_limit_marker(
            WindowKind::Rolling5h,
            FIVE_HOUR_LIMIT_API_SCOPE
        ));
        assert!(!is_five_hour_limit_marker(WindowKind::Other, "load/proxy"));
        assert_eq!(
            FiveHourMarker::of_row(WindowKind::Other, "five_hour_limit/api", Some("absent"), 7),
            Some((FiveHourSignal::UsageApi, marker(Absent, 7).unwrap()))
        );
        // A label of a later version, or none, is no evidence.
        assert_eq!(
            FiveHourMarker::of_row(WindowKind::Other, "five_hour_limit/api", Some("maybe"), 7),
            None
        );
        assert_eq!(
            FiveHourMarker::of_row(WindowKind::Other, "five_hour_limit/api", None, 7),
            None
        );
        assert_eq!(
            FiveHourMarker::of_row(WindowKind::Other, "five_hour_limit/x", Some("absent"), 7),
            None
        );
    }

    #[test]
    fn test_al48_absent_needs_a_marker_and_never_is_the_default() {
        let none = five_hour_limit_state(None, None, None);
        assert_eq!(none.state, FiveHourLimitState::Unknown);
        assert_eq!(none.reason, Some(FiveHourUnknownReason::NoEvidence));
        // A 5-hour window with no marker is present.
        let window = five_hour_limit_state(None, None, reading(5));
        assert_eq!(window.state, FiveHourLimitState::Present);
        assert_eq!(window.decided_by, Some(FiveHourEvidence::Window));
        // An absent API marker newer than the window: absent.
        let absent = five_hour_limit_state(marker(Absent, 10), None, reading(5));
        assert!(absent.is_absent());
        assert_eq!(
            absent.decided_by,
            Some(FiveHourEvidence::Marker(FiveHourSignal::UsageApi))
        );
        // With no 5-hour window at all.
        assert!(five_hour_limit_state(marker(Absent, 10), None, None).is_absent());
        // The page alone decides when there is no API marker.
        assert!(five_hour_limit_state(None, marker(Absent, 10), reading(5)).is_absent());
    }

    #[test]
    fn test_al48_a_newer_five_hour_reading_flips_absent_back_to_present() {
        let flipped = five_hour_limit_state(marker(Absent, 10), None, reading(11));
        assert_eq!(flipped.state, FiveHourLimitState::Present);
        assert_eq!(flipped.decided_by, Some(FiveHourEvidence::Window));
        // The same instant is not newer.
        assert!(five_hour_limit_state(marker(Absent, 10), None, reading(10)).is_absent());
        // A newer present marker of the same signal (the merge keeps the
        // newest) is present.
        assert_eq!(
            five_hour_limit_state(marker(Present, 12), None, reading(12)).state,
            FiveHourLimitState::Present
        );
    }

    /// Open Question 25: the unified 5-hour headers may keep coming on a
    /// verified account's responses. A header reading newer than a deciding
    /// absent verdict does not flip it (else every proxied response would),
    /// unless it says the 5-hour window is limited; with no marker a header
    /// reading is present evidence as before.
    #[test]
    fn test_al48_a_header_reading_cannot_flip_an_absent_verdict_unless_limited() {
        for decided in [
            five_hour_limit_state(marker(Absent, 10), None, header(11, false)),
            five_hour_limit_state(None, marker(Absent, 10), header(11, false)),
        ] {
            assert!(decided.is_absent(), "{decided:?}");
        }
        let refused = five_hour_limit_state(marker(Absent, 10), None, header(11, true));
        assert_eq!(refused.state, FiveHourLimitState::Present);
        assert_eq!(refused.decided_by, Some(FiveHourEvidence::Window));
        let unmarked = five_hour_limit_state(None, None, header(11, false));
        assert_eq!(unmarked.state, FiveHourLimitState::Present);
        // A newer present marker still decides whatever the headers say.
        assert_eq!(
            five_hour_limit_state(marker(Present, 12), None, header(11, false)).state,
            FiveHourLimitState::Present
        );
    }

    #[test]
    fn test_al48_header_readings_are_told_from_the_others_by_source_and_family() {
        use crate::model::LimitSource as S;
        assert!(is_header_reading(
            S::ProxyHeader,
            Some("anthropic-ratelimit-unified")
        ));
        assert!(is_header_reading(S::ProxyHeader, None));
        // The setup-token probe's own tag (`proxy_header` source): still a
        // header reading, so it cannot flip an `absent` back alone either.
        assert!(is_header_reading(
            S::ProxyHeader,
            Some(crate::SETUP_TOKEN_PROBE_SOURCE_DETAIL)
        ));
        // `ah credentials verify`'s probe: `provider_api` with the family.
        assert!(is_header_reading(
            S::ProviderApi,
            Some("anthropic-ratelimit-unified")
        ));
        assert!(!is_header_reading(S::ProviderApi, Some("/api/oauth/usage")));
        assert!(!is_header_reading(S::ProxyBody, Some("/api/oauth/usage")));
        assert!(!is_header_reading(S::BrowserPage, None));
        assert!(!is_header_reading(S::AgentOutput, None));
    }

    #[test]
    fn test_al48_the_api_signal_takes_precedence_and_disagreement_is_unknown() {
        // Page newer, absent, against an older present API: disagree.
        let disagree = five_hour_limit_state(marker(Present, 10), marker(Absent, 20), reading(10));
        assert_eq!(disagree.state, FiveHourLimitState::Unknown);
        assert_eq!(
            disagree.reason,
            Some(FiveHourUnknownReason::SignalsDisagree)
        );
        // Page older and absent, API newer and present: the API decides.
        let api_newer = five_hour_limit_state(marker(Present, 20), marker(Absent, 10), reading(20));
        assert_eq!(api_newer.state, FiveHourLimitState::Present);
        assert_eq!(
            api_newer.decided_by,
            Some(FiveHourEvidence::Marker(FiveHourSignal::UsageApi))
        );
        // Page older and present, API newer and absent: the API decides.
        assert!(
            five_hour_limit_state(marker(Absent, 20), marker(Present, 10), reading(10)).is_absent()
        );
        // Page newer and present against an absent API: the bar reappeared.
        let back = five_hour_limit_state(marker(Absent, 10), marker(Present, 20), None);
        assert_eq!(back.state, FiveHourLimitState::Present);
        assert_eq!(
            back.decided_by,
            Some(FiveHourEvidence::Marker(FiveHourSignal::UsagePage))
        );
        // Both absent: absent, decided by the newer.
        let both = five_hour_limit_state(marker(Absent, 10), marker(Absent, 20), reading(5));
        assert!(both.is_absent());
        assert_eq!(
            both.decided_by,
            Some(FiveHourEvidence::Marker(FiveHourSignal::UsagePage))
        );
        // Equal times: the API decides.
        assert!(five_hour_limit_state(marker(Absent, 10), marker(Present, 10), None).is_absent());
    }

    #[test]
    fn test_al48_the_shared_derivation_vectors_hold() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/pacing/five_hour_limit_vectors.json"
        ))
        .expect("vectors");
        let read = |value: &serde_json::Value| {
            value.as_object().map(|marker| FiveHourMarker {
                verdict: FiveHourVerdict::parse(marker["verdict"].as_str().expect("verdict"))
                    .expect("a verdict"),
                observed_at_ms: marker["observed_at_ms"].as_i64().expect("at"),
            })
        };
        let vectors = fixture["derivation"].as_array().expect("derivation");
        assert!(
            vectors.len() >= 13,
            "the fixture lost its derivation vectors"
        );
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            // The 5-hour row: when, from which source (a body's when the
            // vector names none) and with which status.
            let window = vector["five_hour_window_observed_at_ms"].as_i64().map(|at| {
                let source = vector["five_hour_window_source"]
                    .as_str()
                    .map_or(LimitSource::ProviderApi, |source| {
                        LimitSource::parse(source).expect("a known source")
                    });
                FiveHourReading {
                    observed_at_ms: at,
                    from_headers: is_header_reading(
                        source,
                        vector["five_hour_window_source_detail"].as_str(),
                    ),
                    limited: vector["five_hour_window_status"].as_str() == Some("limited"),
                }
            });
            let state = five_hour_limit_state(read(&vector["api"]), read(&vector["page"]), window);
            let expected = &vector["expected"];
            assert_eq!(state.state.as_str(), expected["state"], "{name}: state");
            assert_eq!(
                state.reason.map(FiveHourUnknownReason::as_str),
                expected["reason"].as_str(),
                "{name}: reason"
            );
            let decided = state.decided_by.map(|evidence| match evidence {
                FiveHourEvidence::Marker(signal) => signal.as_str(),
                FiveHourEvidence::Window => "window",
            });
            assert_eq!(
                decided,
                expected["decided_by"].as_str(),
                "{name}: decided by"
            );
        }
    }

    #[test]
    fn test_al48_plan_tiers_follow_the_rename() {
        assert_eq!(ClaudePlanTier::of(Some("pro")), ClaudePlanTier::Pro);
        assert_eq!(ClaudePlanTier::of(Some("max_5x")), ClaudePlanTier::Max);
        assert_eq!(
            ClaudePlanTier::of(Some("default_claude_max_20x")),
            ClaudePlanTier::Ultra
        );
        assert_eq!(ClaudePlanTier::of(Some("max_20x")), ClaudePlanTier::Ultra);
        assert_eq!(ClaudePlanTier::of(Some("ultra")), ClaudePlanTier::Ultra);
        assert_eq!(ClaudePlanTier::of(Some("max")), ClaudePlanTier::Unknown);
        assert_eq!(ClaudePlanTier::of(Some("team")), ClaudePlanTier::Unknown);
        assert_eq!(ClaudePlanTier::of(None), ClaudePlanTier::Unknown);
        assert_eq!(
            ClaudePlanTier::label(Some("max_20x")).as_deref(),
            Some("Ultra")
        );
        assert_eq!(
            ClaudePlanTier::label(Some("max_5x")).as_deref(),
            Some("Max")
        );
        assert_eq!(ClaudePlanTier::label(Some("pro")).as_deref(), Some("Pro"));
        assert_eq!(
            ClaudePlanTier::label(Some("max")).as_deref(),
            Some("Max or Ultra")
        );
        assert_eq!(ClaudePlanTier::label(Some("team")).as_deref(), Some("team"));
        assert_eq!(ClaudePlanTier::label(None), None);
    }

    #[test]
    fn test_al48_verified_is_known_only_from_the_evidence() {
        use FiveHourLimitState as S;
        assert_eq!(verified(S::Absent, ClaudePlanTier::Ultra), Some(true));
        assert_eq!(verified(S::Absent, ClaudePlanTier::Unknown), Some(true));
        assert_eq!(verified(S::Present, ClaudePlanTier::Ultra), Some(false));
        assert_eq!(verified(S::Present, ClaudePlanTier::Max), None);
        assert_eq!(verified(S::Present, ClaudePlanTier::Pro), None);
        assert_eq!(verified(S::Unknown, ClaudePlanTier::Ultra), None);
    }
}
