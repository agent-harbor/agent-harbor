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
    let choice = |label| plan_for("anthropic", label).map(|c| (c.plan, c.assumed_tier));
    assert_eq!(choice("pro"), Some(("claude-pro", false)));
    assert_eq!(choice("max_5x"), Some(("claude-max", false)));
    assert_eq!(choice("default_claude_max_5x"), Some(("claude-max", false)));
    assert_eq!(choice("max_20x"), Some(("claude-ultra", false)));
    assert_eq!(
        choice("default_claude_max_20x"),
        Some(("claude-ultra", false))
    );
    assert_eq!(choice(" ultra "), Some(("claude-ultra", false)));
    // A bare `max` with no other evidence: Claude Max, and an assumed tier.
    assert_eq!(choice("max"), Some(("claude-max", true)));
    // Other labels are left unpriced, and a label is read under its provider.
    assert_eq!(choice("team"), None);
    assert_eq!(choice("plus"), None);
    assert_eq!(plan_for("openai-chatgpt", "max_5x"), None);
}

/// The ChatGPT labels are mapped by the provider's own naming of each plan
/// (operator decision of 2026-11-23): each is assumed until the operator
/// confirms it, and each names its source.
#[test]
fn chatgpt_plan_types_are_mapped_by_evidence_and_assumed_until_confirmed() {
    for (label, plan) in [
        ("plus", "chatgpt-plus"),
        ("prolite", "chatgpt-pro-100"),
        ("pro", "chatgpt-pro-200"),
        ("promax", "chatgpt-pro-500"),
    ] {
        let choice = plan_for("openai-chatgpt", label).expect(label);
        assert_eq!((choice.provider, choice.plan), ("openai", plan), "{label}");
        assert!(choice.assumed_tier, "{label} is assumed until confirmed");
        assert!(choice.source.contains("subscription.rs"), "{label}");
    }
    for label in ["free", "go", "team", "business", "enterprise"] {
        assert_eq!(plan_for("openai-chatgpt", label), None, "{label}");
    }
}

/// Every mapping names a plan that has a row in the priors, and its
/// evidence; an assumed mapping is never silently confirmed.
#[test]
fn every_mapping_names_a_plan_with_rows_and_a_source() {
    let priors = PlanPriors::builtin().unwrap();
    for mapping in PLAN_MAPPINGS {
        assert!(
            priors
                .rows()
                .iter()
                .any(|row| row.provider == mapping.provider && row.plan == mapping.plan),
            "{mapping:?}"
        );
        assert!(!mapping.source.is_empty(), "{mapping:?}");
    }
    let confirmed: Vec<&str> = PLAN_MAPPINGS
        .iter()
        .filter(|mapping| mapping.status == MappingStatus::Confirmed)
        .map(|mapping| mapping.label)
        .collect();
    assert_eq!(
        confirmed,
        [
            "pro",
            "max_5x",
            "default_claude_max_5x",
            "max_20x",
            "default_claude_max_20x",
            "ultra"
        ]
    );
}

/// A series as the tests compare it: class, mode, prior, derived.
type Series = (String, &'static str, (f64, f64, f64), bool);

fn series_of(provider: &str, plan: &str) -> Vec<Series> {
    let priors = PlanPriors::builtin().unwrap();
    let table = crate::PriceTable::builtin().unwrap();
    prior_series(&priors, &table, provider, plan, "weekly", day("2026-11-24"))
        .into_iter()
        .map(|series| (series.class, series.mode, series.prior, series.derived))
        .collect()
}

/// A Claude plan has an Opus series from its row and a Sonnet series that
/// takes the Opus row (`sonnet-5.5` is `value_per_limit_as = "opus-5.5"`).
/// The priors give Anthropic no speed weight, so no fast series has a prior.
#[test]
fn a_claude_plan_has_opus_and_sonnet_series_and_no_fast_prior() {
    let max = series_of("anthropic", "claude-max");
    assert_eq!(
        max,
        [
            (
                "opus".to_string(),
                "standard",
                (520.0, 775.0, 1316.0),
                false
            ),
            (
                "sonnet".to_string(),
                "standard",
                (520.0, 775.0, 1316.0),
                true
            ),
        ]
    );
}

/// A ChatGPT plan has its Sol row in the standard mode and a fast series at
/// the row over the speed weight (2.5): the price table prices no OpenAI
/// model in fast mode, so a fast request's API-equivalent equals a standard
/// one's and only its share of the window differs.
#[test]
fn a_chatgpt_plan_has_a_fast_series_where_fast_meters_differently() {
    let table = crate::PriceTable::builtin().unwrap();
    let openai = table.providers.iter().find(|p| p.id == "openai").unwrap();
    assert!(
        openai.models.iter().all(|model| model.fast.is_none()),
        "the fast prior's derivation assumes no OpenAI fast rates"
    );
    let plus = series_of("openai", "chatgpt-plus");
    assert_eq!(plus.len(), 2, "{plus:?}");
    assert_eq!(
        plus[0],
        ("sol".to_string(), "standard", (49.0, 60.0, 66.0), false)
    );
    let (class, mode, (low, median, high), derived) = &plus[1];
    assert_eq!((class.as_str(), *mode, *derived), ("sol", "fast", true));
    assert!((low - 49.0 / 2.5).abs() < 1e-9);
    assert!((median - 24.0).abs() < 1e-9);
    assert!((high - 66.0 / 2.5).abs() < 1e-9);
    // A plan with no row has no series.
    assert!(series_of("openai", "chatgpt-team").is_empty());
}
