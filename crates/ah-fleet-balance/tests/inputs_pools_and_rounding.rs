// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The balance model's input validation, requirement classes and pools, and
//! rounding, against `specs/Fleet-Balance/Balance-Model.md`: the latency
//! cap's demand, inputs that cannot be right, a window past its reset, pool
//! classes in the executor-features vocabulary, the reported pools, the
//! fleet-wide supplies rounded once, the per-pool unknown limit, and the
//! open deficit reading of a pool without executors.
//!
//! No test doubles: the model is pure, so every test feeds it plain input
//! values (`support`) and reads its output or its error.

mod support;

use ah_domain_types::executor_features::FeatureHealth;
use ah_fleet_balance::config::GIB;
use ah_fleet_balance::inference::account_sessions;
use ah_fleet_balance::inputs::{AccountSignal, BalanceInputs, ClassWork, LimitWindow};
use ah_fleet_balance::pools::RequirementClass;
use ah_fleet_balance::{BalanceConfig, BalanceModel, ModelError};
use ah_rest_api_contract::fleet_balance::{
    BalanceState, FleetBalanceSnapshot, HostRoomStatus, OperatorVerdict, PoolBalance,
};
use chrono::Duration;
use serde_json::json;
use support::*;

fn model() -> BalanceModel {
    BalanceModel::new(BalanceConfig::default()).expect("default config is valid")
}

fn pool<'a>(snapshot: &'a FleetBalanceSnapshot, id: &str) -> &'a PoolBalance {
    snapshot
        .pools
        .iter()
        .find(|p| p.pool == id)
        .unwrap_or_else(|| panic!("no pool {id} in {:?}", snapshot.pools))
}

fn pool_ids(snapshot: &FleetBalanceSnapshot) -> Vec<&str> {
    snapshot.pools.iter().map(|p| p.pool.as_str()).collect()
}

/// A valid fleet: one linux executor running 2 `any` sessions, one account,
/// some ready work.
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

/// The latency cap's demand is the running sessions plus every kind of work
/// waiting on the operator (Operator supply `O`; Backlog supply `B`), not
/// only the sessions in the inbox: (4 + 3 + 2 + 1) × 900 / 1800 = 5, where
/// the inbox alone would give (4 + 1) × 0.5 = 2.5.
#[test]
fn test_latency_cap_demand_counts_every_waiting_kind() {
    let mut i = valid();
    i.executors[0].running = [(any(), 4)].into_iter().collect();
    i.work = vec![ClassWork {
        waiting: waiting(3, 2, 1),
        ..work(any(), 4, 0)
    }];
    i.operator.verdict = OperatorVerdict::Overwhelmed;
    i.operator.present_latency_p50_seconds = Some(1800.0);
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(snapshot.total.operator, Some(5.0));
    assert_eq!(pool(&snapshot, "any").operator, Some(5.0));
}

fn input_error(i: &BalanceInputs) -> String {
    match model().snapshot(i, at()) {
        Err(ModelError::Input { field, detail }) => format!("{field}: {detail}"),
        other => panic!("expected an input error, got {other:?}"),
    }
}

/// Only duplicate ids (and an invalid configuration) are errors. Every bad
/// reading about one executor, account or the operator gives a snapshot:
/// the entity is reported under unknown, or its reading falls back
/// (`contributing_readings.rs`, `per_entity_readings.rs`).
#[test]
fn test_only_duplicate_ids_and_config_are_errors() {
    type Mutation = Box<dyn Fn(&mut BalanceInputs)>;
    let readings: Vec<(&str, Mutation)> = vec![
        (
            "nan-measure",
            Box::new(|i| i.executors[0].measures.busy_cores = f64::NAN),
        ),
        (
            "negative-cores",
            Box::new(|i| i.executors[0].measures.cores = -1.0),
        ),
        (
            "busy-above-cores",
            Box::new(|i| i.executors[0].measures.busy_cores = 100.0),
        ),
        (
            "available-above-total",
            Box::new(|i| i.executors[0].measures.memory_available_bytes = 1024.0 * GIB),
        ),
        (
            "used-above-one",
            Box::new(|i| i.accounts[0].windows[0].used = 1.2),
        ),
        (
            "negative-used",
            Box::new(|i| i.accounts[0].windows[0].used = -0.1),
        ),
        (
            "nan-used",
            Box::new(|i| i.accounts[0].windows[0].used = f64::NAN),
        ),
        (
            "zero-burn-prior",
            Box::new(|i| i.accounts[0].windows[0].prior_burn_per_session_per_hour = 0.0),
        ),
        (
            "infinite-account-burn",
            Box::new(|i| i.accounts[0].windows[0].burn_per_hour = f64::INFINITY),
        ),
        (
            "negative-latency",
            Box::new(|i| i.operator.present_latency_p50_seconds = Some(-1.0)),
        ),
        (
            "nan-observed-hours",
            Box::new(|i| i.operator.observed_present_hours = f64::NAN),
        ),
        (
            "forecast-not-a-probability",
            Box::new(|i| i.operator.presence_forecast[2] = 1.5),
        ),
        (
            "short-forecast",
            Box::new(|i| i.operator.presence_forecast.truncate(2)),
        ),
        (
            "running-in-unsatisfied-pool",
            Box::new(|i| {
                i.executors[0].running.insert(macos(), 1);
                i.work.push(work(macos(), 1, 0));
            }),
        ),
    ];
    for (name, mutate) in readings {
        let mut i = valid();
        mutate(&mut i);
        assert!(
            model().snapshot(&i, at()).is_ok(),
            "{name} must give a snapshot"
        );
    }
    // A forecast that cannot give `A_H` makes the operator unknown.
    let mut i = valid();
    i.operator.presence_forecast.truncate(2);
    let s = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(s.total.unknown.operator, Some(1));
    assert_eq!(s.operator.expect("block").verdict, OperatorVerdict::Unknown);

    let duplicates: Vec<(&str, Mutation, &str)> = vec![
        (
            "duplicate-executor",
            Box::new(|i| {
                let twin = i.executors[0].clone();
                i.executors.push(twin);
            }),
            "two executors named",
        ),
        (
            "duplicate-account",
            Box::new(|i| {
                let twin = i.accounts[0].clone();
                i.accounts.push(twin);
            }),
            "two accounts with id",
        ),
    ];
    for (name, mutate, expect) in duplicates {
        let mut i = valid();
        mutate(&mut i);
        let error = input_error(&i);
        assert!(
            error.contains(expect),
            "{name}: {error:?} does not mention {expect:?}"
        );
    }

    // An invalid configuration is refused when the model is made.
    let configs: Vec<(&str, BalanceConfig)> = vec![
        (
            "negative-tolerance",
            BalanceConfig {
                tolerance: -0.1,
                ..BalanceConfig::default()
            },
        ),
        (
            "unknown-limit-above-one",
            BalanceConfig {
                unknown_limit: 1.5,
                ..BalanceConfig::default()
            },
        ),
        (
            "zero-horizon",
            BalanceConfig {
                horizon: Duration::zero(),
                ..BalanceConfig::default()
            },
        ),
        (
            "negative-window",
            BalanceConfig {
                window: Duration::minutes(-1),
                ..BalanceConfig::default()
            },
        ),
    ];
    for (name, config) in configs {
        assert!(
            matches!(BalanceModel::new(config), Err(ModelError::Config { .. })),
            "{name} must be refused"
        );
    }
}

/// A window whose reset is past is unbounded whatever its stale `used`: the
/// account is limited by its cap, not 0 (Inference supply `I`: "After the
/// reset the account's capacity is unbounded until the next window binds").
#[test]
fn test_window_past_its_reset_is_unbounded_whatever_its_used() {
    let stale = LimitWindow {
        kind: "five_hour".to_string(),
        used: 1.0,
        resets_at: at() - Duration::minutes(10),
        burn_per_hour: 0.0,
        burn_per_session_per_hour: Some(0.05),
        prior_burn_per_session_per_hour: 0.05,
    };
    let a = account("a", AccountSignal::Ok, 7, vec![stale]);
    assert_eq!(account_sessions(&a, at(), 5.0).expect("valid"), 7.0);
}

/// Pool classes are the executor-features requirement vocabulary,
/// normalized: order, repetition and the spelling of a constraint list do
/// not change the class or its id, and the architecture comes from the
/// `os.*` feature's `arch` attribute.
#[test]
fn test_pool_ids_are_normalized() {
    let mac = req(json!({"feature": "os.macos", "attributes": {"arch": "aarch64"}}));
    let metal = req(json!({"feature": "gpu.metal"}));
    let a = RequirementClass::new([mac.clone(), metal.clone()]);
    let b = RequirementClass::new([metal.clone(), mac.clone(), metal.clone()]);
    assert_eq!(a, b);
    assert_eq!(a.pool_id(), "macos-arm64-gpu.metal");
    assert_eq!(b.pool_id(), a.pool_id());
    assert_eq!(a.label(), "macOS + gpu.metal");
    assert_eq!(macos().pool_id(), "macos-arm64", "aarch64 is written arm64");
    assert_eq!(macos().label(), "macOS");
    assert_eq!(RequirementClass::any().pool_id(), "any");
    assert_eq!(RequirementClass::new([]).pool_id(), "any");
    assert_eq!(class(&["gpu.cuda"]).pool_id(), "gpu.cuda");
    let x86 = RequirementClass::new([req(
        json!({"feature": "os.linux", "attributes": {"arch": "x86_64"}}),
    )]);
    assert_eq!(x86.pool_id(), "linux-x86_64");

    // The explicit constraint list in two orders is one class.
    let explicit = |order: [&str; 2]| {
        RequirementClass::new([req(json!({
            "name": "browser.automation",
            "attribute_constraints": order.iter().map(|k| json!({"equals": {"key": k, "value": true}})).collect::<Vec<_>>(),
        }))])
    };
    assert_eq!(
        explicit(["headed", "headless"]),
        explicit(["headless", "headed"])
    );
    assert_eq!(
        explicit(["headed", "headless"]).pool_id(),
        explicit(["headless", "headed"]).pool_id()
    );

    // What the readable part leaves out (a version range, another
    // attribute) is kept apart by a stable hash suffix.
    let v2 = RequirementClass::new([req(json!({"feature": "gpu.cuda", "versionReq": ">=2"}))]);
    let id = v2.pool_id();
    assert!(
        id.starts_with("gpu.cuda~") && id.len() == "gpu.cuda~".len() + 8,
        "{id}"
    );
    assert_ne!(id, class(&["gpu.cuda"]).pool_id());
    assert_eq!(id, v2.clone().pool_id(), "deterministic");
    let headed = explicit(["headed", "headless"]).pool_id();
    assert!(headed.starts_with("browser.automation~"), "{headed}");
}

/// An executor satisfies a pool through the domain matcher, and only with
/// an `Available` feature: an unavailable or degraded feature, another
/// architecture or an older version supplies nothing to the pool.
#[test]
fn test_pool_satisfaction_uses_the_domain_matcher_and_health() {
    let snapshot_with = |features| {
        let mut i = inputs(operator(1.0, 30.0));
        i.executors = vec![executor(
            "mac-1",
            HostRoomStatus::Room,
            features,
            ample(Some(3)),
            &[],
        )];
        i.accounts = vec![capped_account("a", 10, at())];
        i.work = vec![work(macos(), 0, 3)];
        model().snapshot(&i, at()).expect("snapshot")
    };
    let healthy = snapshot_with(mac_features());
    assert_eq!(pool(&healthy, "macos-arm64").compute, 3.0);

    let with_health = |health| {
        let mut f = mac_features();
        f[0].health = health;
        f
    };
    for (name, features) in [
        (
            "unavailable",
            with_health(FeatureHealth::Unavailable { reason: "x".into() }),
        ),
        (
            "degraded",
            with_health(FeatureHealth::Degraded { reason: "x".into() }),
        ),
        ("other-arch", vec![os("macos", "x86_64")]),
        ("other-os", linux_features()),
    ] {
        let s = snapshot_with(features);
        let mac = pool(&s, "macos-arm64");
        assert_eq!(mac.compute, 0.0, "{name}");
        assert_eq!(mac.state, BalanceState::Compute, "{name}");
        // The spare still counts once, in `any`.
        assert_eq!(pool(&s, "any").compute, 3.0, "{name}");
    }

    // The version range is the domain matcher's.
    let mut i = inputs(operator(1.0, 30.0));
    let v2 = RequirementClass::new([req(json!({"feature": "os.macos", "versionReq": ">=2"}))]);
    i.executors = vec![executor(
        "mac-1",
        HostRoomStatus::Room,
        mac_features(),
        ample(Some(3)),
        &[],
    )];
    i.accounts = vec![capped_account("a", 10, at())];
    i.work = vec![work(v2.clone(), 0, 3)];
    let s = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(pool(&s, &v2.pool_id()).compute, 0.0);
}

/// A pool with only waiting work is reported, so `total.waiting_on_operator`
/// stays the pools' sum (the contract checker's invariant and the schema's
/// `fleet.work` rule). With no supply at all its state is `balanced`.
#[test]
fn test_pool_with_only_waiting_work_is_reported() {
    let mut i = valid();
    i.work.push(ClassWork {
        waiting: waiting(2, 1, 0),
        ..work(class(&["gpu.cuda"]), 0, 0)
    });
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(pool_ids(&snapshot), vec!["any", "gpu.cuda"]);
    let gpu = pool(&snapshot, "gpu.cuda");
    assert_eq!(gpu.waiting_on_operator, waiting(2, 1, 0));
    assert_eq!(
        (gpu.compute, gpu.inference, gpu.backlog),
        (0.0, 0.0, Some(0.0))
    );
    assert_eq!(gpu.state, BalanceState::Balanced);
    assert_eq!(gpu.deficit_sessions, None);
    assert_eq!(snapshot.total.waiting_on_operator, waiting(2, 1, 0));
    assert_eq!(snapshot.fleet.work.waiting_on_operator, 3);
}

/// Inference and operator supply are rounded once and then split, so the
/// total is the fleet-wide supply exactly: three pools sharing `O = 10`
/// get 3.33, 3.33 and 3.34, not 3.33 three times (9.99).
#[test]
fn test_fleet_wide_supplies_are_rounded_once_before_the_split() {
    let mut i = inputs(operator(1.0, 10.0));
    i.accounts = vec![capped_account("a", 10, at())];
    i.work = vec![
        work(any(), 0, 1),
        work(class(&["gpu.cuda"]), 0, 1),
        work(class(&["gpu.rocm"]), 0, 1),
    ];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    let operators: Vec<f64> = snapshot.pools.iter().filter_map(|p| p.operator).collect();
    let inference: Vec<f64> = snapshot.pools.iter().map(|p| p.inference).collect();
    assert_eq!(snapshot.total.operator, Some(10.0));
    assert_eq!(snapshot.total.inference, 10.0);
    let sum = |v: &[f64]| (v.iter().sum::<f64>() * 100.0).round() / 100.0;
    assert_eq!(sum(&operators), 10.0, "{operators:?}");
    assert_eq!(sum(&inference), 10.0, "{inference:?}");
    let mut sorted = operators.clone();
    sorted.sort_by(f64::total_cmp);
    assert_eq!(sorted, vec![3.33, 3.33, 3.34]);
}

/// The unknown-limit denominator of executors is per pool: 1 of the 2 macOS
/// executors unknown makes macOS unknown, while 1 of 10 in `any` does not.
#[test]
fn test_unknown_limit_is_per_pool() {
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = (0..8)
        .map(|k| {
            executor(
                &format!("linux-{k}"),
                HostRoomStatus::Room,
                linux_features(),
                ample(Some(1)),
                &[],
            )
        })
        .collect();
    i.executors.push(executor(
        "mac-1",
        HostRoomStatus::Room,
        mac_features(),
        ample(Some(1)),
        &[],
    ));
    i.executors.push(executor(
        "mac-2",
        HostRoomStatus::Unknown,
        mac_features(),
        ample(Some(1)),
        &[],
    ));
    i.accounts = vec![capped_account("a", 10, at())];
    i.work = vec![work(any(), 0, 4), work(macos(), 0, 2)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    let mac = pool(&snapshot, "macos-arm64");
    assert_eq!(mac.unknown.executors, 1);
    assert_eq!(mac.state, BalanceState::Unknown);
    let any_pool = pool(&snapshot, "any");
    assert_eq!(any_pool.unknown.executors, 1);
    assert_ne!(any_pool.state, BalanceState::Unknown);
}

/// The open reading of "a compute deficit of the whole demand" (Capacity
/// pools): 10 ready macOS items, no macOS executor, the pool's inference 4.
/// The general rule of Snapshot additions gives the next resource minus the
/// throughput, 4; the whole-demand reading would give 10. The model keeps
/// the general rule until the spec settles it.
#[test]
fn test_pool_without_executor_deficit_follows_the_general_rule() {
    let mut i = inputs(operator(1.0, 100.0));
    i.accounts = vec![capped_account("a", 4, at())];
    i.work = vec![work(macos(), 0, 10)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    let mac = pool(&snapshot, "macos-arm64");
    assert_eq!(
        (mac.compute, mac.inference, mac.backlog),
        (0.0, 4.0, Some(10.0))
    );
    assert_eq!(mac.state, BalanceState::Compute);
    assert_eq!(
        mac.deficit_sessions,
        Some(4.0),
        "the general rule, not the whole demand 10"
    );
}
