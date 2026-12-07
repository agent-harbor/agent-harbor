// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One bad reading about one executor, account or the operator never aborts
//! the snapshot (FBAL-M2: "each missing input is reported under unknown
//! rather than guessed"). Errors are reserved for impossible structure on an
//! entity that contributes, and for invalid configuration. These tests feed
//! the model stale, unmeasured or drifted per-entity data and check that it
//! still answers, and how.
//!
//! No test doubles: the model is pure, so every test feeds it plain input
//! values (`support`) and reads its output.

mod support;

use ah_domain_types::executor_features::FeatureHealth;
use ah_fleet_balance::config::GIB;
use ah_fleet_balance::inference::window_sessions;
use ah_fleet_balance::inputs::{
    AccountSignal, AccountStatus, BalanceInputs, LimitWindow, ObservedFootprint,
};
use ah_fleet_balance::pools::RequirementClass;
use ah_fleet_balance::{BalanceConfig, BalanceModel};
use ah_rest_api_contract::fleet_balance::{
    BalanceState, FleetBalanceSnapshot, HostRoomStatus, OperatorVerdict, PoolBalance,
};
use chrono::Duration;
use serde_json::json;
use support::*;

fn model() -> BalanceModel {
    BalanceModel::new(BalanceConfig::default()).expect("default config is valid")
}

fn snapshot(i: &BalanceInputs) -> FleetBalanceSnapshot {
    model().snapshot(i, at()).expect("a snapshot, not an error")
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

/// B: an offline or unknown executor contributes nothing whatever its stale
/// measures say, so they are not validated.
#[test]
fn test_offline_executor_with_stale_measures_gives_a_snapshot() {
    for verdict in [HostRoomStatus::Offline, HostRoomStatus::Unknown] {
        let mut i = valid();
        let mut stale = executor("linux-9", verdict, linux_features(), ample(None), &[]);
        stale.measures.cores = 64.0;
        stale.measures.busy_cores = 70.0;
        stale.measures.memory_available_bytes = f64::NAN;
        i.executors.push(stale);
        let s = snapshot(&i);
        assert_eq!(s.total.unknown.executors, 1, "{verdict:?}");
        assert_eq!(pool(&s, "any").compute, 4.0, "{verdict:?}: linux-1 only");
    }
}

/// B: the windows of an account that contributes no inference (unknown,
/// signed out, exhausted) are not validated.
#[test]
fn test_non_contributing_account_with_bad_window_gives_a_snapshot() {
    let bad = LimitWindow {
        kind: "weekly".to_string(),
        used: 1.3,
        resets_at: at() + Duration::hours(3),
        burn_per_hour: f64::NAN,
        burn_per_session_per_hour: None,
        prior_burn_per_session_per_hour: 0.0,
    };
    for (name, verdict, status) in [
        ("unknown", AccountSignal::Unknown, AccountStatus::InRotation),
        ("signed-out", AccountSignal::Ok, AccountStatus::SignedOut),
        (
            "exhausted",
            AccountSignal::Exhausted { resets_at: None },
            AccountStatus::InRotation,
        ),
    ] {
        let mut i = valid();
        let mut a = account("b", verdict, 4, vec![bad.clone()]);
        a.status = status;
        i.accounts.push(a);
        let s = snapshot(&i);
        assert_eq!(s.total.inference, 4.0, "{name}: only account a");
        assert!(s.perishable.is_empty(), "{name}: {:?}", s.perishable);
    }
}

/// B: a session placed under `gpu.cuda ^1` keeps running after its executor
/// upgrades to 2.0.0; it counts in its pool's compute where it runs.
#[test]
fn test_running_session_after_version_drift_counts_in_its_pool() {
    let cuda1 = RequirementClass::new([req(json!({"feature": "gpu.cuda", "versionReq": "^1"}))]);
    let mut gpu = feature("gpu.cuda", json!({}));
    gpu.version = "2.0.0".to_string();
    let mut features = linux_features();
    features.push(gpu);
    let mut i = valid();
    i.executors.push(executor(
        "gpu-1",
        HostRoomStatus::Room,
        features,
        ample(Some(0)),
        &[(cuda1.clone(), 1)],
    ));
    i.work.push(work(cuda1.clone(), 1, 0));
    let s = snapshot(&i);
    let p = pool(&s, &cuda1.pool_id());
    assert_eq!(p.compute, 1.0);
    assert_eq!(p.backlog, Some(1.0));
}

/// C: membership of unknown and offline executors is structural, so they
/// count in their pools' `unknown.executors` whatever their features'
/// health reads.
#[test]
fn test_unknown_executor_counts_structurally_in_its_pool() {
    let mut unhealthy = mac_features();
    unhealthy[0].health = FeatureHealth::Unavailable {
        reason: "no heartbeat".into(),
    };
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = vec![
        executor(
            "mac-1",
            HostRoomStatus::Room,
            mac_features(),
            ample(Some(2)),
            &[],
        ),
        executor(
            "mac-2",
            HostRoomStatus::Offline,
            unhealthy,
            ample(Some(2)),
            &[],
        ),
    ];
    i.accounts = vec![capped_account("a", 10, at())];
    i.work = vec![work(macos(), 0, 3)];
    let s = snapshot(&i);
    let mac = pool(&s, "macos-arm64");
    assert_eq!(mac.unknown.executors, 1);
    assert_eq!(
        mac.state,
        BalanceState::Unknown,
        "1 of 2 macOS executors unknown"
    );
}

/// D: a measured footprint or burn that is zero, negative or not finite is
/// not measured: it falls back to the next tier, never an error and never
/// an unbounded window.
#[test]
fn test_unmeasured_footprint_and_burn_fall_back() {
    // An executor whose own median is broken uses the fleet median (2 cores
    // a session: 5.2 spare cores give 2), and a broken fleet median the
    // priors (1 core: 5).
    let busy = ah_fleet_balance::inputs::HostMeasures {
        cores: 16.0,
        busy_cores: 6.0,
        memory_total_bytes: 64.0 * GIB,
        memory_available_bytes: 64.0 * GIB,
        free_slots: None,
    };
    let fp = |cpu: f64| ObservedFootprint {
        sessions: 20,
        cpu_per_session: cpu,
        memory_per_session_bytes: GIB,
    };
    for (name, own, fleet, expected) in [
        ("own-zero", fp(0.0), Some(fp(2.0)), 2.0),
        ("own-negative", fp(-1.0), Some(fp(2.0)), 2.0),
        ("own-nan", fp(f64::NAN), Some(fp(2.0)), 2.0),
        (
            "own-and-fleet-broken",
            fp(f64::INFINITY),
            Some(fp(0.0)),
            5.0,
        ),
    ] {
        let mut i = inputs(operator(1.0, 30.0));
        let mut e = executor("e", HostRoomStatus::Room, vec![], busy, &[]);
        e.footprint = Some(own);
        i.executors = vec![e];
        i.fleet_footprint = fleet;
        i.accounts = vec![capped_account("a", 10, at())];
        i.work = vec![work(any(), 0, 1)];
        assert_eq!(snapshot(&i).total.compute, expected, "{name}");
    }

    // A 95%-used window with a measured burn of 0 uses the plan prior:
    // 0.05 / (0.05 × 5) = 0.2 sessions, not the account's cap.
    let window = |measured: Option<f64>| LimitWindow {
        kind: "five_hour".to_string(),
        used: 0.95,
        resets_at: at() + Duration::hours(5),
        burn_per_hour: 0.0,
        burn_per_session_per_hour: measured,
        prior_burn_per_session_per_hour: 0.05,
    };
    for measured in [Some(0.0), Some(-0.1), Some(f64::NAN), None] {
        let got = window_sessions(&window(measured), at(), 5.0).expect("valid window");
        assert!((got - 0.2).abs() < 1e-9, "{measured:?}: {got}");
    }
    let mut i = valid();
    i.accounts = vec![account("a", AccountSignal::Ok, 4, vec![window(Some(0.0))])];
    assert_eq!(snapshot(&i).total.inference, 0.2);
}

/// E: an unknown operator verdict needs no presence forecast.
#[test]
fn test_unknown_operator_needs_no_forecast() {
    let mut i = valid();
    i.operator.verdict = OperatorVerdict::Unknown;
    i.operator.presence_forecast = Vec::new();
    let s = snapshot(&i);
    assert_eq!(s.total.operator, None);
    assert_eq!(pool(&s, "any").state, BalanceState::Unknown);
    assert_eq!(s.total.unknown.operator, Some(1));
}
