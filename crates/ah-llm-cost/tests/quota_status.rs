// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The quota line of a subscription report (`ah_llm_cost::quota`): plan-usage
//! telemetry that carries any usage figure is reported as the provider stated
//! it; telemetry without one, or no telemetry at all, is stated as unknown and
//! never estimated.
//!
//! Mocks: none. The telemetry is built the way a caller converts an account's
//! `RateLimitInfo`.

use ah_llm_cost::{PlanQuota, QuotaStatus};
use chrono::{TimeZone, Utc};

#[test]
fn telemetry_with_any_usage_figure_is_reported_as_stated() {
    let figures = [
        PlanQuota {
            used: Some(12),
            ..PlanQuota::default()
        },
        PlanQuota {
            limit: Some(50),
            ..PlanQuota::default()
        },
        // A figure of zero is still a figure: nothing left is news.
        PlanQuota {
            remaining: Some(0),
            ..PlanQuota::default()
        },
        PlanQuota {
            used_percent: Some(0),
            ..PlanQuota::default()
        },
    ];
    for quota in figures {
        assert!(!quota.is_empty(), "{quota:?}");
        assert_eq!(
            QuotaStatus::from_telemetry(Some(quota.clone())),
            QuotaStatus::Reported { quota }
        );
    }
}

#[test]
fn telemetry_without_a_usage_figure_or_none_at_all_is_unknown() {
    // A window, a reset time and an observation time say when, not how much.
    let when_only = PlanQuota {
        window_seconds: Some(18_000),
        resets_at: Some(Utc.with_ymd_and_hms(2026, 12, 11, 8, 0, 0).unwrap()),
        observed_at: Some(Utc.with_ymd_and_hms(2026, 12, 11, 3, 0, 0).unwrap()),
        ..PlanQuota::default()
    };
    assert!(when_only.is_empty());
    assert!(PlanQuota::default().is_empty());

    let QuotaStatus::Unknown { reason: no_figure } = QuotaStatus::from_telemetry(Some(when_only))
    else {
        panic!("telemetry without a usage figure must be unknown");
    };
    let QuotaStatus::Unknown {
        reason: no_telemetry,
    } = QuotaStatus::from_telemetry(None)
    else {
        panic!("no telemetry must be unknown");
    };
    // The report says which of the two it is.
    assert_ne!(no_figure, no_telemetry);
    assert!(!no_figure.is_empty() && !no_telemetry.is_empty());
}
