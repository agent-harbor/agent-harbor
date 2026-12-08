// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bad readings about entities that contribute (a room executor, an account
//! in rotation, the operator) are reported under unknown or fall back to the
//! priors; they never abort the snapshot. Only an invalid configuration and
//! duplicate ids are errors. Also: pool ids depend only on their own class,
//! and feature health gates only where a room or ok executor's spare goes.
//!
//! No test doubles: the model is pure, so every test feeds it plain input
//! values (`support`) and reads its output.

mod support;

use ah_domain_types::executor_features::FeatureHealth;
use ah_fleet_balance::inputs::{AccountSignal, AttentionSignals, BalanceInputs, LimitWindow};
use ah_fleet_balance::pools::RequirementClass;
use ah_fleet_balance::{BalanceConfig, BalanceModel};
use ah_rest_api_contract::fleet_balance::{
    AccountVerdict, BalanceState, FleetBalanceSnapshot, HostRoomStatus, OperatorBasis, PoolBalance,
};
use chrono::Duration;
use serde_json::json;
use support::*;

fn snapshot(i: &BalanceInputs) -> FleetBalanceSnapshot {
    BalanceModel::new(BalanceConfig::default())
        .expect("default config is valid")
        .snapshot(i, at())
        .expect("a snapshot, not an error")
}

fn pool<'a>(snapshot: &'a FleetBalanceSnapshot, id: &str) -> &'a PoolBalance {
    snapshot
        .pools
        .iter()
        .find(|p| p.pool == id)
        .unwrap_or_else(|| panic!("no pool {id} in {:?}", snapshot.pools))
}

fn valid() -> BalanceInputs {
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = vec![executor(
        "linux-1",
        HostRoomStatus::Room,
        linux_features(),
        ample(Some(2)),
        &[(any(), 2)],
    )];
    i.accounts = vec![capped_account("a", 4, at())];
    i.work = vec![work(any(), 2, 3)];
    i
}

fn arm64_literal() -> RequirementClass {
    RequirementClass::new([req(
        json!({"feature": "os.macos", "attributes": {"arch": "arm64"}}),
    )])
}

/// 1: a pool id depends only on its own class. The canonical `aarch64` class
/// is `macos-arm64` alone and next to a literal `arm64` class; the literal
/// and whitespace spellings always carry their own stable suffix, and the
/// readable part spells only canonical values, so theirs is `macos~…`.
#[test]
fn test_pool_id_depends_only_on_its_class() {
    assert_eq!(macos().pool_id(), "macos-arm64");
    let arm64 = arm64_literal().pool_id();
    assert!(
        arm64.starts_with("macos~") && arm64.len() == "macos~".len() + 8,
        "{arm64}"
    );
    assert_eq!(arm64, arm64_literal().pool_id(), "stable");
    let spaced = RequirementClass::new([req(
        json!({"feature": "os.macos", "attributes": {"arch": " aarch64"}}),
    )])
    .pool_id();
    assert!(spaced.starts_with("macos~") && spaced != arm64, "{spaced}");

    let mut alone = valid();
    alone.work.push(work(macos(), 0, 1));
    let mut both = alone.clone();
    both.work.push(work(arm64_literal(), 0, 2));
    let ids = |s: &FleetBalanceSnapshot| s.pools.iter().map(|p| p.pool.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&snapshot(&alone)), vec!["any", "macos-arm64"]);
    let mut expected = vec!["any".to_string(), "macos-arm64".to_string(), arm64.clone()];
    expected[1..].sort();
    assert_eq!(ids(&snapshot(&both)), expected);
    assert_eq!(pool(&snapshot(&both), "macos-arm64").backlog, Some(1.0));
    assert_eq!(pool(&snapshot(&both), &arm64).backlog, Some(2.0));
}

/// 2: a room executor with impossible measures is reported as unknown.
#[test]
fn test_impossible_executor_measures_count_as_unknown() {
    for (name, mutate) in [
        (
            "busy-above-cores",
            (|m: &mut ah_fleet_balance::inputs::HostMeasures| {
                m.cores = 64.0;
                m.busy_cores = 64.5;
            }) as fn(&mut _),
        ),
        ("available-above-total", |m| {
            m.memory_available_bytes = m.memory_total_bytes * 2.0
        }),
        ("nan", |m| m.busy_cores = f64::NAN),
    ] {
        let mut i = valid();
        let mut bad = executor(
            "linux-2",
            HostRoomStatus::Room,
            linux_features(),
            ample(Some(5)),
            &[],
        );
        mutate(&mut bad.measures);
        i.executors.push(bad);
        let s = snapshot(&i);
        assert_eq!(s.total.compute, 4.0, "{name}: linux-1 only");
        assert_eq!(s.total.unknown.executors, 1, "{name}");
        assert_eq!(pool(&s, "any").unknown.executors, 1, "{name}");
        assert_eq!(s.fleet.machines.unknown, 1, "{name}");
        assert_eq!(s.fleet.machines.room, 1, "{name}");
    }
}

/// 2: over-limit utilisation is real; `used` is clamped to [0, 1].
#[test]
fn test_over_limit_utilisation_is_clamped() {
    let mut i = valid();
    i.accounts[0].windows[0].used = 1.02;
    let s = snapshot(&i);
    assert_eq!(s.total.inference, 0.0, "nothing remains in the window");
    assert_eq!(s.total.unknown.accounts, 0);
}

/// 2: a contributing account whose plan has no positive prior and no usable
/// measured burn cannot be converted to sessions: it is unknown.
#[test]
fn test_account_without_any_burn_is_unknown() {
    let mut i = valid();
    let window = LimitWindow {
        kind: "weekly".to_string(),
        used: 0.2,
        resets_at: at() + Duration::hours(30),
        burn_per_hour: 0.0,
        burn_per_session_per_hour: None,
        prior_burn_per_session_per_hour: 0.0,
    };
    i.accounts.push(account("b", AccountSignal::Ok, 4, vec![window]));
    let s = snapshot(&i);
    assert_eq!(s.total.unknown.accounts, 1);
    assert_eq!(s.total.inference, 4.0, "account a only");
    let rows = s.accounts.as_ref().expect("account rows");
    let b = rows.iter().find(|r| r.account == "b").expect("row b");
    assert_eq!((b.sessions, b.verdict), (0.0, AccountVerdict::Unknown));
}

/// 2: operator signals that are NaN or negative fall back to the priors.
#[test]
fn test_invalid_operator_signals_fall_back_to_priors() {
    let mut i = valid();
    i.operator.attention = AttentionSignals::Measured {
        attention_per_session_minutes: f64::NAN,
        attention_per_present_hour_minutes: 30.0,
    };
    let s = snapshot(&i);
    let block = s.operator.as_ref().expect("operator block");
    assert_eq!(block.basis, OperatorBasis::Priors);
    assert_eq!(s.total.operator, Some(13.33), "40 / 3");

    let mut i = valid();
    i.operator.observed_present_hours = -1.0;
    assert_eq!(
        snapshot(&i).operator.expect("block").basis,
        OperatorBasis::Priors
    );
}

/// 3: membership is structural for every verdict; health gates only where
/// a room or ok executor's spare goes. Three room Macs whose `os.macos` is
/// degraded plus one offline Mac: 1 of 4 unknown, not above the limit.
#[test]
fn test_health_gates_only_spare() {
    let mut degraded = mac_features();
    degraded[0].health = FeatureHealth::Degraded {
        reason: "slow".into(),
    };
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = (1..=3)
        .map(|k| {
            executor(
                &format!("mac-{k}"),
                HostRoomStatus::Room,
                degraded.clone(),
                ample(Some(1)),
                &[],
            )
        })
        .collect();
    i.executors.push(executor(
        "mac-4",
        HostRoomStatus::Offline,
        mac_features(),
        ample(Some(1)),
        &[],
    ));
    i.accounts = vec![capped_account("a", 10, at())];
    i.work = vec![work(macos(), 0, 3)];
    let s = snapshot(&i);
    let mac = pool(&s, "macos-arm64");
    assert_eq!(mac.unknown.executors, 1);
    assert_ne!(
        mac.state,
        BalanceState::Unknown,
        "1 of 4 is below the limit"
    );
    assert_eq!(mac.compute, 0.0, "degraded features take no new work");
    assert_eq!(
        pool(&s, "any").compute,
        3.0,
        "their spare counts once, in any"
    );
}
