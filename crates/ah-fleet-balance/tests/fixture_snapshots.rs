// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The model reproduces every shared fixture the tray popup renders
//! (`fixtures/fleet-balance/snapshots/`), field for field.
//!
//! Each test builds inputs that reconstruct one fixture's fleet (its
//! executors, accounts, work and operator signals, chosen to be consistent
//! with what the fixture reports), computes the snapshot at the fixtures'
//! clock and compares it with the fixture parsed into the contract type. The
//! breakdown arrays, which the fixtures do not carry, are dropped first, as
//! every default response drops them. This ties the model to the numbers the
//! popup's screenshot tests show; [`test_every_fixture_is_reconstructed`]
//! fails when a fixture is added without a reconstruction.
//!
//! No test doubles: the fixtures are the real files.

mod support;

use std::collections::BTreeSet;
use std::path::PathBuf;

use ah_fleet_balance::inputs::{
    AccountInput, AccountSignal, BalanceInputs, ClassWork, ExecutorInput, LimitWindow,
};
use ah_fleet_balance::pools::RequirementClass;
use ah_fleet_balance::{BalanceConfig, BalanceModel};
use ah_rest_api_contract::fleet_balance::{
    BalanceDetail, ExecutorOwnership, FleetBalanceSnapshot, HostRoomStatus, OperatorVerdict,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use support::*;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/fleet-balance/snapshots")
}

fn fixture(name: &str) -> FleetBalanceSnapshot {
    let path = fixtures_dir().join(name);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

fn computed(inputs: &BalanceInputs) -> FleetBalanceSnapshot {
    let mut model = BalanceModel::new(BalanceConfig::default()).expect("default config");
    model.snapshot(inputs, at()).expect("snapshot").with_detail(BalanceDetail::NONE)
}

/// Compares pool by pool and block by block first, so a failure names the
/// field, then the whole snapshot.
fn assert_reproduces(inputs: &BalanceInputs, name: &str) {
    let actual = computed(inputs);
    let expected = fixture(name);
    assert_eq!(
        actual.pools.len(),
        expected.pools.len(),
        "{name} pools: {:#?}",
        actual.pools
    );
    for (a, e) in actual.pools.iter().zip(&expected.pools) {
        assert_eq!(a, e, "{name}: pool {}", e.pool);
    }
    assert_eq!(actual.total, expected.total, "{name}: total");
    assert_eq!(actual.perishable, expected.perishable, "{name}: perishable");
    assert_eq!(actual.fleet, expected.fleet, "{name}: fleet");
    assert_eq!(actual.operator, expected.operator, "{name}: operator");
    assert_eq!(actual, expected, "{name}");
}

type Running<'a> = &'a [(RequirementClass, u32)];

/// The fixtures' five machines: mac-1, linux-1 and linux-2 (room), linux-3
/// (full) and linux-4 (offline). Each pair is an executor's running
/// sessions and its spare (through `free_slots`, with ample CPU and memory).
fn five_machines(
    mac: (Running, u32),
    linux: [(Running, u32); 3],
    offline_running: Running,
) -> Vec<ExecutorInput> {
    let verdicts = [
        HostRoomStatus::Room,
        HostRoomStatus::Room,
        HostRoomStatus::Full,
    ];
    let mut out = vec![executor(
        "mac-1",
        HostRoomStatus::Room,
        mac_features(),
        ample(Some(mac.1)),
        mac.0,
    )];
    for (k, ((running, spare), verdict)) in linux.into_iter().zip(verdicts).enumerate() {
        out.push(executor(
            &format!("linux-{}", k + 1),
            verdict,
            linux_features(),
            ample(Some(spare)),
            running,
        ));
    }
    out.push(executor(
        "linux-4",
        HostRoomStatus::Offline,
        linux_features(),
        ample(Some(4)),
        offline_running,
    ));
    out
}

/// A window that limits its account to `remaining / (burn_per_session × 5)`
/// over the 5-hour horizon and projects nothing unused at its reset (its own
/// burn uses the rest).
fn limiting_window(remaining: f64, burn_per_session: f64) -> LimitWindow {
    LimitWindow {
        kind: "weekly".to_string(),
        used: 1.0 - remaining,
        resets_at: at() + Duration::hours(100),
        burn_per_hour: 0.05,
        burn_per_session_per_hour: Some(burn_per_session),
        prior_burn_per_session_per_hour: 1.0,
    }
}

/// `n` accounts capped at `cap` sessions each, ids `acc-<first>…`.
fn capped(first: usize, n: usize, cap: u32) -> Vec<AccountInput> {
    (first..first + n)
        .map(|k| capped_account(&format!("acc-{k}"), cap, at()))
        .collect()
}

fn exhausted(id: &str, resets_at: DateTime<Utc>) -> AccountInput {
    account(
        id,
        AccountSignal::Exhausted {
            resets_at: Some(resets_at),
        },
        4,
        Vec::new(),
    )
}

fn unknown_account(id: &str) -> AccountInput {
    account(id, AccountSignal::Unknown, 4, Vec::new())
}

/// The fixtures' operator: present, measured, latency 410 s, oldest wait
/// 1260 s; `A_H = a_present` over a fully present horizon.
fn present(a: f64, a_present: f64) -> ah_fleet_balance::inputs::OperatorInput {
    operator(a, a_present)
}

fn any_work(
    running: u32,
    ready: u32,
    waiting_kinds: ah_rest_api_contract::fleet_balance::WaitingOnOperator,
) -> ClassWork {
    ClassWork {
        waiting: waiting_kinds,
        ..work(any(), running, ready)
    }
}

/// The shared part of `backlog-binding` and `perishable-surplus`:
/// `I = 4 × 8 + 0.5 / (0.012 × 5) = 40.33`, split 6 : 5 by running and ready
/// work; one exhausted and one unknown account of 7. `ids` names the first
/// two capped accounts.
fn example_accounts(ids: [&str; 2]) -> Vec<AccountInput> {
    let mut accounts = vec![
        capped_account(ids[0], 8, at()),
        capped_account(ids[1], 8, at()),
    ];
    accounts.extend(capped(3, 2, 8));
    accounts.push(account(
        "acc-5",
        AccountSignal::Ok,
        10,
        vec![limiting_window(0.5, 0.012)],
    ));
    accounts.push(exhausted("acc-6", time(14, 10)));
    accounts.push(unknown_account("acc-7"));
    accounts
}

fn example_work() -> Vec<ClassWork> {
    vec![any_work(6, 0, waiting(1, 2, 3)), work(macos(), 2, 3)]
}

/// `backlog-binding.json`, Balance-Model.md's snapshot example: the pool
/// `any` bound by backlog and macOS by compute.
fn backlog_binding() -> BalanceInputs {
    let mut i = inputs(present(1.2, 30.8));
    // C(any) = 6 running + 4 + 4 spare on linux-1 and linux-2 (which only
    // `any` uses, as it has no ready work) = 14; C(macOS) = mac-1's 2
    // running, with no spare.
    i.executors = five_machines(
        (&[(macos(), 2)], 0),
        [(&[(any(), 2)], 4), (&[(any(), 2)], 4), (&[(any(), 2)], 0)],
        &[],
    );
    i.accounts = example_accounts(["acc-1", "acc-2"]);
    i.work = example_work();
    i
}

/// `perishable-surplus.json`: `backlog-binding` plus two idle rented linux
/// executors (2 spare each, in `any`: C = 18) and two accounts whose weekly
/// quota resets unused.
fn perishable_surplus() -> BalanceInputs {
    let mut i = backlog_binding();
    let rented = |name: &str, ownership, idle_since: DateTime<Utc>, auto_stop| {
        let mut e = executor(
            name,
            HostRoomStatus::Room,
            linux_features(),
            ample(Some(2)),
            &[],
        );
        e.ownership = ownership;
        e.idle_since = Some(idle_since);
        e.auto_stop_at = auto_stop;
        e
    };
    // Idle since 09:30, auto-stop at 12:00: 0.75 hours elapsed, projected
    // 0.75 + 1.75 = 2.5 hours to the auto-stop.
    i.executors.insert(
        3,
        rented(
            "managed-tee-1",
            ExecutorOwnership::Managed,
            time(9, 30),
            Some(time(12, 0)),
        ),
    );
    // Idle exactly the window, since 09:45, no auto-stop: 0.5 hours, no
    // projection.
    i.executors.insert(
        4,
        rented("cloud-vm-1", ExecutorOwnership::Cloud, time(9, 45), None),
    );

    let one = "acc_01JD0000000000000000000001";
    let two = "acc_01JD0000000000000000000002";
    i.accounts = example_accounts([one, two]);
    // Each keeps its 8 sessions (0.9 remaining over 0.01–0.02 per session-hour
    // gives 9 and 18) and burns, until its weekly reset, all but the unused
    // quota of the fixture: 31.5 × 0.02 = 0.63 and 64 × 0.01 = 0.64.
    let weekly = |per_session: f64, resets_at: DateTime<Utc>, unused: f64| {
        let resets_in = (resets_at - at()).num_minutes() as f64 / 60.0;
        LimitWindow {
            kind: "weekly".to_string(),
            used: 0.1,
            resets_at,
            burn_per_hour: (0.9 - unused) / resets_in,
            burn_per_session_per_hour: Some(per_session),
            prior_burn_per_session_per_hour: 1.0,
        }
    };
    let utc = |d, h| Utc.with_ymd_and_hms(2026, 11, d, h, 0, 0).single().expect("valid time");
    i.accounts[0].windows = vec![weekly(0.02, utc(10, 7), 0.63)];
    i.accounts[1].windows = vec![weekly(0.01, utc(12, 10), 0.64)];
    i
}

/// `two-binding.json`: compute and inference bind together in `any`.
fn two_binding() -> BalanceInputs {
    let mut i = inputs(present(1.2, 24.0));
    // C = 4 running on known executors + 1 spare on linux-1 = 5; the fifth
    // running session is on the offline linux-4 and counts in B only.
    i.executors = five_machines(
        (&[], 0),
        [(&[(any(), 2)], 1), (&[(any(), 2)], 0), (&[], 0)],
        &[(any(), 1)],
    );
    // I = 5 × 1 + 0.1 / (0.04 × 5) = 5.5.
    let mut accounts = capped(1, 5, 1);
    accounts.push(account(
        "acc-6",
        AccountSignal::Ok,
        4,
        vec![limiting_window(0.1, 0.04)],
    ));
    accounts.push(exhausted("acc-7", time(14, 10)));
    i.accounts = accounts;
    i.work = vec![any_work(5, 7, waiting(0, 0, 1))];
    i
}

/// `three-binding.json`: backlog, compute and inference within the
/// tolerance of each other; the operator has slack.
fn three_binding() -> BalanceInputs {
    let mut i = inputs(present(1.2, 24.0));
    // C = 6 running, no spare.
    i.executors = five_machines(
        (&[(any(), 1)], 0),
        [(&[(any(), 2)], 0), (&[(any(), 2)], 0), (&[(any(), 1)], 0)],
        &[],
    );
    // I = 5 × 1 + 0.3 / (0.04 × 5) = 6.5.
    let mut accounts = capped(1, 5, 1);
    accounts.push(account(
        "acc-6",
        AccountSignal::Ok,
        4,
        vec![limiting_window(0.3, 0.04)],
    ));
    accounts.push(exhausted("acc-7", time(14, 10)));
    i.accounts = accounts;
    i.work = vec![any_work(6, 1, waiting(0, 0, 0))];
    i
}

/// `balanced.json`: no resource has slack beyond the tolerance.
fn balanced() -> BalanceInputs {
    let mut i = inputs(present(1.2, 12.6));
    // C = 9 running, no spare.
    i.executors = five_machines(
        (&[(any(), 2)], 0),
        [(&[(any(), 3)], 0), (&[(any(), 2)], 0), (&[(any(), 2)], 0)],
        &[],
    );
    // I = 5 × 2 = 10: seven accounts in rotation, five capped at 2 and two
    // at 0 by a used-up window.
    let mut accounts = capped(1, 5, 2);
    for id in ["acc-6", "acc-7"] {
        accounts.push(account(
            id,
            AccountSignal::Ok,
            2,
            vec![limiting_window(0.0, 0.04)],
        ));
    }
    i.accounts = accounts;
    i.work = vec![any_work(9, 2, waiting(0, 0, 1))];
    i
}

/// `compute-binding.json`: twelve machines, eleven full and one offline, so
/// `fleet.machines.executors` is `null`; compute is the running sessions.
fn compute_binding() -> BalanceInputs {
    let mut i = inputs(present(1.0, 24.0));
    let running = [2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1];
    i.executors = running
        .iter()
        .enumerate()
        .map(|(k, n)| {
            executor(
                &format!("linux-{}", k + 1),
                HostRoomStatus::Full,
                linux_features(),
                ample(Some(4)),
                &[(any(), *n)],
            )
        })
        .collect();
    i.executors.push(executor(
        "linux-12",
        HostRoomStatus::Offline,
        linux_features(),
        ample(Some(4)),
        &[],
    ));
    // I = 5 × 6 = 30; two more accounts used up.
    let mut accounts = capped(1, 5, 6);
    for id in ["acc-6", "acc-7"] {
        accounts.push(account(
            id,
            AccountSignal::Ok,
            2,
            vec![limiting_window(0.0, 0.04)],
        ));
    }
    i.accounts = accounts;
    i.work = vec![any_work(14, 12, waiting(0, 1, 0))];
    i
}

/// `inference-binding.json`: three of four accounts in rotation exhausted,
/// one signed out; `I = 0.7 / (0.04 × 5) = 3.5`.
fn inference_binding() -> BalanceInputs {
    let mut i = inputs(present(1.5, 21.0));
    // C = 4 running + 4 + 4 spare.
    i.executors = five_machines(
        (&[], 0),
        [(&[(any(), 2)], 4), (&[(any(), 2)], 4), (&[], 0)],
        &[],
    );
    let mut signed_out = capped_account("acc-5", 4, at());
    signed_out.status = ah_fleet_balance::inputs::AccountStatus::SignedOut;
    i.accounts = vec![
        account(
            "acc-1",
            AccountSignal::Ok,
            4,
            vec![limiting_window(0.7, 0.04)],
        ),
        exhausted("acc-2", time(11, 40)),
        exhausted("acc-3", time(12, 30)),
        exhausted("acc-4", time(14, 10)),
        signed_out,
    ];
    i.work = vec![any_work(4, 7, waiting(0, 0, 1))];
    i
}

/// `operator-binding.json`: the operator is overwhelmed. `O_fit = 9.6 / 4.8
/// = 2`, below the latency cap `(3 + 12) × 900 / 2280 = 5.92`.
fn operator_binding() -> BalanceInputs {
    let mut i = inputs(present(4.8, 9.6));
    i.operator.verdict = OperatorVerdict::Overwhelmed;
    i.operator.present_latency_p50_seconds = Some(2280.0);
    i.operator.oldest_wait_seconds = Some(5400.0);
    // C = 3 running + 4 + 3 spare = 10.
    i.executors = five_machines(
        (&[], 0),
        [(&[(any(), 2)], 4), (&[(any(), 1)], 3), (&[], 0)],
        &[],
    );
    // I = 6 × 3 = 18.
    let mut accounts = capped(1, 6, 3);
    accounts.push(exhausted("acc-7", time(14, 10)));
    i.accounts = accounts;
    let mut kinds = waiting(2, 3, 6);
    kinds.issues = 1;
    i.work = vec![any_work(3, 6, kinds)];
    i
}

/// `operator-away-binding.json`: the operator is away until 14:00; the
/// forecast gives `A_H = 37.5 × 0.1 / 5 = 0.75` and `O = 0.75 / 1.5 = 0.5`.
fn operator_away_binding() -> BalanceInputs {
    let mut i = inputs(present(1.5, 37.5));
    i.operator.verdict = OperatorVerdict::Away;
    i.operator.presence_forecast = vec![0.0, 0.0, 0.0, 0.0, 0.1];
    i.operator.present_latency_p50_seconds = None;
    i.operator.oldest_wait_seconds = Some(14400.0);
    i.operator.away_until = Some(time(14, 0));
    // C = 1 running + 5 + 4 spare = 10.
    i.executors = five_machines((&[], 0), [(&[(any(), 1)], 5), (&[], 4), (&[], 0)], &[]);
    let mut accounts = capped(1, 6, 3);
    accounts.push(exhausted("acc-7", time(14, 10)));
    i.accounts = accounts;
    i.work = vec![any_work(1, 5, waiting(0, 2, 4))];
    i
}

/// `unknown.json`: 3 of the 5 accounts in rotation are unknown (60%, above
/// the 30% limit).
fn unknown() -> BalanceInputs {
    let mut i = inputs(present(1.2, 12.0));
    // C = 4 running + 5 spare = 9.
    i.executors = five_machines(
        (&[], 1),
        [(&[(any(), 2)], 2), (&[(any(), 2)], 2), (&[], 0)],
        &[],
    );
    let mut accounts = capped(1, 2, 2);
    accounts.extend(["acc-3", "acc-4", "acc-5"].map(unknown_account));
    i.accounts = accounts;
    i.work = vec![any_work(4, 3, waiting(0, 0, 1))];
    i
}

/// `backlog-unknown.json`: `backlog-binding`'s fleet on a server with no
/// source of ready work (Balance-Model.md, Backlog supply `B`, decided
/// 2026-11-27). The backlog is unknown in every pool, so every state is
/// `unknown`; the macOS ready work is not read, so the spare on linux-1 and
/// linux-2 still goes to `any` (C = 14, macOS 2), and the fleet-wide supplies
/// are shared by the running work alone, 6 : 2: I = 40.33 as 30.25 and
/// 10.08, O = 25.67 as 19.25 and 6.42.
fn backlog_unknown() -> BalanceInputs {
    let mut i = backlog_binding();
    i.ready_work_known = false;
    i
}

/// Every fixture, with the inputs that reconstruct it.
fn reconstructions() -> Vec<(&'static str, BalanceInputs)> {
    vec![
        ("backlog-binding.json", backlog_binding()),
        ("backlog-unknown.json", backlog_unknown()),
        ("balanced.json", balanced()),
        ("compute-binding.json", compute_binding()),
        ("inference-binding.json", inference_binding()),
        ("operator-away-binding.json", operator_away_binding()),
        ("operator-binding.json", operator_binding()),
        ("perishable-surplus.json", perishable_surplus()),
        ("three-binding.json", three_binding()),
        ("two-binding.json", two_binding()),
        ("unknown.json", unknown()),
    ]
}

#[test]
fn test_model_reproduces_backlog_binding_fixture() {
    assert_reproduces(&backlog_binding(), "backlog-binding.json");
}

#[test]
fn test_model_reproduces_two_binding_fixture() {
    assert_reproduces(&two_binding(), "two-binding.json");
}

/// Every snapshot in `fixtures/fleet-balance/snapshots/` is reproduced, and
/// no fixture lacks a reconstruction.
#[test]
fn test_every_fixture_is_reconstructed() {
    let on_disk: BTreeSet<String> = std::fs::read_dir(fixtures_dir())
        .expect("fixtures directory")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".json"))
        .collect();
    let reconstructed: BTreeSet<String> =
        reconstructions().iter().map(|(n, _)| n.to_string()).collect();
    assert_eq!(on_disk, reconstructed, "a fixture without a reconstruction");
    for (name, inputs) in reconstructions() {
        assert_reproduces(&inputs, name);
    }
}
