// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[spend.manager_own]`: the caps of the Manager's own budget
//! (`specs/Spend-Circuit-Breakers.md` § "The Manager's own budget", q9,
//! approved 2026-12-14). It is charged by Manager turns that evaluate no
//! session, per user, separate from every campaign.
//!
//! The table parses as every `[spend]` table does: authored dollars become
//! microdollars, and a key that is not a cap of the budget is refused rather
//! than ignored. Ignoring it would silently leave a cap unset. Its defaults
//! ($5.00 a day, $50.00 a month) are the spec's.
//!
//! No mocks: the tests deserialize the authored TOML through the same serde
//! types the configuration loader uses.

use ah_config_types::spend::{
    MANAGER_OWN_DEFAULT_DAILY_USD, MANAGER_OWN_DEFAULT_MONTHLY_USD, SpendPolicyConfig,
};

fn spend(toml_text: &str) -> Result<SpendPolicyConfig, toml::de::Error> {
    toml::from_str(toml_text)
}

#[test]
fn the_managers_own_budget_takes_its_calendar_caps() {
    let policy = spend(
        r#"
        daily_usd = 150.0
        [manager_own]
        daily_usd = 3.25
        weekly_usd = 10.0
        monthly_usd = 40.0
        daily_tokens = 2_000_000
        weekly_tokens = 5_000_000
        monthly_tokens = 9_000_000
        soft_warn_percent = 70
        "#,
    )
    .expect("a valid [spend.manager_own]");
    let own = policy.manager_own.expect("the table is read");
    let ceilings = own.ceilings().expect("valid caps");
    assert_eq!(ceilings.daily.usd_microdollars, Some(3_250_000));
    assert_eq!(ceilings.weekly.usd_microdollars, Some(10_000_000));
    assert_eq!(ceilings.monthly.usd_microdollars, Some(40_000_000));
    assert_eq!(ceilings.daily.tokens, Some(2_000_000));
    assert_eq!(ceilings.weekly.tokens, Some(5_000_000));
    assert_eq!(ceilings.monthly.tokens, Some(9_000_000));
    assert_eq!(ceilings.soft_warn_percent, Some(70));
    // The budget has no campaign or branch of its own.
    assert_eq!(ceilings.per_campaign, Default::default());
    assert_eq!(ceilings.per_branch, Default::default());
    // The organization's own caps are not the budget's.
    assert_eq!(policy.daily_usd, Some(150.0));
}

#[test]
fn a_key_the_budget_does_not_take_is_refused() {
    for key in [
        "dialy_usd = 5.0",
        "per_campaign_usd = 5.0",
        "per_branch_usd = 5.0",
        "hard_limit_percent = 90",
    ] {
        let error = spend(&format!("[manager_own]\n{key}\n"))
            .expect_err("a key outside the budget's caps is refused");
        let name = key.split(' ').next().unwrap_or_default();
        assert!(
            error.to_string().contains(name),
            "the refusal names `{name}`: {error}"
        );
    }
}

#[test]
fn an_invalid_cap_is_an_error_not_an_absent_cap() {
    let own = spend("[manager_own]\ndaily_usd = -1.0\n")
        .expect("parses")
        .manager_own
        .expect("the table is read");
    assert!(own.ceilings().is_err(), "a negative cap is refused");
    let own = spend("[manager_own]\nsoft_warn_percent = 120\n")
        .expect("parses")
        .manager_own
        .expect("the table is read");
    assert!(own.ceilings().is_err(), "a percent above 100 is refused");
}

#[test]
fn an_unset_table_leaves_the_defaults_to_the_spec() {
    let policy = spend("daily_usd = 150.0\n").expect("a [spend] without the table");
    assert!(policy.manager_own.is_none());
    assert_eq!(MANAGER_OWN_DEFAULT_DAILY_USD, 5.0);
    assert_eq!(MANAGER_OWN_DEFAULT_MONTHLY_USD, 50.0);
}
