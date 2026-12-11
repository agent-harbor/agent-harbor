// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The balance model against `specs/Fleet-Balance/Balance-Model.md`
//! (FBAL-M1): the four supplies over synthetic verdicts, footprints and
//! windows; capacity pools; the binding resource, the state and its
//! hysteresis under a test clock; perishable surplus; and the snapshot's
//! totals and fleet rows.
//!
//! No test doubles: the model is pure, so every test feeds it plain input
//! values (`support`) and reads its output. The clock is the `now` each
//! snapshot is computed at.

mod support;

use std::collections::BTreeSet;

use ah_fleet_balance::compute::{
    Footprint, FootprintSource, HostThresholds, executor_compute, resolve_footprint, spare_sessions,
};
use ah_fleet_balance::config::{FootprintConfig, GIB, OperatorConfig};
use ah_fleet_balance::inference::{account_sessions, window_sessions};
use ah_fleet_balance::inputs::{
    AccountSignal, AccountStatus, AttentionSignals, ClassWork, HostMeasures, LimitWindow,
    ObservedFootprint,
};
use ah_fleet_balance::operator::operator_supply;
use ah_fleet_balance::state::{
    Resource, StateHysteresis, Supplies, classify, deficit_sessions, state_of,
};
use ah_fleet_balance::{BalanceConfig, BalanceModel};
use ah_rest_api_contract::fleet_balance::{
    BalanceState, ExecutorOwnership, FleetBalanceSnapshot, HostRoomStatus, OperatorBasis,
    OperatorVerdict, PerishableSurplus, PoolBalance, RentedOwnership,
};
use chrono::Duration;
use support::*;

const THRESHOLDS: HostThresholds = HostThresholds {
    min_headroom: 0.30,
    full_memory: 0.1,
};

fn pool<'a>(snapshot: &'a FleetBalanceSnapshot, id: &str) -> &'a PoolBalance {
    snapshot
        .pools
        .iter()
        .find(|p| p.pool == id)
        .unwrap_or_else(|| panic!("no pool {id} in {:?}", snapshot.pools))
}

fn model() -> BalanceModel {
    BalanceModel::new(BalanceConfig::default()).expect("default config is valid")
}

fn measures(cores: f64, busy: f64, total_gib: f64, available_gib: f64) -> HostMeasures {
    HostMeasures {
        cores,
        busy_cores: busy,
        memory_total_bytes: total_gib * GIB,
        memory_available_bytes: available_gib * GIB,
        free_slots: None,
    }
}

fn observed(sessions: u32, cpu: f64, memory_gib: f64) -> ObservedFootprint {
    ObservedFootprint {
        sessions,
        cpu_per_session: cpu,
        memory_per_session_bytes: memory_gib * GIB,
    }
}

fn window(used: f64, burn_per_session: f64, resets_in_hours: i64) -> LimitWindow {
    LimitWindow {
        kind: "weekly".to_string(),
        used,
        resets_at: at() + Duration::hours(resets_in_hours),
        burn_per_hour: 0.0,
        burn_per_session_per_hour: Some(burn_per_session),
        prior_burn_per_session_per_hour: 1.0,
    }
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < 1e-9 || (actual.is_infinite() && expected.is_infinite())
}

/// `C`, `I` and `B` over synthetic verdicts, footprints and windows
/// (Balance-Model.md, Testing Strategy, Supplies).
#[test]
fn test_supplies_over_synthetic_inputs() {
    let priors = FootprintConfig::default();
    let prior = resolve_footprint(None, None, &priors);

    // --- Compute: spare sessions by CPU, memory and free slots. ---
    // (name, measures, footprint, expected spare)
    let one_core = Footprint {
        cpu_per_session: 1.0,
        memory_per_session_bytes: 4.0 * GIB,
        source: FootprintSource::Prior,
    };
    let cases: Vec<(&str, HostMeasures, Footprint, u32)> = vec![
        // 16 × 0.7 − 6 = 5.2 spare cores → 5; memory 64 − 6.4 floor → 14.
        ("cpu-bound", measures(16.0, 6.0, 64.0, 64.0), one_core, 5),
        // Memory: 16 available − 3.2 floor = 12.8 GiB → 3 sessions of 4 GiB.
        ("memory-bound", measures(32.0, 0.0, 32.0, 16.0), one_core, 3),
        // Busy beyond the headroom share: no spare, never negative.
        (
            "busy-past-headroom",
            measures(8.0, 7.0, 64.0, 64.0),
            one_core,
            0,
        ),
        // Below the full memory floor: no spare.
        (
            "memory-under-floor",
            measures(32.0, 0.0, 64.0, 6.0),
            one_core,
            0,
        ),
        // A configured cap bounds the spare.
        (
            "free-slots",
            HostMeasures {
                free_slots: Some(2),
                ..measures(32.0, 0.0, 64.0, 64.0)
            },
            one_core,
            2,
        ),
        // A heavier footprint halves the CPU bound: 22.4 − 2 = 20.4 / 2 → 10.
        (
            "heavy-footprint",
            measures(32.0, 2.0, 256.0, 256.0),
            Footprint {
                cpu_per_session: 2.0,
                ..one_core
            },
            10,
        ),
    ];
    for (name, m, footprint, expected) in cases {
        assert_eq!(
            spare_sessions(&m, &footprint, &THRESHOLDS),
            expected,
            "{name}"
        );
    }

    // --- Compute: by verdict. C_executor = running + spare. ---
    let busy = measures(16.0, 6.0, 64.0, 64.0); // 5 spare with the priors
    // (verdict, expected C_executor or None)
    let verdicts = [
        (HostRoomStatus::Room, Some(2 + 5)),
        (HostRoomStatus::Ok, Some(2 + 5)),
        (HostRoomStatus::Full, Some(2)),
        (HostRoomStatus::Unknown, None),
        (HostRoomStatus::Offline, None),
    ];
    for (verdict, expected) in verdicts {
        let e = executor("e", verdict, vec![], busy, &[(any(), 2)]);
        let got = executor_compute(&e, None, &priors, &THRESHOLDS).map(|c| c.sessions());
        assert_eq!(got, expected, "{verdict:?}");
    }

    // --- Compute: the footprint fallbacks. ---
    // (name, own, fleet, expected source, expected cpu)
    let fallbacks = [
        (
            "own-five-sessions",
            Some(observed(5, 2.0, 8.0)),
            Some(observed(50, 1.5, 6.0)),
            FootprintSource::Executor,
            2.0,
        ),
        (
            "own-four-sessions",
            Some(observed(4, 2.0, 8.0)),
            Some(observed(50, 1.5, 6.0)),
            FootprintSource::Fleet,
            1.5,
        ),
        (
            "no-own",
            None,
            Some(observed(5, 1.5, 6.0)),
            FootprintSource::Fleet,
            1.5,
        ),
        (
            "fleet-too-few",
            Some(observed(4, 2.0, 8.0)),
            Some(observed(4, 1.5, 6.0)),
            FootprintSource::Prior,
            1.0,
        ),
        ("nothing", None, None, FootprintSource::Prior, 1.0),
    ];
    for (name, own, fleet, source, cpu) in fallbacks {
        let footprint = resolve_footprint(own.as_ref(), fleet.as_ref(), &priors);
        assert_eq!(footprint.source, source, "{name}");
        assert!(
            close(footprint.cpu_per_session, cpu),
            "{name}: {footprint:?}"
        );
    }
    assert!(close(prior.cpu_per_session, 1.0));
    assert!(close(prior.memory_per_session_bytes, 4.0 * GIB));
    // The fallback reaches the supply: with the fleet's 1.5 cores, 5.2 spare
    // cores give 3 sessions, not the priors' 5.
    let mut e = executor("e", HostRoomStatus::Room, vec![], busy, &[]);
    e.footprint = Some(observed(4, 2.0, 1.0));
    let fleet = observed(30, 1.5, 1.0);
    assert_eq!(
        executor_compute(&e, Some(&fleet), &priors, &THRESHOLDS).map(|c| c.spare),
        Some(3)
    );

    // --- Inference: windows and accounts. H = 5 hours. ---
    // (name, window, expected sessions_w)
    let windows = [
        // 0.5 remaining / (0.02 × min(5, 10)) = 5.
        ("resets-after-horizon", window(0.5, 0.02, 10), 5.0),
        // Resetting inside the horizon limits only the 2 hours to the reset.
        ("resets-inside-horizon", window(0.5, 0.02, 2), 12.5),
        // At its cap: nothing.
        ("used-up", window(1.0, 0.02, 2), 0.0),
        // Already past its reset: no longer limits.
        ("past-reset", window(0.5, 0.02, -1), f64::INFINITY),
    ];
    for (name, w, expected) in windows {
        let got = window_sessions(&w, at(), 5.0).expect(name);
        assert!(close(got, expected), "{name}: {got} != {expected}");
    }
    let prior_only = LimitWindow {
        burn_per_session_per_hour: None,
        prior_burn_per_session_per_hour: 0.05,
        ..window(0.5, 0.02, 10)
    };
    assert!(
        close(window_sessions(&prior_only, at(), 5.0).expect("prior"), 2.0),
        "the plan prior applies"
    );

    // (name, account, expected I_account)
    let two_windows = vec![window(0.5, 0.02, 10), window(0.5, 0.02, 2)];
    let accounts = [
        (
            "tightest-window",
            account("a", AccountSignal::Ok, 100, two_windows.clone()),
            5.0,
        ),
        (
            "per-account-cap",
            account("a", AccountSignal::Surplus, 3, two_windows.clone()),
            3.0,
        ),
        (
            "no-windows",
            account("a", AccountSignal::Ok, 4, Vec::new()),
            4.0,
        ),
        (
            "exhausted",
            account(
                "a",
                AccountSignal::Exhausted {
                    resets_at: Some(time(14, 10)),
                },
                100,
                two_windows.clone(),
            ),
            0.0,
        ),
        (
            "unknown",
            account("a", AccountSignal::Unknown, 100, two_windows.clone()),
            0.0,
        ),
        (
            "signed-out",
            {
                let mut a = account("a", AccountSignal::Ok, 100, two_windows.clone());
                a.status = AccountStatus::SignedOut;
                a
            },
            0.0,
        ),
    ];
    for (name, a, expected) in accounts {
        let got = account_sessions(&a, at(), 5.0).expect(name);
        assert!(close(got, expected), "{name}: {got} != {expected}");
    }

    // --- The supplies in a snapshot: C, I and B of one pool, the unknown
    // executor and the exhausted and unknown accounts contributing nothing.
    let mut i = inputs(operator(1.0, 100.0));
    i.executors = vec![
        executor("room", HostRoomStatus::Room, vec![], busy, &[(any(), 2)]),
        executor("full", HostRoomStatus::Full, vec![], busy, &[(any(), 3)]),
        executor(
            "unknown",
            HostRoomStatus::Unknown,
            vec![],
            busy,
            &[(any(), 1)],
        ),
    ];
    i.accounts = vec![
        account("ok", AccountSignal::Ok, 100, vec![window(0.5, 0.02, 10)]),
        account(
            "exhausted",
            AccountSignal::Exhausted { resets_at: None },
            100,
            Vec::new(),
        ),
        account("unknown", AccountSignal::Unknown, 100, Vec::new()),
    ];
    i.work = vec![work(any(), 6, 4)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    let any_pool = pool(&snapshot, "any");
    assert_eq!(
        any_pool.compute,
        2.0 + 5.0 + 3.0,
        "room 2+5, full 3, unknown nothing"
    );
    assert_eq!(any_pool.inference, 5.0, "only the ok account");
    assert_eq!(any_pool.backlog, Some(10.0), "B = running + ready");
    assert_eq!(any_pool.unknown.executors, 1);
    assert_eq!(any_pool.unknown.accounts, 1);
    let rows = snapshot.executors.as_ref().expect("executor rows");
    assert_eq!(
        rows.iter().map(|r| r.sessions).collect::<Vec<_>>(),
        vec![7.0, 3.0, 0.0]
    );
}

fn operator_case(
    verdict: OperatorVerdict,
    a: f64,
    a_present: f64,
    forecast: Vec<f64>,
    p50: Option<f64>,
) -> ah_fleet_balance::inputs::OperatorInput {
    let mut input = operator(a, a_present);
    input.verdict = verdict;
    input.presence_forecast = forecast;
    input.present_latency_p50_seconds = p50;
    input
}

/// `O` over synthetic attention, presence and latency (Balance-Model.md,
/// Testing Strategy, Operator supply).
#[test]
fn test_operator_supply_over_synthetic_signals() {
    let config = OperatorConfig::default();
    let present = vec![1.0; 5];
    // (name, input, demand, expected O, expected A_H, capped)
    let cases = [
        // A_H / a = 30.8 / 1.2.
        (
            "fit",
            operator_case(OperatorVerdict::Ok, 1.2, 30.8, present.clone(), None),
            0.0,
            Some(30.8 / 1.2),
            30.8,
            false,
        ),
        // A horizon over the night: present 2 of 5 hours.
        (
            "night",
            operator_case(
                OperatorVerdict::Ok,
                1.2,
                30.8,
                vec![1.0, 1.0, 0.0, 0.0, 0.0],
                None,
            ),
            0.0,
            Some(30.8 * 2.0 / 5.0 / 1.2),
            30.8 * 2.0 / 5.0,
            false,
        ),
        // Overwhelmed: min(9.6 / 4.8 = 2, (3 + 0) × 900 / 2700 = 1).
        (
            "latency-cap",
            operator_case(
                OperatorVerdict::Overwhelmed,
                4.8,
                9.6,
                present.clone(),
                Some(2700.0),
            ),
            3.0,
            Some(1.0),
            9.6,
            false,
        ),
        // The cap only lowers: 12 × 900 / 2280 = 4.7 is above the fit 2.
        (
            "latency-cap-above-fit",
            operator_case(
                OperatorVerdict::Overwhelmed,
                4.8,
                9.6,
                present.clone(),
                Some(2280.0),
            ),
            12.0,
            Some(2.0),
            9.6,
            false,
        ),
        // Overwhelmed without a latency median: no cap to apply.
        (
            "overwhelmed-no-median",
            operator_case(
                OperatorVerdict::Overwhelmed,
                4.8,
                9.6,
                present.clone(),
                None,
            ),
            3.0,
            Some(2.0),
            9.6,
            false,
        ),
        // The same signals while ok: no cap.
        (
            "ok-ignores-latency",
            operator_case(OperatorVerdict::Ok, 4.8, 9.6, present.clone(), Some(2700.0)),
            3.0,
            Some(2.0),
            9.6,
            false,
        ),
        // max-sessions: 40 / 0.01 = 4000 → 1000, capped.
        (
            "max-sessions",
            operator_case(OperatorVerdict::Ok, 0.01, 40.0, present.clone(), None),
            0.0,
            Some(1000.0),
            40.0,
            true,
        ),
        // a → 0: unbounded, capped.
        (
            "no-attention-needed",
            operator_case(OperatorVerdict::Ok, 0.0, 40.0, present.clone(), None),
            0.0,
            Some(1000.0),
            40.0,
            true,
        ),
        // Exactly max-sessions is not capped: 500 / 0.5 = 1000.
        (
            "at-max-sessions",
            operator_case(OperatorVerdict::Ok, 0.5, 500.0, present.clone(), None),
            0.0,
            Some(1000.0),
            500.0,
            false,
        ),
        // Unknown: no supply, never zero; nothing is read, so the block
        // reports the priors (A_H = the 40-minute prior).
        (
            "unknown",
            operator_case(OperatorVerdict::Unknown, 1.2, 30.8, present.clone(), None),
            0.0,
            None,
            40.0,
            false,
        ),
    ];
    for (name, input, demand, expected, a_h, capped) in cases {
        let o = operator_supply(&input, demand, 5.0, &config).expect(name);
        match (o.supply, expected) {
            (Some(got), Some(want)) => assert!(close(got, want), "{name}: O {got} != {want}"),
            (got, want) => assert_eq!(got, want, "{name}"),
        }
        assert!(
            close(o.attention_available_minutes_per_hour, a_h),
            "{name}: A_H {o:?}"
        );
        assert_eq!(o.capped, capped, "{name}");
    }

    // The basis: priors before min-observed-hours, responses alone with
    // enough of them.
    let mut early = operator(1.2, 30.8);
    early.observed_present_hours = 9.9;
    let o = operator_supply(&early, 0.0, 5.0, &config).expect("priors");
    assert_eq!(o.basis, OperatorBasis::Priors);
    assert!(close(o.supply.expect("supply"), 40.0 / 3.0));
    let mut responses = operator(1.2, 30.8);
    responses.attention = AttentionSignals::ResponsesOnly {
        items_per_session_hour: 2.0,
        median_handling_seconds: 45.0,
    };
    let o = operator_supply(&responses, 0.0, 5.0, &config).expect("responses only");
    assert_eq!(o.basis, OperatorBasis::ResponsesOnly);
    assert!(close(o.attention_per_session_minutes, 1.5), "{o:?}");
    assert!(
        close(o.supply.expect("supply"), 40.0 / 1.5),
        "A_present keeps its prior"
    );

    // A forecast that does not cover the horizon is refused.
    let short = operator_case(OperatorVerdict::Ok, 1.2, 30.8, vec![1.0; 4], None);
    assert!(operator_supply(&short, 0.0, 5.0, &config).is_err());
}

/// An executor satisfying two pools is split by ready work and counted once
/// (Balance-Model.md, Capacity pools). The falsifying mutation counts its
/// spare in each pool, which makes the total 8.
#[test]
fn test_executor_in_two_pools_is_not_double_counted() {
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = vec![executor(
        "mac-1",
        HostRoomStatus::Room,
        mac_features(),
        ample(Some(4)),
        &[],
    )];
    i.accounts = vec![capped_account("a", 50, at())];
    i.work = vec![work(any(), 0, 1), work(macos(), 0, 3)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(pool(&snapshot, "any").compute, 1.0, "1 of 4 ready items");
    assert_eq!(
        pool(&snapshot, "macos-arm64").compute,
        3.0,
        "3 of 4 ready items"
    );
    assert_eq!(
        snapshot.total.compute, 4.0,
        "the executor's 4 spare sessions, once"
    );
    assert_eq!(pool(&snapshot, "any").unknown.executors, 0);

    // With no ready work in either pool the spare still counts once, in `any`.
    i.work = vec![work(any(), 0, 0), work(macos(), 1, 0)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(snapshot.total.compute, 4.0);
    assert_eq!(pool(&snapshot, "any").compute, 4.0);
    assert_eq!(pool(&snapshot, "macos-arm64").compute, 0.0);
}

/// A pool with ready work and no executor is a compute deficit of its whole
/// demand (Balance-Model.md, Capacity pools).
#[test]
fn test_pool_with_demand_and_no_executor_reports_compute_deficit() {
    let gpu = class(&["gpu.cuda"]);
    let mut i = inputs(operator(1.0, 20.0));
    i.executors = vec![executor(
        "linux-1",
        HostRoomStatus::Room,
        linux_features(),
        ample(Some(2)),
        &[(any(), 4)],
    )];
    i.accounts = vec![capped_account("a", 70, at())];
    i.work = vec![work(any(), 4, 0), work(gpu.clone(), 0, 3)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    let gpu_pool = pool(&snapshot, &gpu.pool_id());
    assert_eq!(gpu_pool.pool, "gpu.cuda");
    assert_eq!(gpu_pool.compute, 0.0);
    assert_eq!(gpu_pool.backlog, Some(3.0));
    assert_eq!(gpu_pool.state, BalanceState::Compute);
    assert_eq!(gpu_pool.deficit_sessions, Some(3.0), "the whole demand");
    assert_eq!(gpu_pool.throughput, 0.0);
    // The linux executor's spare stays in `any`, which it satisfies.
    assert_eq!(pool(&snapshot, "any").compute, 6.0);
}

/// Inference and operator supply are fleet-wide, shared across pools in
/// proportion to running plus ready work (Balance-Model.md, Capacity pools).
#[test]
fn test_fleet_wide_supplies_are_shared_by_running_and_ready_work() {
    let mut i = inputs(operator(1.2, 30.8));
    i.executors = vec![executor(
        "mac-1",
        HostRoomStatus::Room,
        mac_features(),
        ample(Some(0)),
        &[(macos(), 2)],
    )];
    i.accounts = vec![capped_account("a", 11, at()), capped_account("b", 11, at())];
    i.work = vec![work(any(), 6, 0), work(macos(), 2, 3)];
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(pool(&snapshot, "any").inference, 12.0, "6 of 11 of 22");
    assert_eq!(
        pool(&snapshot, "macos-arm64").inference,
        10.0,
        "5 of 11 of 22"
    );
    assert_eq!(
        pool(&snapshot, "any").operator,
        Some(14.0),
        "6 of 11 of 25.67"
    );
    assert_eq!(pool(&snapshot, "macos-arm64").operator, Some(11.67));
    assert_eq!(snapshot.total.inference, 22.0);
    assert_eq!(snapshot.total.operator, Some(25.67));
}

fn supplies(compute: f64, inference: f64, backlog: f64, operator: Option<f64>) -> Supplies {
    Supplies {
        compute,
        inference,
        backlog: Some(backlog),
        operator,
    }
}

/// Every boundary of `tolerance`, the `+` spelling and the deficit
/// (Balance-Model.md, Binding resource and state; Snapshot additions).
#[test]
fn test_binding_resource_and_state_at_every_tolerance_boundary() {
    use BalanceState::*;
    // (C, I, B, O, expected state, expected deficit); tolerance 0.25.
    let cases = [
        // Equality at T × (1 + tolerance) binds: 5 = 4 × 1.25.
        (4.0, 5.0, 5.0, Some(5.0), Balanced, None),
        (4.0, 5.01, 5.01, Some(5.01), Compute, Some(1.01)),
        (4.0, 5.0, 5.01, Some(5.01), ComputeInference, Some(1.01)),
        (
            4.0,
            5.0,
            5.0,
            Some(5.01),
            BacklogComputeInference,
            Some(1.01),
        ),
        (
            5.0,
            5.0,
            4.0,
            Some(5.01),
            BacklogComputeInference,
            Some(1.01),
        ),
        (4.99, 4.0, 6.0, Some(6.0), ComputeInference, Some(2.0)),
        (5.01, 4.0, 5.01, Some(5.01), Inference, Some(1.01)),
        (8.0, 8.0, 2.0, Some(8.0), Backlog, Some(6.0)),
        (8.0, 8.0, 8.0, Some(2.0), Operator, Some(6.0)),
        (8.0, 8.0, 2.5, Some(2.0), BacklogOperator, Some(6.0)),
        (2.0, 9.0, 2.5, Some(9.0), BacklogCompute, Some(7.0)),
        (9.0, 2.0, 9.0, Some(2.5), InferenceOperator, Some(7.0)),
        (2.0, 9.0, 9.0, Some(2.5), ComputeOperator, Some(7.0)),
        (9.0, 2.0, 2.5, Some(9.0), BacklogInference, Some(7.0)),
        (
            2.0,
            2.0,
            9.0,
            Some(2.5),
            ComputeInferenceOperator,
            Some(7.0),
        ),
        (2.0, 9.0, 2.0, Some(2.5), BacklogComputeOperator, Some(7.0)),
        (
            9.0,
            2.0,
            2.0,
            Some(2.5),
            BacklogInferenceOperator,
            Some(7.0),
        ),
        // The fixtures' examples.
        (14.0, 22.0, 6.0, Some(14.0), Backlog, Some(8.0)),
        (5.0, 5.5, 12.0, Some(20.0), ComputeInference, Some(7.0)),
        (
            6.0,
            6.5,
            7.0,
            Some(20.0),
            BacklogComputeInference,
            Some(14.0),
        ),
        (9.0, 10.0, 11.0, Some(10.5), Balanced, None),
        // Degenerate: nothing anywhere is balanced; T = 0 binds only zeros.
        (0.0, 0.0, 0.0, Some(0.0), Balanced, None),
        (0.0, 1.0, 1.0, Some(1.0), Compute, Some(1.0)),
        // An unknown operator takes no part.
        (4.0, 5.0, 5.0, None, Balanced, None),
        (4.0, 5.01, 5.0, None, BacklogCompute, Some(1.01)),
    ];
    for (c, i, b, o, state, deficit) in cases {
        let s = supplies(c, i, b, o);
        assert_eq!(classify(&s, 0.25), state, "{s:?}");
        let got = deficit_sessions(state, &s);
        match (got, deficit) {
            (Some(g), Some(d)) => assert!(close(g, d), "{s:?}: deficit {g} != {d}"),
            (g, d) => assert_eq!(g, d, "{s:?}"),
        }
    }
    // A wider tolerance moves the boundary with it: 6 = 4 × 1.5.
    assert_eq!(classify(&supplies(4.0, 6.0, 6.0, Some(6.0)), 0.5), Balanced);
    assert_eq!(
        classify(&supplies(4.0, 6.01, 6.0, Some(6.0)), 0.5),
        BacklogComputeOperator
    );
    // Zero tolerance: only exact equality binds.
    assert_eq!(
        classify(&supplies(4.0, 4.0, 4.0001, Some(9.0)), 0.0),
        ComputeInference
    );

    // One, two and three resources spell alphabetically with `+`.
    let spelled = |r: &[Resource]| state_of(&r.iter().copied().collect::<BTreeSet<_>>()).as_str();
    assert_eq!(spelled(&[Resource::Inference]), "inference");
    assert_eq!(
        spelled(&[Resource::Inference, Resource::Compute]),
        "compute+inference"
    );
    assert_eq!(
        spelled(&[Resource::Operator, Resource::Backlog]),
        "backlog+operator"
    );
    assert_eq!(
        spelled(&[Resource::Operator, Resource::Inference, Resource::Compute]),
        "compute+inference+operator"
    );
    assert_eq!(
        spelled(&[
            Resource::Backlog,
            Resource::Compute,
            Resource::Inference,
            Resource::Operator
        ]),
        "balanced"
    );

    // `balanced` and `unknown` carry no deficit.
    assert_eq!(
        deficit_sessions(Balanced, &supplies(1.0, 9.0, 9.0, Some(9.0))),
        None
    );
    assert_eq!(
        deficit_sessions(Unknown, &supplies(1.0, 9.0, 9.0, Some(9.0))),
        None
    );
}

/// `n` executors, `unknown` of them unknown (alternately offline), all in
/// `any`.
fn executors(n: usize, unknown: usize) -> Vec<ah_fleet_balance::inputs::ExecutorInput> {
    (0..n)
        .map(|k| {
            let verdict = if k < unknown {
                if k % 2 == 0 {
                    HostRoomStatus::Unknown
                } else {
                    HostRoomStatus::Offline
                }
            } else {
                HostRoomStatus::Room
            };
            executor(&format!("e{k}"), verdict, vec![], ample(Some(1)), &[])
        })
        .collect()
}

/// `unknown` by executors, by accounts and by the operator verdict, at the
/// `unknown-limit` boundary (30%: "more than" is strictly above).
#[test]
fn test_unknown_by_executors_accounts_and_operator_at_the_limit() {
    let base = || {
        let mut i = inputs(operator(1.0, 30.0));
        i.executors = executors(10, 0);
        i.accounts = (0..10).map(|k| capped_account(&format!("a{k}"), 2, at())).collect();
        i.work = vec![work(any(), 0, 5)];
        i
    };
    let state = |i: &ah_fleet_balance::inputs::BalanceInputs| {
        let snapshot = model().snapshot(i, at()).expect("snapshot");
        let any_pool = pool(&snapshot, "any").clone();
        (any_pool, snapshot)
    };

    // Executors: 3 of 10 is the limit, not above it; 4 of 10 is.
    for (unknown, expect_unknown) in [(3, false), (4, true)] {
        let mut i = base();
        i.executors = executors(10, unknown);
        let (p, snapshot) = state(&i);
        assert_eq!(
            p.state == BalanceState::Unknown,
            expect_unknown,
            "{unknown} of 10 executors: {p:?}"
        );
        assert_eq!(p.unknown.executors, unknown as u32);
        assert_eq!(snapshot.total.unknown.executors, unknown as u32);
        assert_eq!(
            p.deficit_sessions.is_none(),
            expect_unknown || p.state == BalanceState::Balanced
        );
    }

    // Accounts: the same boundary over the accounts in rotation.
    for (unknown, expect_unknown) in [(3, false), (4, true)] {
        let mut i = base();
        for a in i.accounts.iter_mut().take(unknown) {
            a.verdict = AccountSignal::Unknown;
        }
        let (p, _) = state(&i);
        assert_eq!(
            p.state == BalanceState::Unknown,
            expect_unknown,
            "{unknown} of 10 accounts: {p:?}"
        );
        assert_eq!(p.unknown.accounts, unknown as u32);
    }

    // The operator verdict alone makes the state unknown; `O` is absent, not 0.
    let mut i = base();
    i.operator.verdict = OperatorVerdict::Unknown;
    let (p, snapshot) = state(&i);
    assert_eq!(p.state, BalanceState::Unknown);
    assert_eq!(p.deficit_sessions, None);
    assert_eq!(p.operator, None);
    assert_eq!(p.unknown.operator, Some(1));
    assert_eq!(snapshot.total.operator, None);
    assert_eq!(snapshot.total.unknown.operator, Some(1));
}

/// `sample_interval_seconds` is the configured interval in whole seconds,
/// rounded up and at least 1 (verifier finding F4, 2026-12-09): the schema's
/// minimum is 1 (`specs/Schemas/fleet-balance-snapshot.v1.schema.json`), and
/// a served 0 would turn the event throttle off. Sub-second intervals are
/// what the server's tests configure.
#[test]
fn test_sample_interval_seconds_is_rounded_up_to_at_least_one() {
    for (interval, seconds) in [
        (Duration::milliseconds(1), 1),
        (Duration::milliseconds(300), 1),
        (Duration::seconds(1), 1),
        (Duration::milliseconds(1500), 2),
        (Duration::minutes(5), 300),
    ] {
        let config = BalanceConfig {
            sample_interval: interval,
            ..BalanceConfig::default()
        };
        let mut model = BalanceModel::new(config).expect("a valid config");
        let snapshot = model.snapshot(&inputs(operator(1.0, 30.0)), at()).expect("snapshot");
        assert_eq!(snapshot.sample_interval_seconds, seconds, "{interval}");
    }
}

/// FBAL-M3 (Balance-Model.md, Binding resource and state, design choice of
/// agent-upgrades 2026-12-07): with no source of the operator signals, an
/// `unknown` verdict is counted under `unknown.operator` and leaves the
/// state to the other three supplies; `O` is still absent, not 0, and
/// takes no part in the state. Another reason for `unknown` still holds.
#[test]
fn test_unknown_operator_without_a_source_is_counted_but_leaves_the_state() {
    let base = || {
        let mut i = inputs(operator(1.0, 30.0));
        i.executors = executors(10, 0);
        i.accounts = (0..10).map(|k| capped_account(&format!("a{k}"), 2, at())).collect();
        i.work = vec![work(any(), 0, 5)];
        i.operator.source_present = false;
        i.operator.verdict = OperatorVerdict::Unknown;
        i
    };
    let snapshot = model().snapshot(&base(), at()).expect("snapshot");
    let p = pool(&snapshot, "any");
    assert_ne!(p.state, BalanceState::Unknown, "{p:?}");
    let supplies = Supplies {
        compute: p.compute,
        inference: p.inference,
        backlog: p.backlog,
        operator: None,
    };
    assert_eq!(
        p.state,
        classify(&supplies, BalanceConfig::default().tolerance),
        "the state of C, I and B alone: {p:?}"
    );
    assert!(p.deficit_sessions.is_some() || p.state == BalanceState::Balanced);
    assert_eq!(p.operator, None, "O is absent, not 0");
    assert_eq!(p.unknown.operator, Some(1));
    assert_eq!(snapshot.total.operator, None);
    assert_eq!(snapshot.total.unknown.operator, Some(1));
    assert_eq!(
        snapshot.operator.as_ref().map(|o| o.verdict),
        Some(OperatorVerdict::Unknown)
    );

    // The other reasons are untouched: too many unknown executors.
    let mut i = base();
    i.executors = executors(10, 4);
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(pool(&snapshot, "any").state, BalanceState::Unknown);

    // With a source, the same verdict makes the state unknown again.
    let mut i = base();
    i.operator.source_present = true;
    let snapshot = model().snapshot(&i, at()).expect("snapshot");
    assert_eq!(pool(&snapshot, "any").state, BalanceState::Unknown);
}

/// The `window` hysteresis under a test clock: a new state is reported only
/// after it has held for the window, and until then the previous state
/// stands, with `deficit_sessions` computed for it from the current supplies.
#[test]
fn test_state_hysteresis_holds_the_previous_state_inside_the_window() {
    // Compute binds: C = 2 (one executor's 2 running), I = 18, B = 10, O = 4.
    let compute_bound = || {
        let mut i = inputs(operator(1.0, 4.0));
        i.executors = vec![executor(
            "e",
            HostRoomStatus::Room,
            vec![],
            ample(Some(0)),
            &[(any(), 2)],
        )];
        i.accounts = vec![capped_account("a", 20, at())];
        i.work = vec![work(any(), 2, 8)];
        i
    };
    // Backlog binds: C = 10 (2 running + 8 spare), I = 18, B = 3, O = 4.
    let backlog_bound = || {
        let mut i = compute_bound();
        i.executors = vec![executor(
            "e",
            HostRoomStatus::Room,
            vec![],
            ample(Some(8)),
            &[(any(), 2)],
        )];
        i.work = vec![work(any(), 2, 1)];
        i
    };
    let mut model = model();
    let t0 = at();
    let first = model.snapshot(&compute_bound(), t0).expect("t0");
    assert_eq!(
        pool(&first, "any").state,
        BalanceState::Compute,
        "first observation reports at once"
    );
    assert_eq!(
        pool(&first, "any").deficit_sessions,
        Some(2.0),
        "min(B 10, I 18, O 4) − 2"
    );

    // Backlog now binds, but the window has not passed: compute stands.
    for minutes in [1, 15, 29] {
        let s = model
            .snapshot(&backlog_bound(), t0 + Duration::minutes(minutes))
            .expect("inside");
        let p = pool(&s, "any");
        assert_eq!(p.state, BalanceState::Compute, "at +{minutes}m");
        // Current supplies, not the held state's.
        assert_eq!(
            (p.compute, p.backlog, p.operator, p.throughput),
            (10.0, Some(3.0), Some(4.0), 3.0)
        );
        // The compute deficit from the current supplies: min(B, I, O) − T = 3 − 3.
        assert_eq!(
            p.deficit_sessions,
            Some(0.0),
            "floored at 0 and computed for compute"
        );
    }
    // Held for the whole window (+1m to +31m): reported.
    let s = model.snapshot(&backlog_bound(), t0 + Duration::minutes(31)).expect("after");
    assert_eq!(pool(&s, "any").state, BalanceState::Backlog);
    assert_eq!(
        pool(&s, "any").deficit_sessions,
        Some(1.0),
        "min(C 10, I 18, O 4) − 3"
    );

    // An interruption restarts the window.
    let t1 = t0 + Duration::hours(2);
    model.snapshot(&compute_bound(), t1).expect("compute again");
    model
        .snapshot(&compute_bound(), t1 + Duration::minutes(30))
        .expect("compute held");
    let s = model.snapshot(&backlog_bound(), t1 + Duration::minutes(40)).expect("flip back");
    assert_eq!(
        pool(&s, "any").state,
        BalanceState::Compute,
        "the new candidate starts at +40m"
    );
    let s = model.snapshot(&backlog_bound(), t1 + Duration::minutes(69)).expect("not yet");
    assert_eq!(pool(&s, "any").state, BalanceState::Compute);
    let s = model
        .snapshot(&backlog_bound(), t1 + Duration::minutes(70))
        .expect("exactly the window");
    assert_eq!(
        pool(&s, "any").state,
        BalanceState::Backlog,
        "held for exactly 30 minutes"
    );

    // The hysteresis itself: a third state restarts the candidate, a return
    // to the reported state clears it, and a clock stepped back counts no time.
    let mut h = StateHysteresis::new(Duration::minutes(30));
    assert_eq!(
        h.observe("p", BalanceState::Balanced, t0),
        BalanceState::Balanced
    );
    assert_eq!(
        h.observe("p", BalanceState::Compute, t0 + Duration::minutes(10)),
        BalanceState::Balanced
    );
    assert_eq!(
        h.observe("p", BalanceState::Backlog, t0 + Duration::minutes(35)),
        BalanceState::Balanced
    );
    assert_eq!(
        h.observe("p", BalanceState::Backlog, t0 + Duration::minutes(64)),
        BalanceState::Balanced
    );
    assert_eq!(
        h.observe("p", BalanceState::Backlog, t0 + Duration::minutes(65)),
        BalanceState::Backlog
    );
    assert_eq!(
        h.observe("p", BalanceState::Unknown, t0 + Duration::minutes(70)),
        BalanceState::Backlog
    );
    assert_eq!(
        h.observe("p", BalanceState::Backlog, t0 + Duration::minutes(80)),
        BalanceState::Backlog
    );
    assert_eq!(
        h.observe("p", BalanceState::Unknown, t0 + Duration::minutes(90)),
        BalanceState::Backlog
    );
    assert_eq!(
        h.observe("p", BalanceState::Unknown, t0 + Duration::minutes(60)),
        BalanceState::Backlog
    );
    assert_eq!(
        h.observe("p", BalanceState::Unknown, t0 + Duration::minutes(119)),
        BalanceState::Backlog
    );
    assert_eq!(
        h.observe("p", BalanceState::Unknown, t0 + Duration::minutes(120)),
        BalanceState::Unknown
    );
    // A reported `balanced` held over a current deficit has no deficit.
    let mut m = BalanceModel::new(BalanceConfig::default()).expect("model");
    let mut balanced = compute_bound();
    balanced.executors = vec![executor(
        "e",
        HostRoomStatus::Room,
        vec![],
        ample(Some(8)),
        &[(any(), 2)],
    )];
    balanced.accounts = vec![capped_account("a", 10, at())];
    balanced.operator = operator(1.0, 10.0);
    let s = m.snapshot(&balanced, t0).expect("balanced");
    assert_eq!(pool(&s, "any").state, BalanceState::Balanced);
    let s = m.snapshot(&compute_bound(), t0 + Duration::minutes(5)).expect("held balanced");
    assert_eq!(pool(&s, "any").state, BalanceState::Balanced);
    assert_eq!(pool(&s, "any").deficit_sessions, None);
}

/// An unknown backlog supply takes no part in the minimum, as an unknown
/// operator supply does (Balance-Model.md, Backlog supply `B`, decided
/// 2026-11-27): the throughput and the deficit come from the supplies that
/// are known, never from a backlog read as 0.
#[test]
fn test_an_unknown_backlog_supply_takes_no_part_in_the_minimum() {
    let s = Supplies {
        compute: 5.0,
        inference: 8.0,
        backlog: None,
        operator: Some(9.0),
    };
    assert_eq!(
        s.iter().map(|(r, _)| r).collect::<Vec<_>>(),
        vec![Resource::Compute, Resource::Inference, Resource::Operator]
    );
    assert_eq!(s.throughput(), 5.0);
    assert_eq!(classify(&s, 0.25), BalanceState::Compute);
    assert_eq!(deficit_sessions(BalanceState::Compute, &s), Some(3.0));
    assert_eq!(deficit_sessions(BalanceState::Unknown, &s), None);
}

/// Without a source of ready work (Balance-Model.md, Backlog supply `B`,
/// decided 2026-11-27) the backlog is unknown, never zero: every pool's
/// `backlog`, the total's and `fleet.work.ready` are `null`,
/// `unknown.backlog` is 1 in every pool and the total, and every pool's
/// state is `unknown`. Running work is still counted, and the throughput is
/// the minimum of the other supplies, not of a backlog of running work only.
#[test]
fn test_unknown_ready_work_makes_the_backlog_unknown() {
    let now = at();
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = vec![executor(
        "linux-1",
        HostRoomStatus::Room,
        linux_features(),
        ample(Some(6)),
        &[(any(), 2)],
    )];
    i.accounts = vec![capped_account("a", 10, now)];
    // Ready counts the caller still passes are not read: the macOS class has
    // ready work only, so no pool is reported for it.
    i.work = vec![
        ClassWork {
            waiting: waiting(1, 0, 2),
            ..work(any(), 2, 5)
        },
        work(macos(), 0, 3),
    ];
    i.ready_work_known = false;
    let snapshot = model().snapshot(&i, now).expect("snapshot");

    assert_eq!(
        snapshot.pools.iter().map(|p| p.pool.as_str()).collect::<Vec<_>>(),
        vec!["any"]
    );
    let any_pool = pool(&snapshot, "any");
    assert_eq!(any_pool.backlog, None, "B is unknown, not 0");
    assert_eq!(any_pool.unknown.backlog, Some(1));
    assert_eq!(any_pool.state, BalanceState::Unknown);
    assert_eq!(any_pool.deficit_sessions, None);
    let known_min = [any_pool.compute, any_pool.inference]
        .into_iter()
        .chain(any_pool.operator)
        .fold(f64::INFINITY, f64::min);
    assert_eq!(any_pool.throughput, known_min);
    assert!(
        any_pool.throughput > 2.0,
        "the throughput is not capped by the running work alone: {any_pool:?}"
    );

    assert_eq!(snapshot.total.backlog, None);
    assert_eq!(snapshot.total.unknown.backlog, Some(1));
    assert_eq!(snapshot.total.throughput, any_pool.throughput);
    let w = snapshot.fleet.work;
    assert_eq!(
        (w.running, w.ready, w.waiting_on_operator),
        (2, None, 3),
        "running and waiting work are still counted"
    );

    // The same fleet with its ready work known.
    i.ready_work_known = true;
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    assert_eq!(pool(&snapshot, "any").backlog, Some(7.0));
    assert_eq!(pool(&snapshot, "any").unknown.backlog, Some(0));
    assert_eq!(snapshot.total.unknown.backlog, Some(0));
    assert_eq!(snapshot.fleet.work.ready, Some(8));
}

/// An unknown backlog is reported at once, not after `fleet.balance.window`:
/// a held state such as `backlog` cannot stand beside a `null` backlog, and
/// no deficit can be computed from it. When the source returns, the held
/// state is reported again at once.
#[test]
fn test_unknown_ready_work_is_reported_at_once() {
    let t0 = at();
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = vec![executor(
        "linux-1",
        HostRoomStatus::Room,
        linux_features(),
        ample(Some(6)),
        &[(any(), 2)],
    )];
    i.accounts = vec![capped_account("a", 10, t0)];
    i.work = vec![work(any(), 2, 1)];
    let mut m = model();
    let known = m.snapshot(&i, t0).expect("known");
    assert_eq!(pool(&known, "any").state, BalanceState::Backlog);
    i.ready_work_known = false;
    let unknown = m.snapshot(&i, t0 + Duration::minutes(1)).expect("unknown");
    let p = pool(&unknown, "any");
    assert_eq!((p.backlog, p.unknown.backlog), (None, Some(1)));
    assert_eq!(p.state, BalanceState::Unknown, "inside the window");
    assert_eq!(p.deficit_sessions, None);
    i.ready_work_known = true;
    let back = m.snapshot(&i, t0 + Duration::minutes(2)).expect("known again");
    assert_eq!(pool(&back, "any").state, BalanceState::Backlog);
}

/// Perishable surplus, with entries and ordering as in Snapshot additions:
/// quota resetting unused as session-hours, then rented compute idling;
/// owned compute is never perishable.
#[test]
fn test_perishable_surplus_entries_and_order() {
    let now = at();
    let quota = |kind: &str, used: f64, burn: f64, per_session: f64, hours: i64| LimitWindow {
        kind: kind.to_string(),
        used,
        resets_at: now + Duration::hours(hours),
        burn_per_hour: burn,
        burn_per_session_per_hour: Some(per_session),
        prior_burn_per_session_per_hour: 1.0,
    };
    let mut i = inputs(operator(1.0, 30.0));
    i.accounts = vec![
        // 1 − 0.5 − 0.01 × 20 = 0.3 unused / 0.01 = 30 session-hours; the
        // five-hour window is used up by its own burn.
        account(
            "acc-b",
            AccountSignal::Ok,
            4,
            vec![
                quota("weekly", 0.5, 0.01, 0.01, 20),
                quota("five_hour", 0.9, 0.1, 0.05, 3),
            ],
        ),
        // 1 − 0.2 − 0.001 × 48 = 0.752 / 0.01 = 75.2.
        account(
            "acc-a",
            AccountSignal::Surplus,
            4,
            vec![quota("weekly", 0.2, 0.001, 0.01, 48)],
        ),
        // Unknown: its windows are not trusted.
        account(
            "acc-u",
            AccountSignal::Unknown,
            4,
            vec![quota("weekly", 0.0, 0.0, 0.01, 48)],
        ),
        // Exhausted by its five-hour window, while its weekly window still
        // holds 1 − 0.4 − 0.01 × 20 = 0.4 unused at a reset 20 hours away:
        // 40 session-hours. Listed: the measure is "per account window"
        // (Balance-Model.md, Perishable surplus), while the verdict is the
        // account's "most constrained window's" (Fleet-Capacity.md, Signal
        // 2). The capped window itself has nothing left.
        account(
            "acc-x",
            AccountSignal::Exhausted {
                resets_at: Some(now + Duration::hours(2)),
            },
            4,
            vec![
                quota("five_hour", 1.0, 0.0, 0.05, 2),
                quota("weekly", 0.4, 0.01, 0.01, 20),
            ],
        ),
    ];
    let idle = |name: &str, ownership, since_minutes: Option<i64>, stop_minutes: Option<i64>| {
        let mut e = executor(name, HostRoomStatus::Room, vec![], ample(Some(1)), &[]);
        e.ownership = ownership;
        e.idle_since = since_minutes.map(|m| now - Duration::minutes(m));
        e.auto_stop_at = stop_minutes.map(|m| now + Duration::minutes(m));
        e
    };
    i.executors = vec![
        // Idle 45 minutes, no auto-stop: 0.75 hours, no projection.
        idle("cloud-vm-1", ExecutorOwnership::Cloud, Some(45), None),
        // Idle 2 hours, auto-stop in 30 minutes: 2 hours elapsed, 2.5
        // projected to the auto-stop.
        idle(
            "managed-tee-1",
            ExecutorOwnership::Managed,
            Some(120),
            Some(30),
        ),
        // Idle less than the window: not yet perishable.
        idle("cloud-vm-2", ExecutorOwnership::Cloud, Some(10), None),
        // Running a session.
        idle("managed-tee-2", ExecutorOwnership::Managed, None, Some(30)),
        // Owned: idle for hours, never perishable.
        idle("home-pc", ExecutorOwnership::Owned, Some(600), None),
    ];
    i.work = vec![work(any(), 0, 1)];
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    let expected = vec![
        PerishableSurplus::QuotaResettingUnused {
            account: "acc-a".to_string(),
            window: "weekly".to_string(),
            session_hours: 75.2,
            resets_at: now + Duration::hours(48),
        },
        PerishableSurplus::QuotaResettingUnused {
            account: "acc-x".to_string(),
            window: "weekly".to_string(),
            session_hours: 40.0,
            resets_at: now + Duration::hours(20),
        },
        PerishableSurplus::QuotaResettingUnused {
            account: "acc-b".to_string(),
            window: "weekly".to_string(),
            session_hours: 30.0,
            resets_at: now + Duration::hours(20),
        },
        PerishableSurplus::RentedComputeIdling {
            executor: "managed-tee-1".to_string(),
            ownership: RentedOwnership::Managed,
            idle_hours: 2.0,
            projected_idle_hours: Some(2.5),
            auto_stop_at: Some(now + Duration::minutes(30)),
        },
        PerishableSurplus::RentedComputeIdling {
            executor: "cloud-vm-1".to_string(),
            ownership: RentedOwnership::Cloud,
            idle_hours: 0.75,
            projected_idle_hours: None,
            auto_stop_at: None,
        },
    ];
    assert_eq!(snapshot.perishable, expected);
}

/// The rented-compute measures as decided by the operator on 2026-11-27
/// (Balance-Model.md, Perishable surplus): `idle_hours` is the elapsed idle
/// time only, and `projected_idle_hours` adds the time left until the
/// auto-stop, `null` without one. Both are rounded to two decimals.
#[test]
fn test_rented_compute_idle_hours_are_elapsed_and_projected_separately() {
    let now = at();
    let rented = |name: &str, idle_minutes: i64, stop_minutes: Option<i64>| {
        let mut e = executor(name, HostRoomStatus::Room, vec![], ample(Some(1)), &[]);
        e.ownership = ExecutorOwnership::Cloud;
        e.idle_since = Some(now - Duration::minutes(idle_minutes));
        e.auto_stop_at = stop_minutes.map(|m| now + Duration::minutes(m));
        e
    };
    let mut i = inputs(operator(1.0, 30.0));
    i.work = vec![work(any(), 0, 1)];

    // Idle 31 minutes (past the default 30-minute window, so listed), the
    // auto-stop 40 minutes away: 31/60 = 0.52 elapsed, 71/60 = 1.18
    // projected.
    i.executors = vec![rented("cloud-vm-1", 31, Some(40))];
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    assert_eq!(
        snapshot.perishable,
        vec![PerishableSurplus::RentedComputeIdling {
            executor: "cloud-vm-1".to_string(),
            ownership: RentedOwnership::Cloud,
            idle_hours: 0.52,
            projected_idle_hours: Some(1.18),
            auto_stop_at: Some(now + Duration::minutes(40)),
        }]
    );

    // The same executor with no auto-stop: nothing to project to.
    i.executors = vec![rented("cloud-vm-1", 31, None)];
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    assert_eq!(
        snapshot.perishable,
        vec![PerishableSurplus::RentedComputeIdling {
            executor: "cloud-vm-1".to_string(),
            ownership: RentedOwnership::Cloud,
            idle_hours: 0.52,
            projected_idle_hours: None,
            auto_stop_at: None,
        }]
    );
}

/// An auto-stop already in the past leaves no time to project:
/// `projected_idle_hours` is `idle_hours` plus "the time left until the
/// auto-stop" (Balance-Model.md, Perishable surplus, decided by the operator
/// 2026-11-27), and no time is left once it has passed, so the projection
/// equals the elapsed idle time and is never below it. The auto-stop itself
/// is still reported (Snapshot additions, Perishable entries: `auto_stop_at`
/// is `null` only without an auto-stop).
#[test]
fn test_rented_compute_projection_is_never_below_elapsed_after_the_auto_stop() {
    let now = at();
    let mut e = executor(
        "cloud-vm-1",
        HostRoomStatus::Room,
        vec![],
        ample(Some(1)),
        &[],
    );
    e.ownership = ExecutorOwnership::Cloud;
    // Idle 90 minutes; the auto-stop was due 20 minutes ago (the VM has not
    // stopped yet). Unclamped, the projection would be 70/60 = 1.17 hours.
    e.idle_since = Some(now - Duration::minutes(90));
    e.auto_stop_at = Some(now - Duration::minutes(20));
    let mut i = inputs(operator(1.0, 30.0));
    i.work = vec![work(any(), 0, 1)];
    i.executors = vec![e];
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    assert_eq!(
        snapshot.perishable,
        vec![PerishableSurplus::RentedComputeIdling {
            executor: "cloud-vm-1".to_string(),
            ownership: RentedOwnership::Cloud,
            idle_hours: 1.5,
            projected_idle_hours: Some(1.5),
            auto_stop_at: Some(now - Duration::minutes(20)),
        }]
    );
}

/// Compute entries are ordered by the elapsed `idle_hours`, not the
/// projection (Balance-Model.md, Snapshot additions): an executor idle
/// longer comes first even when another's auto-stop lies further ahead.
#[test]
fn test_rented_compute_entries_are_ordered_by_elapsed_idle_hours() {
    let now = at();
    let rented = |name: &str, idle_minutes: i64, stop_minutes: Option<i64>| {
        let mut e = executor(name, HostRoomStatus::Room, vec![], ample(Some(1)), &[]);
        e.ownership = ExecutorOwnership::Managed;
        e.idle_since = Some(now - Duration::minutes(idle_minutes));
        e.auto_stop_at = stop_minutes.map(|m| now + Duration::minutes(m));
        e
    };
    let mut i = inputs(operator(1.0, 30.0));
    i.work = vec![work(any(), 0, 1)];
    i.executors = vec![
        // 1 hour elapsed, 5 hours projected.
        rented("tee-short", 60, Some(240)),
        // 2 hours elapsed, 2.25 projected.
        rented("tee-long", 120, Some(15)),
    ];
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    let order: Vec<(&str, f64, Option<f64>)> = snapshot
        .perishable
        .iter()
        .filter_map(|p| match p {
            PerishableSurplus::RentedComputeIdling {
                executor,
                idle_hours,
                projected_idle_hours,
                ..
            } => Some((executor.as_str(), *idle_hours, *projected_idle_hours)),
            PerishableSurplus::QuotaResettingUnused { .. } => None,
        })
        .collect();
    assert_eq!(
        order,
        vec![("tee-long", 2.0, Some(2.25)), ("tee-short", 1.0, Some(5.0))]
    );
}

/// The snapshot's `total`, `unknown`, `fleet.machines` (the six-or-fewer
/// rule), `fleet.accounts` and `fleet.work`, from the same inputs.
#[test]
fn test_snapshot_totals_and_fleet_rows() {
    let now = at();
    let mut i = inputs(operator(1.0, 30.0));
    i.executors = vec![
        executor(
            "mac-1",
            HostRoomStatus::Room,
            mac_features(),
            ample(Some(3)),
            &[(macos(), 1)],
        ),
        executor(
            "mac-2",
            HostRoomStatus::Offline,
            mac_features(),
            ample(Some(3)),
            &[],
        ),
        executor(
            "linux-1",
            HostRoomStatus::Ok,
            linux_features(),
            ample(Some(2)),
            &[(any(), 2)],
        ),
        executor(
            "linux-2",
            HostRoomStatus::Full,
            linux_features(),
            ample(Some(2)),
            &[(any(), 1)],
        ),
        executor(
            "linux-3",
            HostRoomStatus::Unknown,
            linux_features(),
            ample(Some(2)),
            &[],
        ),
        executor(
            "linux-4",
            HostRoomStatus::Room,
            linux_features(),
            ample(Some(0)),
            &[],
        ),
    ];
    i.accounts = vec![
        capped_account("a1", 4, now),
        account(
            "a2",
            AccountSignal::Exhausted {
                resets_at: Some(time(14, 10)),
            },
            4,
            Vec::new(),
        ),
        account(
            "a3",
            AccountSignal::Exhausted {
                resets_at: Some(time(11, 40)),
            },
            4,
            Vec::new(),
        ),
        account(
            "a4",
            AccountSignal::Exhausted { resets_at: None },
            4,
            Vec::new(),
        ),
        {
            let mut a = capped_account("a5", 4, now);
            a.status = AccountStatus::SignedOut;
            a
        },
    ];
    i.work = vec![
        work(any(), 3, 2),
        ah_fleet_balance::inputs::ClassWork {
            waiting: waiting(1, 2, 3),
            ..work(macos(), 1, 4)
        },
    ];
    let snapshot = model().snapshot(&i, now).expect("snapshot");

    // Pools: `any` first; the mac executors count in both pools' unknown, the
    // total counts each once.
    assert_eq!(
        snapshot.pools.iter().map(|p| p.pool.as_str()).collect::<Vec<_>>(),
        vec!["any", "macos-arm64"]
    );
    assert_eq!(pool(&snapshot, "any").label, "Any");
    assert_eq!(pool(&snapshot, "macos-arm64").label, "macOS");
    assert_eq!(
        pool(&snapshot, "any").unknown.executors,
        2,
        "mac-2 and linux-3"
    );
    assert_eq!(pool(&snapshot, "macos-arm64").unknown.executors, 1, "mac-2");
    assert_eq!(snapshot.total.unknown.executors, 2);
    assert_eq!(snapshot.total.unknown.accounts, 0);

    // Totals are the pools' sums; throughput sums each pool's.
    let sum = |f: fn(&PoolBalance) -> f64| snapshot.pools.iter().map(f).sum::<f64>();
    assert_eq!(snapshot.total.compute, sum(|p| p.compute));
    assert_eq!(snapshot.total.inference, sum(|p| p.inference));
    assert_eq!(snapshot.total.backlog, Some(10.0));
    assert_eq!(snapshot.total.throughput, sum(|p| p.throughput));
    assert_eq!(snapshot.total.operator, Some(30.0));
    assert_eq!(snapshot.total.waiting_on_operator, waiting(1, 2, 3));
    // C: running 1 + 2 + 1, spare 3 (mac-1, split 2:4 by ready) + 2 (linux-1).
    assert_eq!(snapshot.total.compute, 9.0);
    assert_eq!(pool(&snapshot, "any").compute, 3.0 + 1.0 + 2.0);
    assert_eq!(pool(&snapshot, "macos-arm64").compute, 1.0 + 2.0);

    // fleet.machines: each executor once; listed while six or fewer.
    let machines = &snapshot.fleet.machines;
    assert_eq!(
        (
            machines.room,
            machines.ok,
            machines.full,
            machines.unknown,
            machines.offline
        ),
        (2, 1, 1, 1, 1)
    );
    let listed = machines.executors.as_ref().expect("six executors are listed");
    assert_eq!(
        listed.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["mac-1", "mac-2", "linux-1", "linux-2", "linux-3", "linux-4"]
    );
    assert_eq!(listed[1].status, HostRoomStatus::Offline);

    // fleet.accounts: exhausted ones are in rotation; the soonest reset;
    // signed-out ones need a login.
    let accounts = &snapshot.fleet.accounts;
    assert_eq!(
        (
            accounts.in_rotation,
            accounts.exhausted,
            accounts.needs_login
        ),
        (4, 3, 1)
    );
    assert_eq!(accounts.soonest_reset_at, Some(time(11, 40)));

    // fleet.work: counted once across pools.
    let w = snapshot.fleet.work;
    assert_eq!((w.running, w.ready, w.waiting_on_operator), (4, Some(6), 6));
    // The ready-work source is known: the backlog is not unknown.
    assert_eq!(snapshot.total.unknown.backlog, Some(0));
    assert!(snapshot.pools.iter().all(|p| p.unknown.backlog == Some(0)));

    // A seventh executor: no list.
    i.executors.push(executor(
        "linux-5",
        HostRoomStatus::Room,
        linux_features(),
        ample(Some(0)),
        &[],
    ));
    let snapshot = model().snapshot(&i, now).expect("snapshot");
    assert_eq!(snapshot.fleet.machines.executors, None);
    assert_eq!(snapshot.fleet.machines.room, 3);

    // The default response carries no breakdown arrays.
    let plain = snapshot.with_detail(ah_rest_api_contract::fleet_balance::BalanceDetail::NONE);
    assert!(plain.accounts.is_none() && plain.executors.is_none());
}
