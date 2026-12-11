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
    assert_eq!(priors.version(), "2026-11-27.1");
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

/// Each row's numeric cache share is the share its `cache_mix` text states
/// (the main source's), and a row whose sources state none has no share.
#[test]
fn every_row_states_the_cache_share_its_cache_mix_names() {
    let priors = PlanPriors::builtin().unwrap();
    for row in priors.rows() {
        let expected = if row.cache_mix.starts_with("~92%") || row.cache_mix == "as claude-pro" {
            Some(0.92)
        } else if row.cache_mix.starts_with("~96%") {
            Some(0.96)
        } else if row.cache_mix.starts_with("assumed ~75%") {
            Some(0.75)
        } else {
            None
        };
        assert_eq!(
            row.cache_share, expected,
            "{} {}: {}",
            row.plan, row.window, row.cache_mix
        );
    }
    assert!(priors.rows().iter().any(|row| row.cache_share.is_none()));
}

/// The compiled-in file records no meter weights: they come only from a fit
/// of the fleet's own series, which needs `ah_llm_proxy_account_tokens_total`
/// deployed and collecting (milestone M6c), so no prior is rescaled yet. The
/// first recorded fit changes this test.
#[test]
fn no_meter_weights_are_recorded_before_the_fleet_fit() {
    let priors = PlanPriors::builtin().unwrap();
    for provider in ["anthropic", "openai", "google", "xai"] {
        for window in PRIOR_WINDOWS {
            assert!(
                priors.meter_weights_in_force(provider, window, day("2100-01-01")).is_none(),
                "{provider} {window}"
            );
        }
    }
}

/// A priors file with one row and the given `[[meter_weights]]` entries.
fn with_meter_weights(entries: &str) -> Result<PlanPriors, PlanPriorsError> {
    PlanPriors::from_toml_str(&format!(
        r#"
version = "t"
researched = "t"
[[prior]]
provider = "anthropic"
plan = "x"
plan_price_usd_month = 20
model_class = "opus"
window = "weekly"
low = 10
median = 20
high = 30
basis = "reported"
confidence = "low"
cache_mix = "~92%"
cache_share = 0.92
model_mix = "m"
effective_from = "2026-01-01"
{entries}
"#
    ))
}

fn meter_entry(effective_from: &str, input: &str, output: &str) -> String {
    format!(
        r#"
[[meter_weights]]
provider = "anthropic"
window = "weekly"
effective_from = "{effective_from}"
hypothesis = "H1"
evidence = "H1 supported; H2 dBIC 41.0 rejected"
fitted_from = "fixture"
accounts = 3
increments = 90
input = {input}
output = {output}
cache_read = {{ weight = 0.05, spread = 0.01 }}
"#
    )
}

/// The entry in force is the latest dated on or before the day; a kind the
/// fit had no data for is absent.
#[test]
fn the_latest_meter_weights_in_force_are_chosen() {
    let unit = "{ weight = 1.0, spread = 0.0 }";
    let priors = with_meter_weights(&format!(
        "{}{}",
        meter_entry("2026-12-01", unit, "{ weight = 5.0, spread = 0.2 }"),
        meter_entry("2027-01-01", unit, "{ weight = 4.0, spread = 0.1 }")
    ))
    .expect("loads");
    assert!(
        priors
            .meter_weights_in_force("anthropic", "weekly", day("2026-11-30"))
            .is_none()
    );
    let december = priors.meter_weights_in_force("anthropic", "weekly", day("2026-12-15")).unwrap();
    assert_eq!(december.output.unwrap().weight, 5.0);
    assert!(december.cache_creation.is_none());
    let january = priors.meter_weights_in_force("anthropic", "weekly", day("2027-02-01")).unwrap();
    assert_eq!(january.output.unwrap().weight, 4.0);
    assert!(
        priors
            .meter_weights_in_force("anthropic", "rolling_5h", day("2027-02-01"))
            .is_none()
    );
}

/// The loader refuses weights not relative to input, a negative weight or
/// spread, an unknown window, and a cache share outside 0..1.
#[test]
fn invalid_meter_weights_and_cache_shares_are_refused() {
    let unit = "{ weight = 1.0, spread = 0.0 }";
    let five = "{ weight = 5.0, spread = 0.2 }";
    for entry in [
        meter_entry("2026-12-01", "{ weight = 2.0, spread = 0.0 }", five),
        meter_entry("2026-12-01", unit, "{ weight = -1.0, spread = 0.2 }"),
        meter_entry("2026-12-01", unit, "{ weight = 5.0, spread = -0.2 }"),
        meter_entry("2026-12-01", unit, five).replace("\"weekly\"", "\"monthly\""),
        meter_entry("2026-12", unit, five),
    ] {
        assert!(
            matches!(
                with_meter_weights(&entry),
                Err(PlanPriorsError::InvalidMeterWeights { .. })
            ),
            "{entry}"
        );
    }
    let text = with_meter_weights("").map(|_| ()).map_err(|error| error.to_string());
    assert_eq!(text, Ok(()));
    let bad_share = PlanPriors::from_toml_str(&BUILTIN_PLAN_PRIORS.replacen(
        "cache_share = 0.96",
        "cache_share = 1.5",
        1,
    ));
    assert!(
        matches!(bad_share, Err(PlanPriorsError::InvalidRow { .. })),
        "{bad_share:?}"
    );
}

/// No weights reach the rescale without the hypothesis the evidence
/// supports: an entry with no hypothesis, an unknown one, one under which the
/// weights differ between accounts (H3, H3c: one entry per provider cannot
/// state them) or no evidence is refused; H1, H2 and H4 load.
#[test]
fn meter_weights_without_a_recordable_hypothesis_are_refused() {
    let unit = "{ weight = 1.0, spread = 0.0 }";
    let five = "{ weight = 5.0, spread = 0.2 }";
    let entry = meter_entry("2026-12-01", unit, five);
    let hypothesis_line = "hypothesis = \"H1\"\n";
    let evidence_line = "evidence = \"H1 supported; H2 dBIC 41.0 rejected\"\n";
    // Vacuity guard: the entry as written loads.
    assert!(with_meter_weights(&entry).is_ok());
    // Each refusal says why: an entry must name a hypothesis, one under which
    // the provider's accounts share the weights, and its evidence.
    let unnamed = "hypothesis must name";
    let unshared = "weights differ between the provider's accounts";
    let no_evidence = "evidence must state";
    for (refused, reason) in [
        (entry.replace(hypothesis_line, ""), unnamed),
        (
            entry.replace(hypothesis_line, "hypothesis = \"H5\"\n"),
            unnamed,
        ),
        (
            entry.replace(hypothesis_line, "hypothesis = \"H3\"\n"),
            unshared,
        ),
        (
            entry.replace(hypothesis_line, "hypothesis = \"H3c\"\n"),
            unshared,
        ),
        (entry.replace(evidence_line, ""), no_evidence),
        (
            entry.replace(evidence_line, "evidence = \" \"\n"),
            no_evidence,
        ),
    ] {
        assert_ne!(refused, entry);
        match with_meter_weights(&refused) {
            Err(error @ PlanPriorsError::InvalidMeterWeights { .. }) => {
                assert!(
                    error.to_string().contains(reason),
                    "{error} (expected {reason:?})"
                );
            }
            other => panic!("{refused}: {other:?}"),
        }
    }
    for shared in ["H2", "H4"] {
        let loaded = with_meter_weights(
            &entry.replace(hypothesis_line, &format!("hypothesis = \"{shared}\"\n")),
        )
        .expect("loads");
        let weights =
            loaded.meter_weights_in_force("anthropic", "weekly", day("2026-12-02")).unwrap();
        assert_eq!(weights.hypothesis, shared);
    }
}

/// The hypothesis ids the loader knows are the fit's, and the recordable
/// ones those under which the provider's accounts share the weights.
#[test]
fn the_loaders_hypotheses_are_the_fits() {
    use ah_account_limits::meter_weights::Hypothesis;
    let ids: Vec<&str> = Hypothesis::ALL.iter().map(|hypothesis| hypothesis.id()).collect();
    assert_eq!(ids, METER_HYPOTHESES);
    let shared: Vec<&str> = Hypothesis::ALL
        .iter()
        .filter(|hypothesis| hypothesis.weights_shared_by_provider())
        .map(|hypothesis| hypothesis.id())
        .collect();
    assert_eq!(shared, RECORDABLE_METER_HYPOTHESES);
}

/// A derived series carries the cache share of the row it comes from.
#[test]
fn derived_series_keep_their_rows_cache_share() {
    let priors = PlanPriors::builtin().unwrap();
    let table = crate::PriceTable::builtin().unwrap();
    let max = prior_series(
        &priors,
        &table,
        "anthropic",
        "claude-max",
        "weekly",
        day("2026-11-27"),
    );
    assert!(
        max.iter().all(|series| series.cache_share == Some(0.92)),
        "{max:?}"
    );
    let plus = prior_series(
        &priors,
        &table,
        "openai",
        "chatgpt-plus",
        "weekly",
        day("2026-11-27"),
    );
    assert!(plus.iter().any(|series| series.mode == FAST_MODE));
    assert!(
        plus.iter().all(|series| series.cache_share == Some(0.96)),
        "{plus:?}"
    );
}

/// One weekly `[[prior]]` row of Claude Max for `class`, with the percentiles
/// `(low, median, high)` of K, in force from `effective_from`.
fn claude_max_weekly_row(
    class: &str,
    (low, median, high): (u32, u32, u32),
    effective_from: &str,
) -> String {
    format!(
        r#"
[[prior]]
provider = "anthropic"
plan = "claude-max"
plan_price_usd_month = 100
model_class = "{class}"
window = "weekly"
low = {low}
median = {median}
high = {high}
basis = "reported"
confidence = "medium"
cache_mix = "~92%"
cache_share = 0.92
model_mix = "{class}"
effective_from = "{effective_from}"
"#
    )
}

/// A plan has one series per model class, each at the row in force on the
/// day (`specs/Credentials-Management.md` § Plan cost, "Series": a series is
/// one model class in one speed mode, and a plan has one for each row in
/// force). A limit change is a new dated row of the same class: it replaces
/// that class's prior from its day and adds no second series, and the plan's
/// other class keeps its own series.
#[test]
fn a_plan_has_one_series_per_class_at_the_row_in_force() {
    let text = format!(
        "version = \"t\"\nresearched = \"t\"\n{}{}{}",
        claude_max_weekly_row("opus", (520, 775, 1316), "2026-10-30"),
        // The provider raised the plan's Opus limits on 2026-12-01.
        claude_max_weekly_row("opus", (600, 900, 1500), "2026-12-01"),
        claude_max_weekly_row("sonnet", (300, 450, 700), "2026-10-30"),
    );
    let priors = PlanPriors::from_toml_str(&text).expect("the rows are valid");
    let table = crate::PriceTable::builtin().unwrap();
    let series_on = |on: &str| -> Vec<Series> {
        prior_series(
            &priors,
            &table,
            "anthropic",
            "claude-max",
            "weekly",
            day(on),
        )
        .into_iter()
        .map(|series| (series.class, series.mode, series.prior, series.derived))
        .collect()
    };
    let standard = |class: &str, prior: (f64, f64, f64)| -> Series {
        (class.to_string(), STANDARD_MODE, prior, false)
    };
    for (on, opus) in [
        ("2026-11-15", (520.0, 775.0, 1316.0)),
        ("2026-12-15", (600.0, 900.0, 1500.0)),
    ] {
        let series = series_on(on);
        assert_eq!(series.len(), 2, "{on}: {series:?}");
        for expected in [
            standard("opus", opus),
            standard("sonnet", (300.0, 450.0, 700.0)),
        ] {
            assert!(
                series.contains(&expected),
                "{on}: {expected:?} is not in {series:?}"
            );
        }
    }
    // Before the plan's first row took effect, it has no series.
    assert!(series_on("2026-10-29").is_empty());
}

/// A month is 30.45 days (`MONTH_DAYS`), 730.8 hours, so it holds 146.16
/// five-hour windows, 33.6 for each week (7 x 24 / 5): the windows a plan
/// priced by its 5-hour window divides its monthly price by
/// (`specs/Credentials-Management.md` § Plan cost, "Plan cost of a request":
/// the account's longest window with an estimate when it has no weekly one,
/// as Claude Ultra's unverified accounts, whose only row is a 5-hour one).
#[test]
fn a_month_holds_146_point_16_five_hour_windows() {
    let five_hours = windows_per_month("rolling_5h").expect("a fixed length");
    assert!((five_hours - 146.16).abs() < 1e-9, "{five_hours}");
    let weekly = windows_per_month("weekly").expect("a fixed length");
    assert!(
        (five_hours / weekly - 33.6).abs() < 1e-9,
        "{five_hours} / {weekly}"
    );
}
