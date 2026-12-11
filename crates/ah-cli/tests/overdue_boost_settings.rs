// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operator's overdue-boost settings reach the ranking at both selection
//! sites (`MAS-AREQ7`, `MAS-INV7`, `MAS-CON1`;
//! `specs/Credentials-Management.md` § Expiry-weighted ordering: the depletion
//! target `N` "set per account or per agent by the operator", the time constant
//! `τ` and the scale `B`; `specs/Account-Selection-Test-Strategy.md` SEL-T-516,
//! SEL-T-520, SEL-T-523).
//!
//! # Mocks
//!
//! None. One configuration document is read the way each site reads it: the
//! proxy host's `SelectionSettings::from_document` and the local launcher's
//! `ah_credentials::config::CredentialsConfig`. Both rank real registry
//! [`Account`] values over a real `LimitBook` fed with the Anthropic unified
//! limit headers. The proxy site is the real
//! `llm_api_proxy::remote::selection::candidate_order_explained`; the local
//! site is the real launcher entry point
//! `ah_cli::agent::credential_selection::select_credential_with_load`. The
//! fixtures are invented and carry no credential.

use std::collections::HashSet;

use ah_cli::agent::credential_selection::{
    SelectionReason as LocalReason, launcher_credentials_config, select_credential_with_load,
};
use ah_credentials::{
    Account, AccountCandidate, CredentialsConfig, LiveSessionCounts, PolicyWeights, RotationState,
    SelectionStrategy, candidates_with_live_counts, overdue_boost,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::remote::selection::{
    LimitBook, OrderInputs, SelectionSettings, candidate_order_explained,
};

#[path = "common/env_restore.rs"]
mod env_restore;
use env_restore::EnvRestore;

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

/// The limit book of the fixture: `zed` has used 80 % of its week and resets in
/// 40 h, `amy` has used 10 % and resets in 100 h. Both report no window of 24 h
/// or less, so the weekly gate of the launcher's admission stage decides them
/// (`#mas-weekly-admission`, EWS9): `zed`'s 20 points cover the tapering reserve
/// (about 8 points at 40 h) and a session, so it stays a candidate the boost can
/// order (with 5 points left, as this fixture once had, the gate refuses it and
/// the launcher never ranks it). The other score terms prefer
/// `amy` (far more quota per hour left); with the shipped settings the overdue
/// boost lifts `zed`, the earlier reset that still holds unspent quota, over it
/// (the `spent` fixture of the expiry test, SEL-T-520).
fn book() -> LimitBook {
    let book = LimitBook::default();
    for (name, reset_in_hours, used_percent) in [("zed", 40, 80), ("amy", 100, 10)] {
        let reset = (NOW_SECS + reset_in_hours * HOUR).to_string();
        let utilization = format!("{:.2}", f64::from(used_percent) / 100.0);
        let recorded = book.observe_headers(
            AgentSoftware::Claude,
            name,
            [
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    utilization.as_str(),
                ),
                ("anthropic-ratelimit-unified-7d-reset", reset.as_str()),
            ],
            NOW_SECS * 1000,
        );
        assert!(
            !recorded.is_empty(),
            "the weekly headers of {name} were not read"
        );
    }
    book
}

fn accounts() -> Vec<Account> {
    ["zed", "amy"]
        .iter()
        .map(|name| Account::new((*name).to_string(), AgentSoftware::Claude))
        .collect()
}

/// A configuration document with the given `[credentials.selection]` body.
fn document(selection: &str) -> toml::Table {
    toml::from_str(&format!(
        "[credentials.selection]\nmax-concurrent-per-account = 2\n{selection}"
    ))
    .expect("a valid document")
}

/// The proxy host's first account for the document's settings.
fn proxy_first(selection: &str) -> String {
    let settings = SelectionSettings::from_document(&document(selection));
    let weights = settings.weights_for(&AgentSoftware::Claude);
    let accounts = accounts();
    let limited = HashSet::new();
    let live = LiveSessionCounts::new();
    let snapshots = book().snapshots();
    let rotation = RotationState::default();
    let order = candidate_order_explained(&OrderInputs {
        agent: AgentSoftware::Claude,
        accounts: &accounts,
        policy: None,
        default_account: None,
        session_affinity: None,
        session_affinity_live: false,
        native_session_affinity: None,
        forked_from_affinity: None,
        associated_account: None,
        exclude: &[],
        alternates_only: false,
        live: &live,
        limited: &limited,
        limits: &snapshots,
        weights: &weights,
        overdue: &settings.overdue,
        rotation: &rotation,
        now: now(),
    })
    .expect("order");
    order[0].name.clone()
}

/// `test_operator_overdue_settings_change_the_ranking_at_both_sites`:
///
/// * with nothing set the shipped defaults (2 days, half a day, the dominant scale)
///   rank `zed` first at both sites and the reset ordering decided it;
/// * the operator's `N` per agent (`6d`: the target lies past `zed`'s week) or
///   per account (`claude:zed`), and the `τ` per agent (`2h`: the boost is
///   negligible until the reset is near) each end the boost's lead, so `amy`
///   ranks first at both sites;
/// * `B` scales the boost exactly and a `B` below the other terms' spread is
///   raised, so the boost still dominates;
/// * a setting of another agent or of another account changes nothing;
/// * an unusable table keeps the defaults at the proxy host and refuses the
///   launch at the launcher, naming the key.
#[tokio::test]
#[serial_test::serial(env)]
async fn test_operator_overdue_settings_change_the_ranking_at_both_sites() {
    let home = tempfile::tempdir().expect("tempdir");
    let _env = EnvRestore::redirect(&[
        ("AH_HOME", Some(home.path())),
        ("XDG_CONFIG_HOME", Some(&home.path().join("xdg"))),
        ("HOME", Some(home.path())),
        ("AH_USER_CONFIG_LOCATION", None),
        ("_AH_INTERNAL_CREDENTIALS_STORAGE_PATH", None),
    ]);

    // The proxy site and the pure library first, at the fixture's fixed
    // instant; the launcher reads the wall clock, so it is checked below on
    // the same fixture re-anchored at `Utc::now()`.
    let defaults = "";
    let agent_n = "[credentials.selection.overdue-boost.agents.claude]\ntarget = \"6d\"\n";
    let account_n =
        "[credentials.selection.overdue-boost.accounts.\"claude:zed\"]\ntarget = \"6d\"\n";
    let agent_tau = "[credentials.selection.overdue-boost.agents.claude]\ntime-constant = \"2h\"\n";
    let other_agent = "[credentials.selection.overdue-boost.agents.codex]\ntarget = \"6d\"\n";
    let other_account =
        "[credentials.selection.overdue-boost.accounts.\"claude:amy\"]\ntarget = \"6d\"\n";

    assert_eq!(
        proxy_first(defaults),
        "zed",
        "the shipped defaults: the earlier reset leads"
    );
    for (what, selection) in [
        ("N per agent", agent_n),
        ("N per account", account_n),
        ("τ per agent", agent_tau),
    ] {
        assert_eq!(proxy_first(selection), "amy", "the proxy site, {what}");
    }
    for (what, selection) in [
        ("another agent's N", other_agent),
        ("another account's N", other_account),
    ] {
        assert_eq!(
            proxy_first(selection),
            "zed",
            "the proxy site, {what}: unchanged"
        );
    }

    // Defaults stay as shipped when unset, at both sites' weights.
    let unset = SelectionSettings::from_document(&document(defaults));
    let shipped = PolicyWeights::default();
    let weights = unset.weights_for(&AgentSoftware::Claude);
    assert_eq!(
        weights.overdue_target_seconds,
        shipped.overdue_target_seconds
    );
    assert_eq!(weights.overdue_tau_seconds, shipped.overdue_tau_seconds);
    assert_eq!(weights.w_overdue, shipped.w_overdue);
    assert_eq!(shipped.overdue_target_seconds, 2.0 * 86_400.0);
    assert_eq!(shipped.overdue_tau_seconds, 43_200.0);
    assert!(unset.overdue.is_default());

    // `B`: the boost scales exactly with the operator's scale, and a scale
    // below the other terms' spread is raised to just above it (MAS-INV10,
    // MAS-INV28), so the boost still dominates and the earlier reset leads.
    let candidate = |name: &str| -> AccountCandidate {
        candidates_with_live_counts(
            &accounts()
                .into_iter()
                .filter(|account| account.name == name)
                .collect::<Vec<_>>(),
            &LiveSessionCounts::new(),
            &book().snapshots(),
        )
        .remove(0)
    };
    let zed = candidate("zed");
    let doubled = SelectionSettings::from_document(&document(
        "[credentials.selection.overdue-boost.agents.claude]\nscale = 5000\n",
    ))
    .weights_for(&AgentSoftware::Claude);
    assert_eq!(doubled.w_overdue, 5000.0);
    let base = overdue_boost(&zed, &shipped, now());
    assert!(
        base > 0.0 && base.is_finite(),
        "the default boost is a finite lift: {base}"
    );
    let scaled = overdue_boost(&zed, &doubled, now());
    assert!(
        (scaled - 2.0 * base).abs() < 1e-6 * scaled,
        "B 2500 -> 5000 doubles the boost: {base} -> {scaled}"
    );
    let tiny = SelectionSettings::from_document(&document(
        "[credentials.selection.overdue-boost.agents.claude]\nscale = 1\n",
    ));
    assert!(
        tiny.weights_for(&AgentSoftware::Claude).overdue_scale()
            > tiny.weights_for(&AgentSoftware::Claude).other_terms_spread(),
        "a B below the spread is raised above it"
    );
    assert_eq!(
        proxy_first("[credentials.selection.overdue-boost.agents.claude]\nscale = 1\n"),
        "zed",
        "a small B cannot stop the boost from dominating"
    );

    // An unusable table keeps the defaults at the proxy host (the earlier reset
    // still leads) and the launcher refuses, naming the key.
    let invalid = "[credentials.selection.overdue-boost.agents.claude]\ntime-constant = \"0s\"\n";
    assert_eq!(
        proxy_first(invalid),
        "zed",
        "the proxy host keeps the defaults"
    );
    let refusal = SelectionSettings::from_document(&document(invalid));
    assert!(refusal.overdue.is_default());
    let config: CredentialsConfig = toml::from_str(&format!(
        "[selection]\nmax-concurrent-per-account = 2\n{}",
        invalid.replace("credentials.selection.", "selection.")
    ))
    .expect("the layer parses");
    let error = config.overdue_boost_settings().expect_err("a zero time constant");
    assert!(
        error.to_string().contains("overdue-boost.agents.claude"),
        "{error}"
    );
    assert!(error.to_string().contains("above zero"), "{error}");

    // The launcher site, on a fixture anchored at the wall clock (the launcher
    // takes its time from it): the same documents, the same outcomes.
    let launcher_book = LimitBook::default();
    let wall = Utc::now().timestamp();
    for (name, reset_in_hours, used_percent) in [("zed", 40, 80), ("amy", 100, 10)] {
        let reset = (wall + reset_in_hours * HOUR).to_string();
        let utilization = format!("{:.2}", f64::from(used_percent) / 100.0);
        launcher_book.observe_headers(
            AgentSoftware::Claude,
            name,
            [
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                (
                    "anthropic-ratelimit-unified-7d-utilization",
                    utilization.as_str(),
                ),
                ("anthropic-ratelimit-unified-7d-reset", reset.as_str()),
            ],
            wall * 1000,
        );
    }
    let launcher = |selection: &'static str| {
        let launcher_book = &launcher_book;
        let home = &home;
        async move {
            // The launcher's configuration is read the real way: the document
            // is the user's configuration file, loaded by the function every
            // launch path builds its credentials configuration with.
            std::fs::write(
                home.path().join("config.toml"),
                format!("[credentials.selection]\nmax-concurrent-per-account = 2\n{selection}"),
            )
            .expect("write the configuration");
            let mut config =
                launcher_credentials_config().expect("the launcher's configuration loads");
            config.selection_strategy = SelectionStrategy::Balanced;
            config.storage_path = Some(home.path().join("credentials"));
            config.ah_home_override = Some(home.path().to_path_buf());
            let selected = select_credential_with_load(
                &config,
                &AgentSoftware::Claude,
                &accounts(),
                None,
                &LiveSessionCounts::new(),
                &launcher_book.snapshots(),
            )
            .await;
            selected.map(|selected| {
                let decided = matches!(
                    selected.reason,
                    LocalReason::Policy {
                        reset_ordering_decided: true,
                        ..
                    }
                );
                (selected.account.name, decided)
            })
        }
    };
    let (first, decided) = launcher(defaults).await.expect("defaults select");
    assert_eq!(
        (first.as_str(), decided),
        ("zed", true),
        "the shipped defaults at the launcher"
    );
    for (what, selection) in [
        ("N per agent", agent_n),
        ("N per account", account_n),
        ("τ per agent", agent_tau),
    ] {
        let (first, decided) = launcher(selection).await.expect(what);
        assert_eq!(
            (first.as_str(), decided),
            ("amy", false),
            "the launcher site, {what}"
        );
    }
    for (what, selection) in [
        ("another agent's N", other_agent),
        ("another account's N", other_account),
    ] {
        let (first, _) = launcher(selection).await.expect(what);
        assert_eq!(first, "zed", "the launcher site, {what}: unchanged");
    }
    let (first, _) = launcher("[credentials.selection.overdue-boost.agents.claude]\nscale = 1\n")
        .await
        .expect("small scale");
    assert_eq!(
        first, "zed",
        "a small B cannot stop the boost from dominating at the launcher"
    );
    let refused = launcher(invalid).await.expect_err("the launch is refused");
    assert!(
        format!("{refused:#}").contains("overdue-boost.agents.claude"),
        "the launcher names the key: {refused:#}"
    );
}
