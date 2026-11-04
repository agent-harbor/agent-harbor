// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah account-limits` and `ah credentials status` read the hub (milestone
//! AL42 of `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/CLI/account-limits.md`; `specs/Account-Limits-Dashboard.md` § CLI,
//! "`ah account-limits`" and "Transport from AL42").
//!
//! Both verbs pull the fleet view from the hub directly, with the process's
//! own catalog credential, through the hub-view reader: they need no daemon
//! and start none for a read. When the hub cannot be read they print the
//! device's local copy (a running daemon's `?view=local` routes, else its
//! database read-only), with the fallback line on stderr and exit status 3;
//! `--no-fallback` prints nothing and exits 4, `--local` reads the copy on
//! purpose (exit 0), and `--hub` takes a catalog name, never a URL (exit 2).
//! `ah account-limits` prints the WebUI dashboard's dense table in its
//! default order, the 5-hour underutilization order of the shared pacing
//! vectors.
//!
//! Every test runs the real `ah` binary as separate processes on 127.0.0.1,
//! each in a namespace of its own (`common/account_limits_fleet.rs`, shared
//! with the AL16, AL39 and AL40 tests): a hub (`ah server start`, SQLite) with
//! named per-client API keys, and workstation daemons that catalog it and
//! synchronize with it. Readings are recorded directly through a daemon's
//! store, as the proxy's sink writes them, so no provider is called.
//!
//! # Mocks
//!
//! None of the components under test is replaced: real processes, real
//! databases, real HTTP. The credentials test refreshes through the real
//! Anthropic usage collector at `ah-cred-test-server`'s fixture provider
//! standing in for `api.anthropic.com` (spec § Tests and fixtures: no real
//! accounts, external determinism, blast radius). Every account, device id,
//! key and secret is an invented fixture.

#![cfg(unix)]

#[path = "common/account_limits_fleet.rs"]
mod account_limits_fleet;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::process::Stdio;
use std::time::Duration;

use account_limits_fleet::{
    Hub, Node, credentials_of, now_ms, reading, record, start_as_workstation, start_workstation,
    wait_until, workstation_config,
};
use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_credentials::{Account, AgentSoftware};
use ah_rest_api_contract::{AccountLimits, AccountLimitsList};
use chrono::{TimeZone as _, Utc};
use tokio::io::{AsyncBufReadExt as _, BufReader};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// The invented per-workstation API keys.
const KEY_A: &str = "al42-invented-key-workstation-a-5c1e";
const KEY_B: &str = "al42-invented-key-workstation-b-a907";
/// The invented device ids.
const DEVICE_A: &str = "a42a0000000000000000000000000001";
const DEVICE_B: &str = "a42b0000000000000000000000000002";

/// Invented secrets of B's OAuth login.
const AL42_ACCESS: &str = "sk-ant-oat01-AL42MARKER-work-b-access-3e9a";
const AL42_REFRESH: &str = "sk-ant-ort01-AL42MARKER-work-b-refresh-71c4";

fn keys() -> [(&'static str, &'static str); 2] {
    [("workstation-a", KEY_A), ("workstation-b", KEY_B)]
}

fn account<'a>(list: &'a AccountLimitsList, account_id: &str) -> Option<&'a AccountLimits> {
    list.accounts.iter().find(|account| account.account_id == account_id)
}

fn account_ids(list: &AccountLimitsList) -> Vec<String> {
    let mut ids: Vec<String> =
        list.accounts.iter().map(|account| account.account_id.clone()).collect();
    ids.sort();
    ids
}

fn origin_of(list: &AccountLimitsList) -> Option<&str> {
    list.view.as_ref().map(|view| view.origin.as_str())
}

/// A reading of `account_id` observed now by `device`, unique by `seed`.
fn fresh_reading(device: &str, account_id: &str, used: f64, seed: &str) -> WindowObservation {
    let now = now_ms();
    reading(
        device,
        account_id,
        WindowKind::Rolling5h,
        used,
        now - 1_000,
        now + 2 * HOUR_MS,
        ResetBasis::Absolute,
        seed,
    )
}

/// Whether `list` holds a window of `account_id` that `device` observed at
/// `used` percent.
fn lists_device_reading(
    list: &AccountLimitsList,
    device: &str,
    account_id: &str,
    used: f64,
) -> bool {
    account(list, account_id).is_some_and(|account| {
        account.windows.iter().any(|window| {
            window.device_id == device
                && window.used_percent.is_some_and(|value| (value - used).abs() < 1e-9)
        })
    })
}

/// Whether `node`'s namespace runs a daemon: its pid file names a live
/// process. A command that started one would leave such a file.
fn daemon_alive(node: &Node) -> bool {
    let Ok(raw) = std::fs::read_to_string(node.daemon.pid_file()) else {
        return false;
    };
    let Some(pid) = serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|record| record["pid"].as_u64())
    else {
        return false;
    };
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Wait until `node`'s daemon has exchanged with the hub (its own list's
/// sync status is `connected`).
async fn wait_connected(node: &Node, hub: &Hub) {
    wait_until(
        "the daemon synchronizes with the hub",
        &[&hub.node, node],
        || async {
            node.list().await.sync_status.is_some_and(|status| status.state == "connected")
        },
    )
    .await;
}

// ---------------------------------------------------------------------------
// The shared pacing vectors
// ---------------------------------------------------------------------------

/// One vector of `crates/ah-account-limits/tests/fixtures/pacing/vectors.json`
/// recorded as an invented account's readings, its times moved to now.
struct Seeded {
    account_id: String,
    /// The vector's expected state rank (paced 0, unknown 1, then since AL45
    /// weekly-depleted 2 and 5-hour-depleted 3: none of these vectors has
    /// both windows depleted, so `depleted_window` names the group) and
    /// score, which order the table.
    rank: u8,
    score: f64,
    /// The cells the table must print for its 5-hour and weekly windows.
    five_hour: &'static str,
    weekly: &'static str,
}

/// The vectors the table test records, with the words the ideal-burn marker
/// puts on each window. Each one's share is far from its marker, so a few
/// seconds between the recording and the command change no word; the
/// "midpoint at pace" vector, exactly at its marker, is left out for that.
const TABLE_VECTORS: [(&str, &str, &str); 6] = [
    ("under pace, weekly healthy", "20% under", "40% under"),
    ("over pace, one hour into the window", "90% over", "-"),
    ("nothing used scores 0", "0% under", "-"),
    ("depleted five-hour window", "100% full", "-"),
    (
        "depleted weekly window overrides a light five-hour window",
        "10% under",
        "100% full",
    ),
    ("no five-hour window is unknown", "-", "30% under"),
];

/// The shared vectors' fixture.
fn vectors() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../ah-account-limits/tests/fixtures/pacing/vectors.json"
    ))
    .expect("the shared pacing vectors")
}

/// The observations of the vector `vector`, as account `account_id` on
/// `device`, moved by `shift_ms`.
fn vector_observations(
    vector: &serde_json::Value,
    account_id: &str,
    device: &str,
    shift_ms: i64,
) -> Vec<WindowObservation> {
    vector["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .enumerate()
        .map(|(index, window)| {
            let observed = window["observed_at_ms"].as_i64().expect("observed") + shift_ms;
            WindowObservation {
                values: WindowValues {
                    account_id: account_id.to_string(),
                    agent: "claude".to_string(),
                    limit_provider: LimitProvider::Anthropic,
                    window_kind: WindowKind::parse(window["window_kind"].as_str().expect("kind"))
                        .expect("a window kind"),
                    scope: window["scope"].as_str().unwrap_or_default().to_string(),
                    label: None,
                    used_percent: window["used_percent"].as_f64(),
                    used: None,
                    limit_value: None,
                    unit: None,
                    status: WindowStatus::parse(window["status"].as_str().expect("status"))
                        .expect("a status"),
                    reset_at_ms: window["reset_at_ms"].as_i64().map(|reset| reset + shift_ms),
                    window_seconds: window["window_seconds"].as_i64(),
                    observed_at_ms: observed,
                    source: LimitSource::ProxyHeader,
                    source_detail: Some("anthropic-ratelimit-unified".to_string()),
                    device_id: device.to_string(),
                    observation_id: ObservationId::derived(
                        observed,
                        format!("{account_id}-{index}").as_bytes(),
                    ),
                },
                observed_at_raw_ms: observed,
                reset_basis: ResetBasis::Absolute,
            }
        })
        .collect()
}

/// AL42: `ah account-limits --json` on device B equals the hub's list, marked
/// `view.origin` `hub`; the table lists A's and B's accounts in the
/// underutilization order of the shared pacing vectors, with `under`, `over`
/// and `full` where the vectors put them, and exits 0. B's daemon is stopped
/// first: the command needs none, and starts none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al42_account_limits_lists_the_fleet_from_the_hub() {
    let fixture = vectors();
    let vector_now = fixture["now_ms"].as_i64().expect("now_ms");
    let all = fixture["vectors"].as_array().expect("vectors");
    let mut seeded: Vec<(Seeded, &serde_json::Value)> = Vec::new();
    for (index, (name, five_hour, weekly)) in TABLE_VECTORS.iter().enumerate() {
        let vector = all
            .iter()
            .find(|vector| vector["name"] == *name)
            .unwrap_or_else(|| panic!("the shared vector {name:?}"));
        let expected = &vector["expected"];
        seeded.push((
            Seeded {
                account_id: format!("claude:al42-v{index}"),
                rank: match (
                    expected["state"].as_str().expect("state"),
                    expected["depleted_window"].as_str(),
                ) {
                    ("paced", _) => 0,
                    ("unknown", _) => 1,
                    (_, Some("weekly")) => 2,
                    _ => 3,
                },
                score: expected["score"].as_f64().unwrap_or(0.0),
                five_hour,
                weekly,
            },
            vector,
        ));
    }
    // Even vectors on A, odd ones on B.
    let names = |parity: usize| -> Vec<String> {
        seeded
            .iter()
            .enumerate()
            .filter(|(index, _)| index % 2 == parity)
            .map(|(_, (seed, _))| seed.account_id.trim_start_matches("claude:").to_string())
            .collect()
    };
    let accounts = |names: Vec<String>| -> Vec<Account> {
        names
            .into_iter()
            .map(|name| Account::new(name, AgentSoftware::Claude))
            .collect()
    };
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let a = start_workstation(
        "al42-a-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        accounts(names(0)),
        &[],
    )
    .await;
    let mut b = start_workstation(
        "al42-b-",
        &hub.url(),
        KEY_B,
        DEVICE_B,
        0,
        accounts(names(1)),
        &[],
    )
    .await;
    let shift = now_ms() - vector_now;
    for (index, (seed, vector)) in seeded.iter().enumerate() {
        let (node, device) = if index % 2 == 0 {
            (&a, DEVICE_A)
        } else {
            (&b, DEVICE_B)
        };
        for observation in vector_observations(vector, &seed.account_id, device, shift) {
            record(node, &observation, now_ms()).await;
        }
    }
    let windows_of =
        |vector: &serde_json::Value| vector["windows"].as_array().expect("windows").len();
    wait_until(
        "the hub lists every recorded window",
        &[&hub.node, &a, &b],
        || async {
            let list = hub.list(KEY_B).await;
            seeded.iter().all(|(seed, vector)| {
                account(&list, &seed.account_id)
                    .is_some_and(|account| account.windows.len() == windows_of(vector))
            })
        },
    )
    .await;

    b.stop();
    assert!(!daemon_alive(&b), "B's daemon is stopped");

    let json = b.run(&["account-limits", "--json"]).await;
    assert_eq!(json.code, Some(0), "{}\n{}", json.stdout, json.stderr);
    let printed: AccountLimitsList = serde_json::from_str(&json.stdout).expect("the JSON list");
    let view = printed.view.as_ref().expect("the list carries its view");
    assert_eq!(view.origin, "hub");
    assert_eq!(view.hub.as_deref(), Some("hub"));
    let on_hub = hub.list(KEY_B).await;
    assert_eq!(account_ids(&printed), account_ids(&on_hub));
    assert_eq!(
        account_limits_fleet::listed(&printed),
        account_limits_fleet::listed(&on_hub),
        "the hub's windows, each with its device"
    );
    for listed in &on_hub.accounts {
        let ours = account(&printed, &listed.account_id).expect("listed");
        let devices = |account: &AccountLimits| {
            let mut devices: Vec<String> =
                account.credentials.iter().map(|facts| facts.device_id.clone()).collect();
            devices.sort();
            devices
        };
        assert_eq!(devices(ours), devices(listed), "{}", listed.account_id);
    }

    let table = b.run(&["account-limits"]).await;
    assert_eq!(table.code, Some(0), "{}\n{}", table.stdout, table.stderr);
    let mut lines = table.stdout.lines();
    let title = lines.next().expect("a title");
    assert!(
        title.starts_with("Fleet view from hub hub · "),
        "{}",
        table.stdout
    );
    let header = lines.next().expect("a header");
    for column in ["ACCOUNT", "5H", "WEEKLY", "RESETS IN", "RESETS", "DATA"] {
        assert!(header.contains(column), "{header}");
    }
    assert!(!header.contains("BANKABLE"), "{header}");
    let rows: Vec<&str> = lines.filter(|line| line.starts_with("claude:al42-v")).collect();
    let printed_order: Vec<&str> = rows
        .iter()
        .map(|line| line.split_whitespace().next().expect("an account"))
        .collect();
    let mut expected: Vec<&Seeded> = seeded.iter().map(|(seed, _)| seed).collect();
    expected.sort_by(|x, y| {
        x.rank
            .cmp(&y.rank)
            .then(x.score.total_cmp(&y.score))
            .then_with(|| x.account_id.cmp(&y.account_id))
    });
    let expected_order: Vec<&str> = expected.iter().map(|seed| seed.account_id.as_str()).collect();
    assert_eq!(printed_order, expected_order, "{}", table.stdout);
    for seed in &expected {
        let row = rows
            .iter()
            .find(|line| line.split_whitespace().next() == Some(seed.account_id.as_str()))
            .expect("a row");
        // ACCOUNT, then 5H, then WEEKLY, columns two spaces apart.
        let cells: Vec<&str> =
            row.split("  ").map(str::trim).filter(|cell| !cell.is_empty()).collect();
        assert_eq!(cells[1], seed.five_hour, "{}: {row}", seed.account_id);
        assert_eq!(cells[2], seed.weekly, "{}: {row}", seed.account_id);
    }
    assert!(!daemon_alive(&b), "a read started no daemon");
}

/// The shared order vectors' fixture (milestone AL45).
fn order_vectors() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../ah-account-limits/tests/fixtures/pacing/order_vectors.json"
    ))
    .expect("the shared order vectors")
}

/// The account ids of a table's rows that start with `prefix`, in order.
fn printed_ids<'a>(table: &'a str, prefix: &str) -> Vec<&'a str> {
    table
        .lines()
        .filter(|line| line.starts_with(prefix))
        .map(|line| line.split_whitespace().next().expect("an account"))
        .collect()
}

/// AL45 (operator request 2026-11-02): weekly-depleted accounts print in
/// their weekly reset order, soonest first and none stated last, before the
/// 5-hour-depleted ones in their 5-hour reset order, in `ah account-limits`
/// (the default underutilization order and `--sort provider`) and in `ah
/// credentials status` (its default by-provider order, the table and
/// `--json`); the hub's own `sort=provider` list agrees. The accounts are the
/// first shared order vector's, recorded on workstation A with their times
/// moved to now (the vector's account with no window is left out: an account
/// with no reading reaches the hub only through its registry).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al45_weekly_depleted_accounts_print_in_weekly_reset_order() {
    let fixture = order_vectors();
    let vector_now = fixture["now_ms"].as_i64().expect("now_ms");
    let vector = &fixture["vectors"][0];
    let rename = |id: &str| id.replace("claude:", "claude:al45-");
    let seeded: Vec<&serde_json::Value> = vector["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .filter(|row| !row["windows"].as_array().expect("windows").is_empty())
        .collect();
    let seeded_ids: Vec<String> = seeded
        .iter()
        .map(|row| rename(row["account_id"].as_str().expect("id")))
        .collect();
    assert!(seeded.len() >= 8, "the vector lost its accounts");
    let expected = |ids: Vec<&serde_json::Value>| -> Vec<String> {
        ids.into_iter()
            .map(|id| rename(id.as_str().expect("an id")))
            .filter(|id| seeded_ids.contains(id))
            .collect()
    };
    let by_score = expected(
        vector["expected"]["underutilization"]
            .as_array()
            .expect("order")
            .iter()
            .collect(),
    );
    let by_provider = expected(
        vector["expected"]["provider"]
            .as_array()
            .expect("groups")
            .iter()
            .flat_map(|group| group["accounts"].as_array().expect("accounts").iter())
            .collect(),
    );
    // The new level is what these lists test: four weekly-depleted accounts
    // in reset order, the one with no reset last.
    assert_eq!(
        &by_provider[..4],
        [
            "claude:al45-wk-soon",
            "claude:al45-wk-mid",
            "claude:al45-wk-late",
            "claude:al45-wk-none"
        ]
    );

    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let accounts: Vec<Account> = seeded_ids
        .iter()
        .map(|id| {
            Account::new(
                id.trim_start_matches("claude:").to_string(),
                AgentSoftware::Claude,
            )
        })
        .collect();
    let a = start_workstation("al45-a-", &hub.url(), KEY_A, DEVICE_A, 0, accounts, &[]).await;
    let shift = now_ms() - vector_now;
    for (row, account_id) in seeded.iter().zip(&seeded_ids) {
        for observation in vector_observations(row, account_id, DEVICE_A, shift) {
            record(&a, &observation, now_ms()).await;
        }
    }
    let windows_of = |row: &serde_json::Value| row["windows"].as_array().expect("windows").len();
    wait_until(
        "the hub lists every recorded window",
        &[&hub.node, &a],
        || async {
            let list = hub.list(KEY_A).await;
            seeded.iter().zip(&seeded_ids).all(|(row, id)| {
                account(&list, id).is_some_and(|account| account.windows.len() == windows_of(row))
            })
        },
    )
    .await;

    // The hub's own `sort=provider` order (what `ah credentials status`
    // asks for), before any client re-sorts it.
    let served: AccountLimitsList = reqwest::Client::new()
        .get(format!("{}/api/v1/account-limits?sort=provider", hub.url()))
        .header("Authorization", format!("ApiKey {KEY_A}"))
        .send()
        .await
        .expect("reach the hub")
        .json()
        .await
        .expect("the hub's list");
    let served_ids: Vec<String> = served
        .accounts
        .iter()
        .map(|account| account.account_id.clone())
        .filter(|id| seeded_ids.contains(id))
        .collect();
    assert_eq!(served_ids, by_provider, "the hub's sort=provider");

    let table = a.run(&["account-limits"]).await;
    assert_eq!(table.code, Some(0), "{}\n{}", table.stdout, table.stderr);
    assert_eq!(
        printed_ids(&table.stdout, "claude:al45-"),
        by_score,
        "ah account-limits\n{}",
        table.stdout
    );
    let table = a.run(&["account-limits", "--sort", "provider"]).await;
    assert_eq!(table.code, Some(0), "{}\n{}", table.stdout, table.stderr);
    assert_eq!(
        printed_ids(&table.stdout, "claude:al45-"),
        by_provider,
        "ah account-limits --sort provider\n{}",
        table.stdout
    );
    let (stdout, _) = a.status(&[]).await;
    assert_eq!(
        printed_ids(&stdout, "claude:al45-"),
        by_provider,
        "ah credentials status\n{stdout}"
    );
    let (stdout, _) = a.status(&["--json"]).await;
    let printed: AccountLimitsList = serde_json::from_str(&stdout).expect("the JSON list");
    let printed: Vec<String> = printed
        .accounts
        .into_iter()
        .map(|account| account.account_id)
        .filter(|id| seeded_ids.contains(id))
        .collect();
    assert_eq!(printed, by_provider, "ah credentials status --json");
}

/// AL42: with the hub stopped, `ah account-limits` prints the local copy, the
/// fallback line on stderr naming the hub and the copy's time, and exits 3;
/// `--json` carries `view.origin` `local_fallback`; `--no-fallback` prints
/// nothing and exits 4; `--local` prints the copy and exits 0; `--hub
/// https://example.com` exits 2; with no hub configured, exit 0 and the
/// no-hub line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al42_the_cli_falls_back_marked_and_exits_3() {
    let mut hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let mut b = start_workstation(
        "al42-f-",
        &hub.url(),
        KEY_B,
        DEVICE_B,
        0,
        account_limits_fleet::claude_accounts(&["work-b"]),
        &[],
    )
    .await;
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-b", 33.0, "al42-fallback"),
        now_ms(),
    )
    .await;
    wait_until("the hub lists B's reading", &[&hub.node, &b], || async {
        lists_device_reading(&hub.list(KEY_B).await, DEVICE_B, "claude:work-b", 33.0)
    })
    .await;
    wait_connected(&b, &hub).await;
    let hub_up = b.run(&["account-limits"]).await;
    assert_eq!(hub_up.code, Some(0), "{}\n{}", hub_up.stdout, hub_up.stderr);

    hub.node.stop();
    // B's daemon runs: the copy is its `?view=local` routes.
    let table = b.run(&["account-limits"]).await;
    assert_eq!(table.code, Some(3), "{}\n{}", table.stdout, table.stderr);
    assert!(table.stdout.contains("claude:work-b"), "{}", table.stdout);
    assert!(table.stdout.contains("33% under"), "{}", table.stdout);
    assert!(
        table.stderr.contains("Hub hub unreachable since ")
            && table.stderr.contains("; showing this device's local copy as of "),
        "{}",
        table.stderr
    );
    assert!(!table.stdout.contains("Fleet view"), "{}", table.stdout);

    let json = b.run(&["account-limits", "--json"]).await;
    assert_eq!(json.code, Some(3), "{}\n{}", json.stdout, json.stderr);
    let printed: AccountLimitsList = serde_json::from_str(&json.stdout).expect("the JSON list");
    let view = printed.view.as_ref().expect("the view");
    assert_eq!(view.origin, "local_fallback");
    assert_eq!(view.hub.as_deref(), Some("hub"));
    assert_eq!(view.reason.as_deref(), Some("unreachable"));
    assert!(
        view.as_of_ms.is_some() && view.hub_unreachable_since_ms.is_some(),
        "{view:?}"
    );
    assert!(lists_device_reading(
        &printed,
        DEVICE_B,
        "claude:work-b",
        33.0
    ));

    let none = b.run(&["account-limits", "--no-fallback"]).await;
    assert_eq!(none.code, Some(4), "{}\n{}", none.stdout, none.stderr);
    assert!(none.stdout.is_empty(), "nothing printed: {}", none.stdout);
    assert!(none.stderr.contains("--no-fallback"), "{}", none.stderr);

    let local = b.run(&["account-limits", "--local", "--json"]).await;
    assert_eq!(local.code, Some(0), "{}\n{}", local.stdout, local.stderr);
    let printed: AccountLimitsList = serde_json::from_str(&local.stdout).expect("the JSON list");
    assert_eq!(origin_of(&printed), Some("local"));
    assert!(lists_device_reading(
        &printed,
        DEVICE_B,
        "claude:work-b",
        33.0
    ));

    let url = b.run(&["account-limits", "--hub", "https://example.com"]).await;
    assert_eq!(url.code, Some(2), "{}\n{}", url.stdout, url.stderr);
    assert!(url.stdout.is_empty(), "{}", url.stdout);
    let unknown = b.run(&["account-limits", "--hub", "al42-no-such-hub"]).await;
    assert_eq!(
        unknown.code,
        Some(2),
        "{}\n{}",
        unknown.stdout,
        unknown.stderr
    );

    // Without a daemon the copy is the database, read-only: still marked.
    b.stop();
    let offline = b.run(&["account-limits", "--json"]).await;
    assert_eq!(
        offline.code,
        Some(3),
        "{}\n{}",
        offline.stdout,
        offline.stderr
    );
    let printed: AccountLimitsList = serde_json::from_str(&offline.stdout).expect("the JSON list");
    assert_eq!(origin_of(&printed), Some("local_fallback"));
    assert!(lists_device_reading(
        &printed,
        DEVICE_B,
        "claude:work-b",
        33.0
    ));
    assert!(!daemon_alive(&b), "the fallback started no daemon");

    // No hub configured: this device's data, exit 0.
    let lone = Node::new(
        "al42-n-",
        "",
        account_limits_fleet::claude_accounts(&["work-n"]),
    )
    .await;
    let alone = lone.run(&["account-limits"]).await;
    assert_eq!(alone.code, Some(0), "{}\n{}", alone.stdout, alone.stderr);
    assert!(
        alone.stderr.contains("This device's data only (no hub configured)"),
        "{}",
        alone.stderr
    );
    assert!(alone.stdout.contains("claude:work-n"), "{}", alone.stdout);
    hub.spawn().await;
}

/// The next NDJSON line of a watch, within `within`.
async fn next_event(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    within: Duration,
) -> Option<serde_json::Value> {
    let line = tokio::time::timeout(within, lines.next_line()).await.ok()?.ok()??;
    Some(serde_json::from_str(&line).expect("an NDJSON line"))
}

/// AL42: `ah account-limits --watch --json` prints the `snapshot` with
/// `view` `hub`, a `window_updated` for a reading recorded on daemon A, then
/// `view` `local_fallback` and a `snapshot` when the hub is stopped; Ctrl-C
/// (SIGINT) exits 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al42_watch_follows_the_hub_and_its_outage() {
    let mut hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let a = start_workstation(
        "al42-wa-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        account_limits_fleet::claude_accounts(&["work-a"]),
        &[],
    )
    .await;
    let b = start_workstation(
        "al42-wb-",
        &hub.url(),
        KEY_B,
        DEVICE_B,
        0,
        account_limits_fleet::claude_accounts(&["work-b"]),
        &[],
    )
    .await;
    wait_connected(&a, &hub).await;
    wait_connected(&b, &hub).await;

    let mut command = tokio::process::Command::from({
        let mut command = b.base_command();
        command
            .env_remove("RUST_LOG")
            .args(["account-limits", "--watch", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    });
    command.kill_on_drop(true);
    let mut child = command.spawn().expect("spawn the watch");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut seen: Vec<serde_json::Value> = Vec::new();

    let first = next_event(&mut lines, Duration::from_secs(30)).await.expect("the first event");
    assert_eq!(first["event"], "snapshot", "{first}");
    assert_eq!(first["data"]["view"]["origin"], "hub", "{first}");
    seen.push(first);

    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 58.0, "al42-watch"),
        now_ms(),
    )
    .await;
    let updated = loop {
        let event = next_event(&mut lines, Duration::from_secs(30))
            .await
            .unwrap_or_else(|| panic!("no window_updated for A's reading: {seen:?}\n{}", a.logs()));
        seen.push(event.clone());
        if event["event"] == "window_updated" && event["data"]["account_id"] == "claude:work-a" {
            break event;
        }
    };
    assert_eq!(
        updated["data"]["window"]["device_id"], DEVICE_A,
        "{updated}"
    );
    assert_eq!(updated["data"]["window"]["used_percent"], 58.0, "{updated}");

    hub.node.stop();
    let view = loop {
        let event = next_event(&mut lines, Duration::from_secs(25))
            .await
            .unwrap_or_else(|| panic!("no view event after the hub stopped: {seen:?}"));
        seen.push(event.clone());
        if event["event"] == "view" {
            break event;
        }
    };
    assert_eq!(view["data"]["origin"], "local_fallback", "{view}");
    assert_eq!(view["data"]["hub"], "hub", "{view}");
    let snapshot = next_event(&mut lines, Duration::from_secs(30))
        .await
        .unwrap_or_else(|| panic!("no snapshot after the view: {seen:?}"));
    assert_eq!(snapshot["event"], "snapshot", "{snapshot}");
    assert_eq!(
        snapshot["data"]["view"]["origin"], "local_fallback",
        "{snapshot}"
    );

    let pid = child.id().expect("the watch runs");
    let interrupted = std::process::Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .expect("send SIGINT");
    assert!(interrupted.success());
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("the watch ends on Ctrl-C")
        .expect("its status");
    assert_eq!(status.code(), Some(0), "Ctrl-C ends a watch with 0");
    hub.spawn().await;
}

/// The fixture provider (`ah-cred-test-server` as `api.anthropic.com`), its
/// resets moved into the future.
async fn usage_provider() -> (
    ah_cred_test_server::AppState,
    String,
    tokio::task::JoinHandle<()>,
) {
    let state = ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, task) = ah_cred_test_server::serve(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        state.clone(),
    )
    .await
    .expect("serve the usage fixture");
    let mut body = ah_cred_test_server::usage::anthropic_usage_body();
    let in_two_hours = (Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let in_three_days = (Utc::now() + chrono::Duration::days(3)).to_rfc3339();
    body["five_hour"]["resets_at"] = in_two_hours.into();
    for key in ["seven_day", "seven_day_opus", "seven_day_sonnet"] {
        body[key]["resets_at"] = in_three_days.clone().into();
    }
    use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
    state.set_usage_script(
        UsageScript::default().with(UsageFixture::Anthropic, UsageReply::json(body)),
    );
    (state, format!("http://{address}"), task)
}

/// A workstation whose `name` account holds an invented OAuth login whose
/// usage calls go to `provider`, with unattended refreshes off.
async fn workstation_with_login(
    prefix: &str,
    hub: &Hub,
    key: &str,
    device: &str,
    name: &str,
    provider: &str,
) -> Node {
    let login = Account::new(name.to_string(), AgentSoftware::Claude);
    let mut node = Node::new(
        prefix,
        &format!(
            "{}auto-refresh = false\n",
            workstation_config(&hub.url(), key)
        ),
        vec![login.clone()],
    )
    .await;
    ah_credentials::storage::write_account_credentials(
        &credentials_of(node.home()),
        &login,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": AL42_ACCESS,
            "refreshToken": AL42_REFRESH,
            "expiresAt": now_ms() + 6 * HOUR_MS
        }}),
        None,
        None,
    )
    .await
    .expect("write the OAuth fixture");
    start_as_workstation(
        &mut node,
        device,
        0,
        &[(
            ah_account_limits::api_collectors::ANTHROPIC_BASE_URL_OVERRIDE_ENV,
            provider,
        )],
    )
    .await;
    node
}

/// AL42: `ah credentials status --json` on B lists A's credential facts (from
/// the hub); `--refresh claude:work-a` against the fixture provider waits for
/// `refresh_pushed` and prints the refreshed reading as the hub holds it;
/// `--history 5h` lists A's and B's readings from the hub.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al42_credentials_status_reads_the_hub_and_refreshes_through_the_daemon() {
    let (provider, provider_url, _provider_task) = usage_provider().await;
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    // A holds `work-a` as an invented setup token, which its daemon derives
    // credential facts from (AL6); B holds an OAuth login of the same name.
    let work_a = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let mut a = Node::new(
        "al42-ca-",
        &workstation_config(&hub.url(), KEY_A),
        vec![work_a.clone()],
    )
    .await;
    let expires = Utc
        .timestamp_millis_opt(now_ms() + 300 * 24 * HOUR_MS)
        .single()
        .expect("a time");
    ah_credentials::storage::write_account_credentials(
        &credentials_of(a.home()),
        &work_a,
        &serde_json::json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "al42-invented-setup-token-not-a-secret",
            "token_kind": "setup-token",
            "expires_at": expires.to_rfc3339()
        }),
        None,
        None,
    )
    .await
    .expect("write the setup token fixture");
    start_as_workstation(&mut a, DEVICE_A, 0, &[]).await;
    let b =
        workstation_with_login("al42-cb-", &hub, KEY_B, DEVICE_B, "work-a", &provider_url).await;
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 21.0, "al42-hist-a"),
        now_ms(),
    )
    .await;
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-a", 24.0, "al42-hist-b"),
        now_ms(),
    )
    .await;
    wait_until(
        "the hub has both readings and A's facts",
        &[&hub.node, &a, &b],
        || async {
            let list = hub.list(KEY_B).await;
            let facts = account(&list, "claude:work-a").is_some_and(|account| {
                account.credentials.iter().any(|facts| facts.device_id == DEVICE_A)
            });
            facts && hub_history_devices(&hub, "claude%3Awork-a").await.len() == 2
        },
    )
    .await;
    wait_connected(&b, &hub).await;

    let (stdout, _) = b.status(&["--json"]).await;
    let printed: AccountLimitsList = serde_json::from_str(&stdout).expect("the JSON list");
    assert_eq!(origin_of(&printed), Some("hub"), "{stdout}");
    let listed = account(&printed, "claude:work-a").expect("work-a");
    assert!(
        listed.credentials.iter().any(|facts| facts.device_id == DEVICE_A),
        "A's facts, from the hub: {listed:?}"
    );

    let asked_at = now_ms();
    let (stdout, stderr) = b.status(&["claude:work-a", "--refresh", "--json"]).await;
    let printed: AccountLimitsList = serde_json::from_str(&stdout).expect("the JSON list");
    assert_eq!(origin_of(&printed), Some("hub"), "{stdout}");
    let refreshed = account(&printed, "claude:work-a").expect("work-a");
    assert!(
        refreshed.windows.iter().any(|window| window.device_id == DEVICE_B
            && window.source == "provider_api"
            && window.observed_at_ms >= asked_at - MINUTE_MS),
        "the hub's view holds the refreshed reading: {refreshed:?}\n{stderr}"
    );
    assert!(stderr.contains("refresh claude:work-a:"), "{stderr}");
    assert!(provider.usage_calls().get("anthropic").copied().unwrap_or(0) >= 1);

    let (stdout, _) = b.status(&["claude:work-a", "--history", "5h", "--json"]).await;
    let history: ah_rest_api_contract::AccountLimitHistory =
        serde_json::from_str(&stdout).expect("the history");
    assert_eq!(
        history.view.as_ref().map(|view| view.origin.as_str()),
        Some("hub"),
        "{stdout}"
    );
    let devices: std::collections::BTreeSet<&str> =
        history.rows.iter().map(|row| row.device_id.as_str()).collect();
    assert!(
        devices.contains(DEVICE_A) && devices.contains(DEVICE_B),
        "every device's readings: {devices:?}"
    );
}

/// AL42: seeded secrets (B's OAuth tokens and both hub keys) appear in no
/// stdout, stderr or `--json` output of any form (the table, ACCOUNT,
/// `--history`), in either origin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al42_cli_output_carries_no_secret() {
    let (_provider, provider_url, _provider_task) = usage_provider().await;
    let mut hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let b = workstation_with_login("al42-s-", &hub, KEY_B, DEVICE_B, "work-b", &provider_url).await;
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-b", 27.0, "al42-secret"),
        now_ms(),
    )
    .await;
    wait_until("the hub lists B's reading", &[&hub.node, &b], || async {
        lists_device_reading(&hub.list(KEY_B).await, DEVICE_B, "claude:work-b", 27.0)
    })
    .await;
    wait_connected(&b, &hub).await;

    // Vacuity: the secrets are where a leak would come from. B's catalog
    // entry holds the hub's key, and its store holds the OAuth tokens.
    let config = std::fs::read_to_string(b.home().join("config.toml")).expect("B's config");
    assert!(
        config.contains(KEY_B),
        "B's catalog entry holds the hub's key"
    );
    let stored = ah_credentials::storage::read_account_credentials(
        &credentials_of(b.home()),
        &Account::new("work-b".to_string(), AgentSoftware::Claude),
        None,
    )
    .await
    .expect("B's stored login");
    let stored = serde_json::to_string(&stored).expect("the payload");
    assert!(stored.contains(AL42_ACCESS) && stored.contains(AL42_REFRESH));

    let markers = [AL42_ACCESS, AL42_REFRESH, KEY_A, KEY_B];
    let forms: [&[&str]; 6] = [
        &["account-limits"],
        &["account-limits", "--json"],
        &["account-limits", "claude:work-b"],
        &["account-limits", "claude:work-b", "--json"],
        &["account-limits", "claude:work-b", "--history", "5h"],
        &[
            "account-limits",
            "claude:work-b",
            "--history",
            "5h",
            "--json",
        ],
    ];
    let mut codes = Vec::new();
    for round in ["hub", "fallback"] {
        if round == "fallback" {
            hub.node.stop();
        }
        for form in forms {
            let ran = b.run(form).await;
            codes.push(ran.code);
            let expected = if round == "hub" { Some(0) } else { Some(3) };
            assert_eq!(
                ran.code, expected,
                "{form:?}\n{}\n{}",
                ran.stdout, ran.stderr
            );
            assert!(ran.stdout.contains("work-b"), "{form:?}: {}", ran.stdout);
            for marker in markers {
                assert!(
                    !ran.stdout.contains(marker) && !ran.stderr.contains(marker),
                    "{form:?} in the {round} round prints secret material"
                );
            }
        }
        // The same for the other verb, which shares the reader.
        let status = b.run(&["credentials", "status", "--json"]).await;
        for marker in markers {
            assert!(!status.stdout.contains(marker) && !status.stderr.contains(marker));
        }
        // The error paths: a usage error (exit 2: a catalog name the
        // configuration does not have, a URL) and, with the hub stopped,
        // nothing printed (exit 4: --no-fallback), for both verbs.
        let mut errors: Vec<(&[&str], i32)> = vec![
            (&["account-limits", "--hub", "al42-no-such-hub"], 2),
            (&["account-limits", "--hub", "https://example.com"], 2),
            (&["credentials", "status", "--hub", "al42-no-such-hub"], 2),
        ];
        if round == "fallback" {
            errors.push((&["account-limits", "--no-fallback"], 4));
            errors.push((&["account-limits", "--no-fallback", "--json"], 4));
            errors.push((&["credentials", "status", "--no-fallback"], 4));
        }
        for (form, expected) in errors {
            let ran = b.run(form).await;
            codes.push(ran.code);
            assert_eq!(
                ran.code,
                Some(expected),
                "{form:?}\n{}\n{}",
                ran.stdout,
                ran.stderr
            );
            assert!(!ran.stderr.is_empty(), "{form:?} says why on stderr");
            for marker in markers {
                assert!(
                    !ran.stdout.contains(marker) && !ran.stderr.contains(marker),
                    "{form:?} in the {round} round prints secret material"
                );
            }
        }
        // A watch, as NDJSON and as the redrawn table, until its first
        // snapshot (and, for the table, a redraw), then Ctrl-C.
        for form in [
            &["account-limits", "--watch", "--json"][..],
            &["account-limits", "--watch"][..],
        ] {
            let (stdout, stderr, code) = watch_until_shown(&b, form, "work-b").await;
            assert_eq!(code, Some(0), "{form:?}\n{stdout}\n{stderr}");
            assert!(stdout.contains("work-b"), "{form:?}: {stdout}");
            for marker in markers {
                assert!(
                    !stdout.contains(marker) && !stderr.contains(marker),
                    "{form:?} in the {round} round prints secret material"
                );
            }
        }
    }
    assert!(
        codes.contains(&Some(0))
            && codes.contains(&Some(2))
            && codes.contains(&Some(3))
            && codes.contains(&Some(4)),
        "every exit status the forms reach: {codes:?}"
    );
    hub.spawn().await;
}

/// Run the watch `args` on `node` until a stdout line contains `shown`, plus
/// a second line (a redraw or an event), then send SIGINT and collect the
/// whole output and the exit status.
async fn watch_until_shown(
    node: &Node,
    args: &[&str],
    shown: &str,
) -> (String, String, Option<i32>) {
    use tokio::io::AsyncReadExt as _;
    let mut command = tokio::process::Command::from({
        let mut command = node.base_command();
        command
            .env_remove("RUST_LOG")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    });
    command.kill_on_drop(true);
    let mut child = command.spawn().expect("spawn the watch");
    let mut stderr_pipe = child.stderr.take().expect("stderr");
    let stderr_task = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr_pipe.read_to_string(&mut text).await;
        text
    });
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut stdout = String::new();
    let mut seen = false;
    // The table is redrawn every second, each redraw ending in "updated
    // HH:MM:SS"; two of them show the periodic redraw ran too. NDJSON has
    // no periodic frame: its snapshot is enough.
    let redraws_wanted = if args.contains(&"--json") { 0 } else { 2 };
    let mut redraws = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !(seen && redraws >= redraws_wanted) {
        let line = tokio::time::timeout_at(deadline, lines.next_line()).await;
        let Ok(Ok(Some(line))) = line else { break };
        seen |= line.contains(shown);
        if line.starts_with("updated ") {
            redraws += 1;
        }
        stdout.push_str(&line);
        stdout.push('\n');
    }
    assert!(
        seen && redraws >= redraws_wanted,
        "{args:?} showed no {shown:?} ({redraws} redraws) within 30 s: {stdout}"
    );
    let pid = child.id().expect("the watch runs");
    let interrupted = std::process::Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .expect("send SIGINT");
    assert!(interrupted.success());
    while let Ok(Ok(Some(line))) =
        tokio::time::timeout(Duration::from_secs(30), lines.next_line()).await
    {
        stdout.push_str(&line);
        stdout.push('\n');
    }
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("the watch ends on Ctrl-C")
        .expect("its status");
    let stderr = stderr_task.await.expect("the stderr reader");
    (stdout, stderr, status.code())
}

/// The devices of the hub's own 5-hour history of `account_path` (the
/// percent-encoded account id), read with B's key: what the CLI's
/// `--history` must show once the pushes are in.
async fn hub_history_devices(hub: &Hub, account_path: &str) -> std::collections::BTreeSet<String> {
    let Ok(response) = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/account-limits/{account_path}/history?window_kind=rolling_5h",
            hub.url()
        ))
        .header("Authorization", format!("ApiKey {KEY_B}"))
        .send()
        .await
    else {
        return Default::default();
    };
    let Ok(history) = response.json::<ah_rest_api_contract::AccountLimitHistory>().await else {
        return Default::default();
    };
    history.rows.into_iter().map(|row| row.device_id).collect()
}

/// AL48 (operator 2026-11-03): a verified Ultra account with no 5-hour
/// limit reads `no 5h cap` in the 5H cell of `ah account-limits` and `ah
/// credentials status`, never its stale 5-hour share, and its plan reads
/// `Ultra`; `--json` carries the served `five_hour_limit` (`absent`, its
/// usage-API evidence) and `plan`, and leaves the superseded 5-hour window
/// out; the one-account detail names the absent limit and its evidence. A
/// Max account beside it reads exactly as before.
///
/// The Ultra account (registry plan tier `max_20x`) has a stale 5-hour
/// reading at 93 %, a weekly reading, and the usage API's `absent` marker
/// recorded after the 5-hour reading, as the usage collector writes it
/// (`ah_account_limits::five_hour_marker_observation`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al48_a_verified_ultra_account_reads_no_5h_cap() {
    const ULTRA: &str = "claude:al48-ultra";
    const MAX: &str = "claude:al48-max";
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let mut ultra = Account::new("al48-ultra".to_string(), AgentSoftware::Claude);
    ultra.telemetry.plan_tier = Some("max_20x".to_string());
    let mut max = Account::new("al48-max".to_string(), AgentSoftware::Claude);
    max.telemetry.plan_tier = Some("max_5x".to_string());
    let a = start_workstation(
        "al48-a-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        vec![ultra, max],
        &[],
    )
    .await;

    let now = now_ms();
    let window =
        |account: &str, kind: WindowKind, used: f64, observed: i64, reset: i64, seed: &str| {
            let mut observation = reading(
                DEVICE_A,
                account,
                kind,
                used,
                observed,
                reset,
                ResetBasis::Absolute,
                seed,
            );
            if kind == WindowKind::Weekly {
                observation.values.window_seconds = Some(604_800);
            }
            observation
        };
    let readings = [
        window(
            ULTRA,
            WindowKind::Rolling5h,
            93.0,
            now - 10 * MINUTE_MS,
            now + 2 * HOUR_MS,
            "al48-ultra-5h",
        ),
        window(
            ULTRA,
            WindowKind::Weekly,
            10.0,
            now - 10 * MINUTE_MS,
            now + 5 * 24 * HOUR_MS,
            "al48-ultra-weekly",
        ),
        window(
            MAX,
            WindowKind::Rolling5h,
            42.0,
            now - 10 * MINUTE_MS,
            now + 2 * HOUR_MS,
            "al48-max-5h",
        ),
        window(
            MAX,
            WindowKind::Weekly,
            30.0,
            now - 10 * MINUTE_MS,
            now + 5 * 24 * HOUR_MS,
            "al48-max-weekly",
        ),
        ah_account_limits::five_hour_marker_observation(
            &ah_account_limits::ObservedAccount {
                account_id: ULTRA.to_string(),
                agent: "claude".to_string(),
                limit_provider: LimitProvider::Anthropic,
            },
            ah_account_limits::FiveHourSignal::UsageApi,
            ah_account_limits::FiveHourVerdict::Absent,
            LimitSource::ProviderApi,
            Some("/api/oauth/usage".to_string()),
            DEVICE_A,
            now - 5 * MINUTE_MS,
        ),
    ];
    for observation in &readings {
        record(&a, observation, now_ms()).await;
    }
    wait_until(
        "the hub serves the absent 5-hour limit and both plans",
        &[&hub.node, &a],
        || async {
            let list = hub.list(KEY_A).await;
            let served = |id: &str| account(&list, id).cloned();
            match (served(ULTRA), served(MAX)) {
                (Some(ultra), Some(max)) => {
                    ultra.five_hour_limit.as_ref().is_some_and(|limit| limit.state == "absent")
                        && ultra.windows.iter().any(|window| window.window_kind == "weekly")
                        && ultra.plan_tier.as_deref() == Some("max_20x")
                        && max.windows.len() == 2
                        && max.plan_tier.as_deref() == Some("max_5x")
                }
                _ => false,
            }
        },
    )
    .await;

    // The row of `id` in `table`, and what it must and must not say.
    let row_of = |table: &str, id: &str| -> String {
        table
            .lines()
            .find(|line| line.split_whitespace().next() == Some(id))
            .unwrap_or_else(|| panic!("a row for {id}:\n{table}"))
            .to_string()
    };
    let check_rows = |what: &str, table: &str| {
        let ultra = row_of(table, ULTRA);
        assert!(ultra.contains("no 5h cap"), "{what}: {ultra}\n{table}");
        assert!(
            !ultra.contains("93%"),
            "{what}: the stale 5-hour share: {ultra}"
        );
        assert!(ultra.contains("Ultra"), "{what}: the plan: {ultra}");
        assert!(ultra.contains("10%"), "{what}: the weekly share: {ultra}");
        let max = row_of(table, MAX);
        assert!(!max.contains("no 5h cap"), "{what}: {max}");
        assert!(max.contains("42%") && max.contains("30%"), "{what}: {max}");
        assert!(max.contains("Max"), "{what}: the plan: {max}");
    };

    let table = a.run(&["account-limits"]).await;
    assert_eq!(table.code, Some(0), "{}\n{}", table.stdout, table.stderr);
    check_rows("ah account-limits", &table.stdout);
    // RESETS IN: no 5-hour side for the Ultra account.
    let ultra_row = row_of(&table.stdout, ULTRA);
    assert!(ultra_row.contains(" - · "), "the 5-hour reset: {ultra_row}");
    let (stdout, _) = a.status(&[]).await;
    check_rows("ah credentials status", &stdout);

    for args in [
        &["account-limits", "--json"][..],
        &["credentials", "status", "--json"][..],
    ] {
        let json = a.run(args).await;
        assert_eq!(
            json.code,
            Some(0),
            "{args:?}: {}\n{}",
            json.stdout,
            json.stderr
        );
        let printed: serde_json::Value = serde_json::from_str(&json.stdout).expect("the JSON list");
        let listed = |id: &str| -> serde_json::Value {
            printed["accounts"]
                .as_array()
                .expect("accounts")
                .iter()
                .find(|account| account["account_id"] == id)
                .unwrap_or_else(|| panic!("{args:?}: {id} listed"))
                .clone()
        };
        let ultra = listed(ULTRA);
        assert_eq!(
            ultra["five_hour_limit"]["state"], "absent",
            "{args:?}: {ultra}"
        );
        assert_eq!(
            ultra["five_hour_limit"]["verified"], true,
            "{args:?}: {ultra}"
        );
        assert_eq!(
            ultra["five_hour_limit"]["evidence"]["signal"], "usage_api",
            "{args:?}: {ultra}"
        );
        assert_eq!(ultra["plan"]["label"], "Ultra", "{args:?}: {ultra}");
        assert!(
            ultra["windows"]
                .as_array()
                .expect("windows")
                .iter()
                .all(|window| window["window_kind"] != "rolling_5h"
                    && window["window_kind"] != "other"),
            "{args:?}: the superseded window or the marker is served: {ultra}"
        );
        let max = listed(MAX);
        assert_ne!(max["five_hour_limit"]["state"], "absent", "{args:?}: {max}");
        assert_eq!(max["plan"]["label"], "Max", "{args:?}: {max}");
    }

    for args in [
        &["account-limits", ULTRA][..],
        &["credentials", "status", ULTRA][..],
    ] {
        let detail = a.run(args).await;
        assert_eq!(
            detail.code,
            Some(0),
            "{args:?}: {}\n{}",
            detail.stdout,
            detail.stderr
        );
        assert!(
            detail.stdout.contains("Verified           no 5-hour limit (usage API, "),
            "{args:?}:\n{}",
            detail.stdout
        );
        assert!(
            !detail.stdout.contains("93%"),
            "{args:?}:\n{}",
            detail.stdout
        );
    }
    let detail = a.run(&["account-limits", MAX]).await;
    assert_eq!(detail.code, Some(0), "{}\n{}", detail.stdout, detail.stderr);
    assert!(
        !detail.stdout.contains("5-hour limit") && !detail.stdout.contains("Verified"),
        "{}",
        detail.stdout
    );
    assert!(detail.stdout.contains("42%"), "{}", detail.stdout);
}
