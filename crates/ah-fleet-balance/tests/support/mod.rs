// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Builders for synthetic model inputs, shared by the test files.
//!
//! These are plain constructors of the model's input structs, not doubles:
//! the model is pure, so its tests feed it values and read its output.

#![allow(dead_code)]

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope, RequiredFeature,
};

use ah_fleet_balance::config::GIB;
use ah_fleet_balance::inputs::{
    AccountInput, AccountSignal, AccountStatus, AttentionSignals, BalanceInputs, ClassWork,
    ExecutorInput, HostMeasures, LimitWindow, OperatorInput,
};
use ah_fleet_balance::pools::RequirementClass;
use ah_rest_api_contract::fleet_balance::{
    ExecutorOwnership, HostRoomStatus, OperatorVerdict, WaitingOnOperator,
};
use chrono::{DateTime, Duration, TimeZone, Utc};

/// The fixtures' clock: 2026-11-09T10:15:00Z.
pub fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 9, 10, 15, 0).single().expect("valid time")
}

/// A time on the fixtures' day.
pub fn time(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 9, hour, minute, 0).single().expect("valid time")
}

pub fn any() -> RequirementClass {
    RequirementClass::any()
}

/// A requirement in the SDK's short form (`{"feature": ..., "attributes":
/// {...}}`), parsed by the domain type itself.
pub fn req(json: serde_json::Value) -> RequiredFeature {
    serde_json::from_value(json).expect("valid requirement")
}

/// The fixtures' macOS class: `os.macos` on `aarch64`.
pub fn macos() -> RequirementClass {
    RequirementClass::new([req(serde_json::json!({
        "feature": "os.macos", "attributes": {"arch": "aarch64"}
    }))])
}

/// A class requiring the bare features `names`.
pub fn class(names: &[&str]) -> RequirementClass {
    RequirementClass::new(names.iter().map(|n| req(serde_json::json!({"feature": n}))))
}

/// An advertised feature, `Available`, version 1.0.0.
pub fn feature(name: &str, attributes: serde_json::Value) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("valid feature name"),
        version: "1.0.0".to_string(),
        attributes: attributes
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// An `os.<os>` feature reporting `arch`.
pub fn os(os: &str, arch: &str) -> FeatureDescriptor {
    feature(&format!("os.{os}"), serde_json::json!({ "arch": arch }))
}

pub fn mac_features() -> Vec<FeatureDescriptor> {
    vec![os("macos", "aarch64")]
}

pub fn linux_features() -> Vec<FeatureDescriptor> {
    vec![os("linux", "x86_64")]
}

/// Measures with ample CPU and memory, so `free_slots` alone decides the
/// spare (when set).
pub fn ample(free_slots: Option<u32>) -> HostMeasures {
    HostMeasures {
        cores: 64.0,
        busy_cores: 0.0,
        memory_total_bytes: 512.0 * GIB,
        memory_available_bytes: 512.0 * GIB,
        free_slots,
    }
}

/// An owned executor with no footprint of its own (priors apply).
pub fn executor(
    name: &str,
    verdict: HostRoomStatus,
    offered: Vec<FeatureDescriptor>,
    measures: HostMeasures,
    running: &[(RequirementClass, u32)],
) -> ExecutorInput {
    ExecutorInput {
        name: name.to_string(),
        verdict,
        ownership: ExecutorOwnership::Owned,
        features: offered,
        measures,
        footprint: None,
        running: running.iter().cloned().collect::<BTreeMap<_, _>>(),
        idle_since: None,
        auto_stop_at: None,
    }
}

/// A window with plenty of quota that projects nothing unused: the
/// account's own burn uses the rest before the reset.
pub fn roomy_window(now: DateTime<Utc>) -> LimitWindow {
    LimitWindow {
        kind: "five_hour".to_string(),
        used: 0.1,
        resets_at: now + Duration::hours(5),
        burn_per_hour: 0.2,
        burn_per_session_per_hour: Some(0.01),
        prior_burn_per_session_per_hour: 0.05,
    }
}

pub fn account(
    id: &str,
    verdict: AccountSignal,
    max_concurrent: u32,
    windows: Vec<LimitWindow>,
) -> AccountInput {
    AccountInput {
        account: id.to_string(),
        status: AccountStatus::InRotation,
        verdict,
        max_concurrent,
        windows,
    }
}

/// An `ok` account whose cap alone decides its sessions.
pub fn capped_account(id: &str, max_concurrent: u32, now: DateTime<Utc>) -> AccountInput {
    account(
        id,
        AccountSignal::Ok,
        max_concurrent,
        vec![roomy_window(now)],
    )
}

/// A present operator with measured attention `a` and `A_present`, over a
/// fully present 5-hour forecast.
pub fn operator(a: f64, a_present: f64) -> OperatorInput {
    OperatorInput {
        source_present: true,
        verdict: OperatorVerdict::Ok,
        observed_present_hours: 50.0,
        attention: AttentionSignals::Measured {
            attention_per_session_minutes: a,
            attention_per_present_hour_minutes: a_present,
        },
        presence_forecast: vec![1.0; 5],
        present_latency_p50_seconds: Some(410.0),
        oldest_wait_seconds: Some(1260.0),
        away_until: None,
    }
}

pub fn work(class: RequirementClass, running: u32, ready: u32) -> ClassWork {
    ClassWork {
        class,
        running,
        ready,
        waiting: WaitingOnOperator::default(),
    }
}

pub fn waiting(specs: u32, plans: u32, inbox: u32) -> WaitingOnOperator {
    WaitingOnOperator {
        specs,
        plans,
        initiatives: 0,
        inbox,
        issues: 0,
    }
}

/// Inputs with nothing but the operator: add executors, accounts and work.
pub fn inputs(operator: OperatorInput) -> BalanceInputs {
    BalanceInputs {
        executors: Vec::new(),
        fleet_footprint: None,
        accounts: Vec::new(),
        work: Vec::new(),
        ready_work_known: true,
        operator,
    }
}
