// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the plan-capacity priors loader. They read the file the binary
//! compiles in, so a bad edit to the data fails here, not at run time.

use super::*;

fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

#[test]
fn builtin_priors_load_and_carry_the_pinned_version() {
    let priors = PlanPriors::builtin().expect("the compiled-in priors are valid");
    assert_eq!(priors.version(), "2026-11-04.1");
    assert_eq!(priors.researched(), "2026-11-04");
    // The main weekly rows of Credentials-Management.md § Plan cost.
    let pro = priors
        .row_in_force(
            "anthropic",
            "claude-pro",
            "opus",
            "weekly",
            day("2026-11-15"),
        )
        .expect("Claude Pro has a weekly row");
    assert_eq!((pro.low, pro.median, pro.high), (125.0, 155.0, 271.0));
    assert_eq!(pro.plan_price_usd_month, 20.0);
    assert_eq!(pro.basis, "reported");
    assert_eq!(pro.n, Some(79));
}

#[test]
fn weights_parse_in_all_three_shapes() {
    let priors = PlanPriors::builtin().unwrap();
    assert_eq!(
        priors.weight("anthropic", "opus-5.5"),
        Some(&WeightEntry::Limit {
            limit_per_token: 0.6,
            cap: None
        })
    );
    assert_eq!(
        priors.weight("anthropic", "fable"),
        Some(&WeightEntry::Limit {
            limit_per_token: 1.0,
            cap: Some(0.5)
        })
    );
    assert_eq!(
        priors.weight("anthropic", "sonnet-5.5"),
        Some(&WeightEntry::Alias {
            value_per_limit_as: "opus-5.5".into()
        })
    );
    assert_eq!(
        priors.weight("openai", "speed"),
        Some(&WeightEntry::Speed {
            fast: 2.5,
            ultrafast: 8.0
        })
    );
}

#[test]
fn a_later_dated_row_replaces_the_earlier_one_only_from_its_day() {
    let text = r#"
version = "t"
researched = "t"
[[prior]]
provider = "p"
plan = "x"
plan_price_usd_month = 20
model_class = "m"
window = "weekly"
low = 10
median = 20
high = 30
basis = "reported"
confidence = "high"
cache_mix = "c"
model_mix = "m"
effective_from = "2026-01-01"
[[prior]]
provider = "p"
plan = "x"
plan_price_usd_month = 20
model_class = "m"
window = "weekly"
low = 100
median = 200
high = 300
basis = "reported"
confidence = "high"
cache_mix = "c"
model_mix = "m"
effective_from = "2026-06-01"
"#;
    let priors = PlanPriors::from_toml_str(text).unwrap();
    let before = priors.row_in_force("p", "x", "m", "weekly", day("2026-05-31"));
    assert_eq!(before.map(|r| r.median), Some(20.0));
    let after = priors.row_in_force("p", "x", "m", "weekly", day("2026-06-01"));
    assert_eq!(after.map(|r| r.median), Some(200.0));
    assert!(priors.row_in_force("p", "x", "m", "weekly", day("2025-12-31")).is_none());
}

#[test]
fn a_row_with_unordered_percentiles_is_refused() {
    let text = r#"
version = "t"
researched = "t"
[[prior]]
provider = "p"
plan = "x"
plan_price_usd_month = 20
model_class = "m"
window = "weekly"
low = 30
median = 20
high = 40
basis = "reported"
confidence = "high"
cache_mix = "c"
model_mix = "m"
effective_from = "2026-01-01"
"#;
    let error = PlanPriors::from_toml_str(text).unwrap_err();
    assert!(
        error.to_string().contains("low <= median <= high"),
        "{error}"
    );
}

#[test]
fn an_unknown_window_kind_is_refused() {
    let text = r#"
version = "t"
researched = "t"
[[prior]]
provider = "p"
plan = "x"
plan_price_usd_month = 20
model_class = "m"
window = "daily"
low = 1
median = 2
high = 3
basis = "reported"
confidence = "high"
cache_mix = "c"
model_mix = "m"
effective_from = "2026-01-01"
"#;
    assert!(PlanPriors::from_toml_str(text).is_err());
}

#[test]
fn the_account_price_overrides_the_row_price() {
    let priors = PlanPriors::builtin().unwrap();
    let row = priors.row_in_force(
        "anthropic",
        "claude-max",
        "opus",
        "weekly",
        day("2026-11-15"),
    );
    assert_eq!(plan_price_usd_month(None, row), Some(100.0));
    assert_eq!(plan_price_usd_month(Some(120.0), row), Some(120.0));
    assert_eq!(plan_price_usd_month(None, None), None);
}

#[test]
fn a_weekly_window_is_four_point_three_five_a_month() {
    assert!((windows_per_month("weekly").unwrap() - 4.35).abs() < 1e-9);
    assert_eq!(windows_per_month("daily"), None);
}

#[test]
fn a_class_without_a_row_scales_the_row_by_price_and_limit_per_token() {
    let priors = PlanPriors::builtin().unwrap();
    let row = priors
        .row_in_force(
            "anthropic",
            "claude-pro",
            "opus",
            "weekly",
            day("2026-11-15"),
        )
        .unwrap();
    // opus-5.5 uses 0.6 of a window per token of the row's class; at the same
    // price per token its prior is the row's divided by that.
    let (low, median, high) = derived_prior(row, 0.6, 1.0).unwrap();
    assert!((median - 155.0 / 0.6).abs() < 1e-9);
    assert!((low - 125.0 / 0.6).abs() < 1e-9 && (high - 271.0 / 0.6).abs() < 1e-9);
    assert_eq!(derived_prior(row, 0.0, 1.0), None);
}

#[test]
fn claude_plan_tiers_follow_the_operator_rule() {
    let choice = |plan, assumed_tier| Some(ClaudePlanChoice { plan, assumed_tier });
    assert_eq!(claude_plan_for("pro"), choice("claude-pro", false));
    assert_eq!(claude_plan_for("max_5x"), choice("claude-max", false));
    assert_eq!(
        claude_plan_for("default_claude_max_5x"),
        choice("claude-max", false)
    );
    assert_eq!(claude_plan_for("max_20x"), choice("claude-ultra", false));
    assert_eq!(claude_plan_for("ultra"), choice("claude-ultra", false));
    // A bare `max` with no other evidence: Claude Max, and an assumed tier.
    assert_eq!(claude_plan_for("max"), choice("claude-max", true));
    // Other labels are left unpriced.
    assert_eq!(claude_plan_for("team"), None);
    assert_eq!(claude_plan_for("plus"), None);
}
