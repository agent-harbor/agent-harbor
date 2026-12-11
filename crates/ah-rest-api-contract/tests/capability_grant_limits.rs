// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The amount arithmetic of a capability grant's limits
//! (`CapabilityLimits::covers`), which the server and its tests share: a cap
//! is "the most one step may commit" (`maxPerStepMinor`) or "the most that may
//! be committed over a trailing period" (`periodCap.maxMinor`), so a step of
//! exactly the cap is covered and one minor unit more is not
//! (`specs/Interactive-Login-Requests.md` APR-AREQ4, APR-AREQ9).
//!
//! No test doubles: the limits are plain data and `covers` is pure.

use ah_rest_api_contract::{
    ApprovalStep, ApprovalStepKind, Capability, CapabilityLimits, PeriodCap,
};

/// A payment step committing `amount_minor` cents of USD.
fn payment(amount_minor: u64) -> ApprovalStep {
    ApprovalStep {
        kind: ApprovalStepKind::Payment,
        summary: "Pay the invoice".into(),
        counterparty: None,
        template: None,
        template_fields: None,
        rendered_from_template: false,
        text: None,
        details: Vec::new(),
        site: None,
        amount_minor: Some(amount_minor),
        currency: Some("USD".into()),
    }
}

#[test]
fn a_per_step_cap_covers_a_step_up_to_and_including_the_cap() {
    let limits = CapabilityLimits {
        max_per_step_minor: Some(500),
        currency: Some("USD".into()),
        ..CapabilityLimits::default()
    };
    assert_eq!(limits.covers(Capability::Pay, &payment(499)), Ok(()));
    assert_eq!(
        limits.covers(Capability::Pay, &payment(500)),
        Ok(()),
        "a step of exactly the per-step cap is within it"
    );
    assert_eq!(
        limits.covers(Capability::Pay, &payment(501)),
        Err("the amount exceeds the grant's per-step cap".to_string()),
        "one minor unit over the per-step cap is refused"
    );
}

#[test]
fn a_period_cap_bounds_a_single_step_up_to_and_including_the_cap() {
    let limits = CapabilityLimits {
        period_cap: Some(PeriodCap {
            max_minor: 1_000,
            window_seconds: 86_400,
        }),
        currency: Some("USD".into()),
        ..CapabilityLimits::default()
    };
    assert_eq!(limits.covers(Capability::Pay, &payment(1_000)), Ok(()));
    assert_eq!(
        limits.covers(Capability::Pay, &payment(1_001)),
        Err("the amount exceeds the grant's period cap".to_string())
    );
}
