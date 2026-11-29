// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! From a fit to a rescaled prior (milestone M6c,
//! `specs/Credentials-Management.md` § Plan cost, "Mix rescale"): the entry
//! `ah_account_limits::meter_weights::HypothesisFit::to_toml_entry` prints for
//! a hypothesis whose weights the provider's accounts share is a valid
//! `[[meter_weights]]` entry of the priors file naming that hypothesis, the
//! loader reads the same weights back, and the rescale uses them; a
//! hypothesis whose weights differ per account prints none.
//!
//! Mocks: none. The fleet is synthetic (three accounts with known weights and
//! hourly mixes from a fixed linear congruential sequence), because the real
//! weights are what the fit is for.

use ah_account_limits::meter_weights::{self, FitOptions, Hypothesis, MeterIncrement, TokenKind};
use ah_llm_cost::live_usage::{RequestRole, UsageRecord, UsageSource};
use ah_llm_cost::mix_rescale::{mix_rescale, request_mix};
use ah_llm_cost::plan_priors::{BUILTIN_PLAN_PRIORS, PlanPriors};
use ah_llm_cost::{PriceTable, UsageDialect, normalize_usage};
use chrono::NaiveDate;

const WEIGHTS: [f64; 4] = [1.0, 5.0, 0.04, 1.25];

fn fleet() -> Vec<MeterIncrement> {
    let mut state = 42_u64;
    let mut unit = move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    };
    let accounts = [
        (
            "acct-1",
            4.0e-6,
            [40_000.0, 15_000.0, 3_000_000.0, 60_000.0],
        ),
        ("acct-2", 6.0e-6, [80_000.0, 60_000.0, 900_000.0, 40_000.0]),
        (
            "acct-3",
            3.0e-6,
            [30_000.0, 20_000.0, 1_500_000.0, 250_000.0],
        ),
    ];
    let mut out = Vec::new();
    for (name, scale, base) in accounts {
        for hour in 0..300_i64 {
            let mut tokens = [0.0; 4];
            for (kind, count) in tokens.iter_mut().enumerate() {
                *count = (base[kind] * (0.6 * unit()).exp()).round();
            }
            let meter: f64 = tokens.iter().zip(WEIGHTS).map(|(t, w)| t * w).sum();
            out.push(MeterIncrement {
                account: name.to_string(),
                plan: Some("claude-max".to_string()),
                start_ms: hour * 3_600_000,
                end_ms: (hour + 1) * 3_600_000,
                movement_pct: scale * meter + 0.005 * unit(),
                tokens,
            });
        }
    }
    out
}

fn opus_request() -> UsageRecord {
    UsageRecord {
        request_id: "r".to_string(),
        role: RequestRole::Main,
        model: "claude-opus-5-5".to_string(),
        usage: Some(normalize_usage(
            UsageDialect::AnthropicMessages,
            &serde_json::json!({"input_tokens": 1_000, "cache_read_input_tokens": 97_000,
                "cache_creation_input_tokens": 2_000, "output_tokens": 500}),
            ah_domain_types::TokenUsageSource::ProxyResponse,
        )),
        estimated: false,
        source: UsageSource::RemoteProxy,
        account: Some("claude:work".to_string()),
        window_headers: None,
        provider_host: Some("api.anthropic.com".to_string()),
        started_at_ms: 1_793_000_000_000,
        completed_at_ms: 1_793_000_001_000,
        first_usage_at_ms: 0,
        context_window_tokens: None,
    }
}

#[test]
fn a_fit_recorded_as_an_entry_loads_and_rescales() {
    let fleet = fleet();
    let fit = meter_weights::fit(&fleet, Hypothesis::AccountScale, FitOptions::default())
        .expect("fitted");
    let entry = fit
        .to_toml_entry(
            "anthropic",
            "weekly",
            "2026-12-01",
            "synthetic 0..1080000",
            "synthetic: H1 by construction",
        )
        .expect("H1's weights are the provider's");
    let priors = PlanPriors::from_toml_str(&format!("{BUILTIN_PLAN_PRIORS}\n{entry}"))
        .expect("the printed entry is a valid priors entry");
    let day = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
    let loaded = priors.meter_weights_in_force("anthropic", "weekly", day).expect("in force");
    assert_eq!(loaded.accounts, 3);
    assert_eq!(loaded.hypothesis, "H1");
    assert_eq!(loaded.evidence, "synthetic: H1 by construction");
    assert_eq!(loaded.increments as usize, fit.increments);
    for (kind, read) in [
        (TokenKind::Output, loaded.output),
        (TokenKind::CacheRead, loaded.cache_read),
        (TokenKind::CacheCreation, loaded.cache_creation),
    ] {
        let fitted = fit.weight(kind).unwrap();
        let read = read.expect("every served kind is recorded");
        assert_eq!((read.weight, read.spread), (fitted.weight, fitted.spread));
    }
    assert!(
        priors
            .meter_weights_in_force(
                "anthropic",
                "weekly",
                NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
            )
            .is_none(),
        "not before its day"
    );
    // Weights per account have no entry: one per provider cannot state them.
    let per_account = meter_weights::fit(&fleet, Hypothesis::AccountWeights, FitOptions::default())
        .expect("each account's mix varies, so its own weights are fitted");
    assert!(
        per_account
            .to_toml_entry("anthropic", "weekly", "2026-12-01", "s", "e")
            .is_none()
    );
    let table = PriceTable::builtin().unwrap();
    let mix = request_mix(&opus_request(), &table).unwrap();
    let factor = mix_rescale(&[mix], loaded, 0.92).expect("a factor");
    assert!(
        factor > 1.0,
        "a cache-heavier account than the row: {factor}"
    );
}
