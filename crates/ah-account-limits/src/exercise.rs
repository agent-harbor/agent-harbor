// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fallback exercise's comparison (`specs/Account-Limits-Dashboard.md`
//! § Collector health, "Fallback exercise"; AL-AREQ9; milestone AL23 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A fallback collector (an agent's usage screen, a browser page) runs only
//! when the primary path fails, so a fallback that has silently broken would
//! be found only on the day it is needed. With a configured probability the
//! refresh scheduler therefore also runs one fallback after a successful
//! scheduled refresh and compares the two readings with [`compare`]. The
//! fallback's reading is then discarded: it reaches neither the latest
//! windows nor the history.
//!
//! [`compare`] is pure. For every `(window_kind, scope)` the fallback is
//! expected to produce:
//!
//! * a window present in both readings **agrees** when `used_percent`
//!   differs by at most [`USED_PERCENT_TOLERANCE`] percentage points, the
//!   reset times differ by at most the fallback variant's declared reset
//!   precision (never less than [`MIN_RESET_PRECISION`]), and both or
//!   neither are `limited`;
//! * a window whose reset falls between the two observations is **skipped**:
//!   it rolled over in between, so the readings describe different periods;
//! * a window the fallback should have produced and did not **disagrees**.
//!
//! A [`Difference`] names the window kind, the scope and the field that
//! differed, never a value, so the scheduler can log it at warn level.

use std::fmt;
use std::time::Duration;

use crate::five_hour_limit::is_five_hour_limit_marker;
use crate::model::{WindowKind, WindowStatus, WindowValues};

/// How far apart two readings' `used_percent` may be and still agree, in
/// percentage points: usage moves between two readings taken a little apart.
pub const USED_PERCENT_TOLERANCE: f64 = 3.0;

/// The finest reset precision a comparison allows: two readings taken a
/// moment apart, of screens that print minutes, may round a reset to
/// different minutes.
pub const MIN_RESET_PRECISION: Duration = Duration::from_secs(2 * 60);

/// After this many consecutive disagreements the dashboard shows "disagrees
/// with <primary collector>" on the fallback: usage can move between two
/// readings, so one disagreement means little.
pub const DISAGREEMENTS_SHOWN: i64 = 3;

/// The outcome of one exercise, stored as the fallback's
/// `last_exercise_outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExerciseOutcome {
    /// Every compared window agreed.
    Agree,
    /// At least one window disagreed, or one the fallback should have read
    /// was missing.
    Disagree,
}

impl ExerciseOutcome {
    /// The stored spelling (`agree`, `disagree`).
    pub fn as_str(self) -> &'static str {
        match self {
            ExerciseOutcome::Agree => "agree",
            ExerciseOutcome::Disagree => "disagree",
        }
    }

    /// Parse a stored spelling; anything else is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "agree" => Some(ExerciseOutcome::Agree),
            "disagree" => Some(ExerciseOutcome::Disagree),
            _ => None,
        }
    }
}

impl fmt::Display for ExerciseOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The field of a window that differed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DifferingField {
    /// `used_percent` differed by more than [`USED_PERCENT_TOLERANCE`].
    UsedPercent,
    /// The reset times differed by more than the declared precision.
    ResetAt,
    /// One reading was `limited` and the other was not.
    Limited,
    /// The fallback did not produce a window it is expected to produce.
    MissingWindow,
}

impl DifferingField {
    /// The field's name in a log line.
    pub fn as_str(self) -> &'static str {
        match self {
            DifferingField::UsedPercent => "used_percent",
            DifferingField::ResetAt => "reset_at",
            DifferingField::Limited => "limited",
            DifferingField::MissingWindow => "window",
        }
    }
}

/// One disagreement: which window and which field, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// The window's kind.
    pub window_kind: WindowKind,
    /// The window's scope (empty for the account-wide window).
    pub scope: String,
    /// What differed.
    pub field: DifferingField,
}

/// The result of [`compare`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    /// `agree` when [`Comparison::differences`] is empty.
    pub outcome: ExerciseOutcome,
    /// Every disagreement, in the order the windows were compared.
    pub differences: Vec<Difference>,
    /// Windows compared (present in both readings, not rolled over).
    pub compared: usize,
    /// Windows skipped because they rolled over between the readings.
    pub rolled_over: usize,
}

/// Compare the fallback's reading with the primary's (module docs).
///
/// `expected` is the fallback's `expected_windows` for the account; when it
/// is empty (the collector declares none) the windows present in both
/// readings are compared, and a fallback reading that shares no window with
/// the primary's disagrees ([`DifferingField::MissingWindow`] on each of the
/// primary's windows). An expected window the primary did not read is not
/// compared: there is nothing to compare it with. `reset_precision` is the
/// fallback variant's declared precision; anything below
/// [`MIN_RESET_PRECISION`] is raised to it.
pub fn compare(
    primary: &[WindowValues],
    fallback: &[WindowValues],
    expected: &[(WindowKind, String)],
    reset_precision: Duration,
) -> Comparison {
    let precision_ms =
        i64::try_from(reset_precision.max(MIN_RESET_PRECISION).as_millis()).unwrap_or(i64::MAX);
    // A 5-hour-limit marker (milestone AL48) is evidence, not a window: it
    // has no share or reset to compare, and a fallback that shares only the
    // marker with the primary read none of its windows.
    let windows = |reading: &'_ [WindowValues]| -> Vec<WindowValues> {
        reading
            .iter()
            .filter(|window| !is_five_hour_limit_marker(window.window_kind, &window.scope))
            .cloned()
            .collect()
    };
    let (primary, fallback) = (windows(primary), windows(fallback));
    let (primary, fallback) = (primary.as_slice(), fallback.as_slice());
    let find = |reading: &'_ [WindowValues], kind: WindowKind, scope: &str| -> Option<usize> {
        reading
            .iter()
            .position(|window| window.window_kind == kind && window.scope == scope)
    };
    let mut keys: Vec<(WindowKind, String)> = if expected.is_empty() {
        primary
            .iter()
            .filter(|window| find(fallback, window.window_kind, &window.scope).is_some())
            .map(|window| (window.window_kind, window.scope.clone()))
            .collect()
    } else {
        expected.to_vec()
    };
    keys.dedup();
    let mut differences = Vec::new();
    let mut compared = 0;
    let mut rolled_over = 0;
    if expected.is_empty() && keys.is_empty() {
        // Nothing in common: the fallback read none of the windows the
        // primary did.
        differences.extend(primary.iter().map(|window| Difference {
            window_kind: window.window_kind,
            scope: window.scope.clone(),
            field: DifferingField::MissingWindow,
        }));
    }
    for (kind, scope) in keys {
        let Some(primary_window) = find(primary, kind, &scope).map(|index| &primary[index]) else {
            continue;
        };
        let difference = |field| Difference {
            window_kind: kind,
            scope: scope.clone(),
            field,
        };
        let Some(fallback_window) = find(fallback, kind, &scope).map(|index| &fallback[index])
        else {
            differences.push(difference(DifferingField::MissingWindow));
            continue;
        };
        if rolled_over_between(primary_window, fallback_window) {
            rolled_over += 1;
            continue;
        }
        compared += 1;
        if let (Some(a), Some(b)) = (primary_window.used_percent, fallback_window.used_percent) {
            if (a - b).abs() > USED_PERCENT_TOLERANCE {
                differences.push(difference(DifferingField::UsedPercent));
            }
        }
        if let (Some(a), Some(b)) = (primary_window.reset_at_ms, fallback_window.reset_at_ms) {
            if a.abs_diff(b) > precision_ms.unsigned_abs() {
                differences.push(difference(DifferingField::ResetAt));
            }
        }
        let limited = |window: &WindowValues| window.status == WindowStatus::Limited;
        if limited(primary_window) != limited(fallback_window) {
            differences.push(difference(DifferingField::Limited));
        }
    }
    Comparison {
        outcome: if differences.is_empty() {
            ExerciseOutcome::Agree
        } else {
            ExerciseOutcome::Disagree
        },
        differences,
        compared,
        rolled_over,
    }
}

/// Whether either reading's reset falls between the two observations (the
/// window rolled over in between).
fn rolled_over_between(a: &WindowValues, b: &WindowValues) -> bool {
    let earliest = a.observed_at_ms.min(b.observed_at_ms);
    let latest = a.observed_at_ms.max(b.observed_at_ms);
    [a.reset_at_ms, b.reset_at_ms]
        .into_iter()
        .flatten()
        .any(|reset| earliest <= reset && reset <= latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LimitProvider, LimitSource, ObservationId};

    const NOW: i64 = 1_800_000_000_000;
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;

    /// An invented window of `kind`/`scope` at `used` percent, resetting at
    /// `reset`, observed at `observed` by `source`.
    fn window(
        kind: WindowKind,
        scope: &str,
        used: f64,
        reset: i64,
        observed: i64,
        source: LimitSource,
    ) -> WindowValues {
        WindowValues {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: scope.into(),
            label: None,
            used_percent: Some(used),
            used: None,
            limit_value: None,
            unit: None,
            status: if used >= 100.0 {
                WindowStatus::Limited
            } else {
                WindowStatus::Ok
            },
            reset_at_ms: Some(reset),
            window_seconds: None,
            observed_at_ms: observed,
            source,
            source_detail: None,
            device_id: "dev-al23".into(),
            observation_id: ObservationId::generate(observed),
        }
    }

    fn api(kind: WindowKind, used: f64, reset: i64) -> WindowValues {
        window(kind, "", used, reset, NOW, LimitSource::ProviderApi)
    }

    fn screen(kind: WindowKind, used: f64, reset: i64) -> WindowValues {
        window(
            kind,
            "",
            used,
            reset,
            NOW + MINUTE,
            LimitSource::AgentOutput,
        )
    }

    fn expected(kinds: &[WindowKind]) -> Vec<(WindowKind, String)> {
        kinds.iter().map(|kind| (*kind, String::new())).collect()
    }

    fn fields(comparison: &Comparison) -> Vec<DifferingField> {
        comparison.differences.iter().map(|difference| difference.field).collect()
    }

    /// Milestone AL48: a 5-hour-limit marker is no window to compare. A
    /// fallback that shares only the marker with the primary read none of
    /// its windows (it disagrees, missing each), and a marker is never
    /// counted as compared.
    #[test]
    fn test_al48_a_five_hour_limit_marker_is_never_compared() {
        let marker = |source| {
            let mut row = window(
                WindowKind::Other,
                crate::FIVE_HOUR_LIMIT_API_SCOPE,
                0.0,
                NOW,
                NOW,
                source,
            );
            row.used_percent = None;
            row.reset_at_ms = None;
            row.label = Some("present".into());
            row
        };
        let primary = [
            api(WindowKind::Rolling5h, 40.0, NOW + 3 * HOUR),
            marker(LimitSource::ProviderApi),
        ];
        let only_the_marker = [marker(LimitSource::BrowserPage)];
        let comparison = compare(&primary, &only_the_marker, &[], Duration::ZERO);
        assert_eq!(comparison.outcome, ExerciseOutcome::Disagree);
        assert_eq!(fields(&comparison), vec![DifferingField::MissingWindow]);
        assert_eq!(comparison.compared, 0);

        let both = [
            screen(WindowKind::Rolling5h, 41.0, NOW + 3 * HOUR),
            marker(LimitSource::AgentOutput),
        ];
        let comparison = compare(&primary, &both, &[], Duration::ZERO);
        assert_eq!(comparison.outcome, ExerciseOutcome::Agree);
        assert_eq!(comparison.compared, 1, "the 5-hour window alone");
    }

    /// Milestone AL23: 3 points apart agree and 4 apart disagree; resets
    /// within the declared precision agree; a reset between the two
    /// observations skips the window; a missing expected window and a
    /// limited/ok mismatch disagree.
    #[test]
    fn test_compare_exercise_agrees_within_tolerance_and_skips_rollover() {
        let session_reset = NOW + 3 * HOUR;
        let week_reset = NOW + 4 * 24 * HOUR;
        let both = expected(&[WindowKind::Rolling5h, WindowKind::Weekly]);
        let primary = [
            api(WindowKind::Rolling5h, 40.0, session_reset),
            api(WindowKind::Weekly, 70.0, week_reset),
        ];

        // 3 points apart (both directions): agree.
        for delta in [3.0, -3.0, 0.0] {
            let fallback = [
                screen(WindowKind::Rolling5h, 40.0 + delta, session_reset),
                screen(WindowKind::Weekly, 70.0 - delta, week_reset),
            ];
            let comparison = compare(&primary, &fallback, &both, Duration::ZERO);
            assert_eq!(comparison.outcome, ExerciseOutcome::Agree, "{delta}");
            assert_eq!(comparison.compared, 2);
            assert!(comparison.differences.is_empty());
        }
        // 4 points apart: disagree, naming the window and the field only.
        let fallback = [
            screen(WindowKind::Rolling5h, 44.0, session_reset),
            screen(WindowKind::Weekly, 70.0, week_reset),
        ];
        let comparison = compare(&primary, &fallback, &both, Duration::ZERO);
        assert_eq!(comparison.outcome, ExerciseOutcome::Disagree);
        assert_eq!(
            comparison.differences,
            vec![Difference {
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                field: DifferingField::UsedPercent,
            }]
        );
        assert_eq!(comparison.differences[0].field.as_str(), "used_percent");

        // Resets within the declared precision agree; the floor is two
        // minutes even when a variant declares less.
        let shifted = |by: i64| {
            [
                screen(WindowKind::Rolling5h, 40.0, session_reset + by),
                screen(WindowKind::Weekly, 70.0, week_reset - by),
            ]
        };
        for (by, precision, agrees) in [
            (2 * MINUTE, Duration::ZERO, true),
            (2 * MINUTE + 1, Duration::ZERO, false),
            (-2 * MINUTE - 1_000, Duration::from_secs(60), false),
            (50 * MINUTE, Duration::from_secs(3_600), true),
            (61 * MINUTE, Duration::from_secs(3_600), false),
        ] {
            let comparison = compare(&primary, &shifted(by), &both, precision);
            assert_eq!(
                comparison.outcome == ExerciseOutcome::Agree,
                agrees,
                "shifted by {by} ms at {precision:?}: {comparison:?}"
            );
            if !agrees {
                assert!(fields(&comparison).iter().all(|field| *field == DifferingField::ResetAt));
            }
        }

        // A reset between the two observations: the window rolled over, so
        // it is skipped, however different the readings are.
        let rolling = [api(WindowKind::Rolling5h, 95.0, NOW + MINUTE / 2)];
        let after = [window(
            WindowKind::Rolling5h,
            "",
            2.0,
            NOW + 5 * HOUR,
            NOW + MINUTE,
            LimitSource::AgentOutput,
        )];
        let comparison = compare(
            &rolling,
            &after,
            &expected(&[WindowKind::Rolling5h]),
            Duration::ZERO,
        );
        assert_eq!(comparison.outcome, ExerciseOutcome::Agree);
        assert_eq!((comparison.compared, comparison.rolled_over), (0, 1));
        // Negative control: the same values with the reset after both
        // observations disagree.
        let unrolled = [api(WindowKind::Rolling5h, 95.0, NOW + 2 * MINUTE)];
        let comparison = compare(
            &unrolled,
            &after,
            &expected(&[WindowKind::Rolling5h]),
            Duration::ZERO,
        );
        assert_eq!(comparison.outcome, ExerciseOutcome::Disagree);
        assert_eq!(comparison.rolled_over, 0);

        // A missing expected window disagrees.
        let only_session = [screen(WindowKind::Rolling5h, 40.0, session_reset)];
        let comparison = compare(&primary, &only_session, &both, Duration::ZERO);
        assert_eq!(comparison.outcome, ExerciseOutcome::Disagree);
        assert_eq!(fields(&comparison), vec![DifferingField::MissingWindow]);
        assert_eq!(comparison.differences[0].window_kind, WindowKind::Weekly);
        // ... but a window outside the expected set is not compared, and an
        // expected window the primary lacks has nothing to compare with.
        let comparison = compare(
            &primary[..1],
            &only_session,
            &expected(&[WindowKind::Rolling5h, WindowKind::Monthly]),
            Duration::ZERO,
        );
        assert_eq!(comparison.outcome, ExerciseOutcome::Agree);

        // A limited/ok mismatch disagrees, even within the tolerance.
        let limited_primary = [api(WindowKind::Rolling5h, 100.0, session_reset)];
        let mut nearly = screen(WindowKind::Rolling5h, 98.0, session_reset);
        assert_eq!(nearly.status, WindowStatus::Ok);
        let comparison = compare(
            &limited_primary,
            std::slice::from_ref(&nearly),
            &expected(&[WindowKind::Rolling5h]),
            Duration::ZERO,
        );
        assert_eq!(fields(&comparison), vec![DifferingField::Limited]);
        nearly.status = WindowStatus::Limited;
        let comparison = compare(
            &limited_primary,
            &[nearly],
            &expected(&[WindowKind::Rolling5h]),
            Duration::ZERO,
        );
        assert_eq!(comparison.outcome, ExerciseOutcome::Agree);

        // Scopes are windows of their own: a model-scoped weekly window is
        // compared with its namesake only.
        let scoped_primary = [window(
            WindowKind::Weekly,
            "opus",
            10.0,
            week_reset,
            NOW,
            LimitSource::ProviderApi,
        )];
        let scoped_fallback = [window(
            WindowKind::Weekly,
            "opus",
            12.0,
            week_reset,
            NOW + MINUTE,
            LimitSource::AgentOutput,
        )];
        let opus = vec![(WindowKind::Weekly, "opus".to_string())];
        assert_eq!(
            compare(&scoped_primary, &scoped_fallback, &opus, Duration::ZERO).outcome,
            ExerciseOutcome::Agree
        );
        let comparison = compare(&scoped_primary, &fallback, &opus, Duration::ZERO);
        assert_eq!(fields(&comparison), vec![DifferingField::MissingWindow]);
        assert_eq!(comparison.differences[0].scope, "opus");

        // With no declared windows, the common ones are compared; a fallback
        // reading sharing none with the primary disagrees.
        let comparison = compare(&primary, &only_session, &[], Duration::ZERO);
        assert_eq!(
            (comparison.outcome, comparison.compared),
            (ExerciseOutcome::Agree, 1)
        );
        let monthly = [screen(WindowKind::Monthly, 40.0, week_reset)];
        let comparison = compare(&primary, &monthly, &[], Duration::ZERO);
        assert_eq!(comparison.outcome, ExerciseOutcome::Disagree);
        assert_eq!(comparison.differences.len(), 2);
    }

    #[test]
    fn exercise_outcomes_round_trip() {
        for outcome in [ExerciseOutcome::Agree, ExerciseOutcome::Disagree] {
            assert_eq!(ExerciseOutcome::parse(outcome.as_str()), Some(outcome));
        }
        assert_eq!(ExerciseOutcome::parse("Agree"), None);
    }
}
