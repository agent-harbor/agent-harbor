// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The unspent-limits-loss series on the proxy's exporter (milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`; LOSS-T-6, LOSS-INV3 of
//! `specs/Loss-Metrics.md`), the at-risk gauges (milestone LSM3; LOSS-T-7,
//! LOSS-T-8) and what a weekly window counts as (milestone LSM9; the exporter's
//! half of LOSS-T-30 to LOSS-T-33).
//!
//! The test drives the **real** exporter code: `LossFeed` computes the totals
//! with the real detector of `ah_credentials::unspent_loss`, and
//! `render_metrics` writes the whole exposition a Prometheus scrape reads, in
//! which the two families sit among the proxy's others.
//!
//! # Mocks
//!
//! - **The hub's history.** In production the proxy reads the hub's stored
//!   limit history over HTTP (`ServerClient`, `LimitHistorySource`). The hub
//!   is a separate service, so `FixtureHub` serves the recorded-shape fixture
//!   of the detector's own test
//!   (`crates/ah-credentials/tests/fixtures/loss/limit-history-rollover.json`:
//!   synthetic histories in the shape of the history route, invented account
//!   names), replicated over 30 Claude and 3 Codex accounts, which is the
//!   fleet size of the cardinality budget. It counts its reads, which is how
//!   the test shows a scrape does not become a read per account and window.
//! - **The health record** of one account is built by hand: the real episode
//!   is made by live `403` traffic, which `remote_org_refusal_recheck.rs`
//!   already covers end to end. Here it supplies the fault span that makes a
//!   window `unreachable` when the account has no standing record.
//! - **`ScriptedHub`** (the zero-born and pruned-history tests) is the same
//!   stand-in with histories the test edits between scrapes (the LSM9 tests
//!   too, whose histories span weeks): the hub's
//!   pruning (AL18) is the thing under test, and a real hub cannot be told to
//!   prune on cue. Its rows are the fixture's rows shifted by whole weeks.
//! - **`prom_increase`** reimplements, in a dozen lines, what Prometheus'
//!   `increase()` does with two scrapes of a counter (a series absent from the
//!   first has no base and yields nothing; a rise yields the difference; a fall
//!   is a reset and yields the new value). The same rule was checked against
//!   the real `promtool` (see the LSM2 notes of the plan).
//! - **`GatedHub`** (LOSS-T-21, LOSS-T-22) wraps `ScriptedHub` with reads
//!   that wait on a gate the test opens, never answer for chosen accounts, or
//!   fail as an unreachable hub would. A real hub cannot be made slow, dead or
//!   silent on cue, and what is under test is the exporter's independence from
//!   it (LOSS-AREQ6), not the hub.
//! - **The clock** is the `now_ms` the feed is given, and the
//!   `generated_at_ms` of the rendered status: the at-risk test moves both
//!   through fixed instants around the fixture's reset.
//!
//! Every account name and value here is synthetic.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_credentials::account_health::{
    AccountHealthRecord, HealthState, SecondChannelOutcome, SecondChannelResult, UnhealthyCause,
};
use ah_credentials::unspent_loss::{
    EndedWindow, LimitHistorySource, LossLedger, LossTotals, MAX_SERIES, Outcome,
    RESET_TOLERANCE_MS, RecordedStandings, StandingState, WindowClass,
};
use ah_rest_api_contract::{AccountLimitHistory, AccountLimitHistoryRow};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use llm_api_proxy::remote::injection::ServedAccounts;
use llm_api_proxy::remote::loss_metrics::{
    AT_RISK_PROMQL_24H, LossFeed, LossInputs, LossStatus, REFRESH_INTERVAL_MS, REGISTRY_WAIT,
};
use llm_api_proxy::remote::observability::{
    AccountStatus, CaStatus, RemoteStatus, SessionsStatus, SwitchingStatus, TrafficStatus,
    WindowStatus, render_metrics,
};
use serde::Deserialize;

const FIXTURE: &str =
    include_str!("../../ah-credentials/tests/fixtures/loss/limit-history-rollover.json");

const ULL_FAMILIES: [&str; 2] = [
    "ah_llm_proxy_account_unspent_limit_loss_ratio_total",
    "ah_llm_proxy_account_windows_ended_total",
];

#[derive(Deserialize)]
struct Fixture {
    now_ms: i64,
    reset_ms: i64,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    history: AccountLimitHistory,
}

/// Serves the fixture as the hub would, replicated over the fleet.
struct FixtureHub {
    /// Template histories by template account, then window kind.
    templates: BTreeMap<String, BTreeMap<String, AccountLimitHistory>>,
    reads: AtomicUsize,
    /// When set, every history comes back with no rows (a hub that pruned all
    /// of it).
    pruned: std::sync::atomic::AtomicBool,
}

impl FixtureHub {
    fn new(fixture: &Fixture) -> Self {
        let mut templates: BTreeMap<String, BTreeMap<String, AccountLimitHistory>> =
            BTreeMap::new();
        for entry in &fixture.entries {
            let name = entry.history.account_id.split_once(':').expect("id").1.to_string();
            templates
                .entry(name)
                .or_default()
                .insert(entry.history.window_kind.clone(), entry.history.clone());
        }
        Self {
            templates,
            reads: AtomicUsize::new(0),
            pruned: false.into(),
        }
    }

    /// The template account fleet account number `index` replays.
    fn template_of(&self, index: usize) -> &BTreeMap<String, AccountLimitHistory> {
        self.templates.values().nth(index % self.templates.len()).expect("templates")
    }
}

impl LimitHistorySource for FixtureHub {
    fn history<'a>(
        &'a self,
        account_id: &'a str,
        window_kind: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<AccountLimitHistory>> {
        Box::pin(async move { self.read(account_id, window_kind) })
    }
}

impl FixtureHub {
    fn read(&self, account_id: &str, window_kind: &str) -> anyhow::Result<AccountLimitHistory> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let (_, name) = account_id.split_once(':').expect("<agent>:<name>");
        let index: usize =
            name.rsplit('-').next().and_then(|n| n.parse().ok()).expect("fleet index");
        let mut history = self.template_of(index).get(window_kind).cloned().unwrap_or_else(|| {
            // A window the template account has no history of: an empty one.
            let any = self.template_of(index).values().next().expect("template").clone();
            AccountLimitHistory {
                window_kind: window_kind.to_string(),
                rows: Vec::new(),
                ..any
            }
        });
        history.account_id = account_id.to_string();
        if self.pruned.load(Ordering::SeqCst) {
            history.rows.clear();
        }
        Ok(history)
    }
}

fn fleet(now_ms: i64) -> Vec<AccountStatus> {
    let window = |kind: &str| WindowStatus {
        window_kind: kind.to_string(),
        scope: String::new(),
        status: "ok".to_string(),
        utilization: Some(0.1),
        reset_at_ms: Some(now_ms + 1_000_000),
        observed_at_ms: now_ms,
    };
    (0..33)
        .map(|index| AccountStatus {
            agent: if index < 30 { "claude" } else { "codex" }.to_string(),
            account: format!("acct-{index:02}"),
            state: HealthState::Healthy,
            failure_class: None,
            failures: 0,
            second_channel: None,
            limited_until_ms: None,
            live_sessions: 0,
            windows: vec![window("rolling_5h"), window("weekly")],
            health_cause: None,
            refused_since_ms: None,
            rechecks: 0,
            last_recheck_at_ms: None,
            last_recheck_outcome: None,
            last_recheck_detail: None,
            next_recheck_at_ms: None,
            resolved_at_ms: None,
            resolved_by: None,
            recheck_outcomes: Vec::new(),
        })
        .collect()
}

/// An episode the second channel confirmed (an observed 403 account-suspended)
/// that began before `from_ms` and never recovered.
fn confirmed_fault(account_id: &str, from_ms: i64) -> AccountHealthRecord {
    serde_json::from_value(serde_json::json!({
        "account_id": account_id,
        "state": HealthState::Unhealthy,
        "first_failure_at_ms": from_ms,
        "last_failure_at_ms": from_ms,
        "failures": 3,
        "failure_class": "permission_error",
        "window_ms": 600_000,
        "min_failures": 3,
        "unhealthy_at_ms": from_ms,
        "cause": UnhealthyCause::SecondChannelConfirmed,
        "second_channel": SecondChannelResult {
            outcome: SecondChannelOutcome::Confirmed,
            at_ms: from_ms,
            method: "account_page".to_string(),
            detail: None,
        },
    }))
    .expect("a health record")
}

/// The whole exposition at `now_ms`.
fn exposition(loss: LossStatus, accounts: Vec<AccountStatus>, now_ms: i64) -> String {
    let not_after = DateTime::parse_from_rfc3339("2036-01-02T03:04:05Z")
        .expect("date")
        .with_timezone(&Utc);
    render_metrics(&RemoteStatus {
        service: "serve-remote",
        build: llm_api_proxy::build_info::BuildInfo {
            version: "0.0.0",
            commit: "test".to_string(),
        },
        generated_at_ms: now_ms,
        ca: CaStatus {
            sha256: "ab".repeat(32),
            not_after,
            rotated_at: not_after,
            key_source: llm_api_proxy::remote::state::KeySource::File,
            permitted_optional_hosts: Vec::new(),
        },
        traffic: TrafficStatus {
            requests_total: 0,
            requests_succeeded: 0,
            requests_failed: 0,
            active_requests: 0,
            request_duration_ms_total: 0,
            credential_wait_ms_total: 0,
            rate_limit_wait_ms_total: 0,
        },
        sessions: SessionsStatus {
            capture_sessions_active: 0,
            live_load: Vec::new(),
            live_window_secs: 1800,
            live_tokens: 0,
            open_connections: 0,
            attached_shims: 0,
        },
        accounts,
        bindings: Vec::new(),
        switching: SwitchingStatus {
            attached_shims: 0,
            not_adopted: Vec::new(),
            switches: Vec::new(),
            shim_outcomes: Vec::new(),
            passed_on: Vec::new(),
        },
        ingest: None,
        usage_feed: None,
        verifier: None,
        // LSM4's cold-cache counters: not under test here, and empty counters
        // render nothing, so the ULL families are read unchanged.
        cold_cache_loss: Default::default(),
        usage: Default::default(),
        loss,
        // EWS11's selection counters: not under test here.
        selection: Default::default(),
    })
}

/// One sample line of the two ULL families: `(family, labels, value)`.
fn samples(text: &str) -> Vec<(String, BTreeMap<String, String>, f64)> {
    samples_of(text, &ULL_FAMILIES)
}

/// One sample line of `families`: `(family, labels, value)`.
fn samples_of(text: &str, families: &[&str]) -> Vec<(String, BTreeMap<String, String>, f64)> {
    let mut found = Vec::new();
    for line in text.lines() {
        let Some(family) = families.iter().find(|family| line.starts_with(*family)) else {
            continue;
        };
        if line.starts_with('#') {
            continue;
        }
        let rest = &line[family.len()..];
        let (labels, value) = rest.rsplit_once(' ').expect("value");
        let inner = labels.trim_start_matches('{').trim_end_matches('}');
        let labels = inner
            .split(',')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (name, value) = pair.split_once('=').expect("label");
                (name.to_string(), value.trim_matches('"').to_string())
            })
            .collect();
        found.push((family.to_string(), labels, value.parse().expect("number")));
    }
    found
}

#[tokio::test]
async fn test_exporter_serves_the_loss_series_with_bounded_labels() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let now_ms = fixture.now_ms;
    let hub = Arc::new(FixtureHub::new(&fixture));
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    // This process started before the recorded history (LOSS-AREQ7): every
    // window of it ended while the feed counted.
    assert!(feed.count_from(0));

    let accounts = fleet(now_ms);
    // One account of the fleet was held back by a confirmed account fault when
    // the windows reset: its window is unreachable, not a loss (LOSS-INV5).
    let faulted = (0..30)
        .find(|index| {
            hub.templates.keys().nth(index % hub.templates.len()).map(String::as_str)
                == Some("acct-active")
        })
        .expect("a Claude account replays the active template");
    let health = vec![confirmed_fault(
        &format!("{}:{}", accounts[faulted].agent, accounts[faulted].account),
        fixture.reset_ms - 6 * 3_600_000,
    )];

    let loss = feed
        .refresh_now(&LossInputs {
            accounts: &accounts,
            health: &health,
            standings: Ok(&RecordedStandings::default()),
            now_ms,
        })
        .await;
    let text = exposition(loss, accounts.clone(), now_ms);

    // TYPE and HELP lines of both families.
    for family in ULL_FAMILIES {
        assert!(
            text.contains(&format!("# TYPE {family} counter")),
            "no TYPE line for {family}"
        );
        assert!(
            text.contains(&format!("# HELP {family} ")),
            "no HELP line for {family}"
        );
    }

    let found = samples(&text);
    // Vacuity guard: the recorded fleet produces every outcome, a positive
    // loss counter and the unreachable window, so the label checks below
    // have series to fail on.
    let outcomes: std::collections::BTreeSet<&str> = found
        .iter()
        .filter(|(family, ..)| family == ULL_FAMILIES[1])
        .map(|(_, labels, _)| labels["outcome"].as_str())
        .collect();
    for outcome in ["loss", "spent", "limited", "unknown", "unreachable"] {
        assert!(
            outcomes.contains(outcome),
            "no window ended as {outcome}: {outcomes:?}"
        );
    }
    assert!(
        found.iter().any(|(family, labels, value)| family == ULL_FAMILIES[0]
            && labels["cause"] == "expired"
            && *value > 0.0),
        "no loss was counted"
    );
    let faulted_name = &accounts[faulted].account;
    assert!(
        found.iter().any(|(family, labels, _)| family == ULL_FAMILIES[1]
            && &labels["account"] == faulted_name
            && labels["window"] == "weekly"
            && labels["outcome"] == "unreachable"),
        "the faulted account's window is not unreachable"
    );
    assert!(
        found.iter().all(|(family, labels, value)| family != ULL_FAMILIES[0]
            || &labels["account"] != faulted_name
            || labels["window"] != "weekly"
            || *value == 0.0),
        "an unreachable window added to the loss counter"
    );

    // LOSS-INV3: the label sets are exactly the closed ones, with closed value
    // sets where there is one, and no session, prompt, model or path.
    for (family, labels, _) in &found {
        let names: Vec<&str> = labels.keys().map(String::as_str).collect();
        let expected: &[&str] = if family == ULL_FAMILIES[0] {
            &["account", "agent", "cause", "window"]
        } else {
            &["account", "agent", "outcome", "window"]
        };
        assert_eq!(names, expected, "unexpected labels on {family}: {labels:?}");
        assert!(
            ["claude", "codex"].contains(&labels["agent"].as_str()),
            "{labels:?}"
        );
        assert!(labels["account"].starts_with("acct-"), "{labels:?}");
        assert!(
            ["weekly", "rolling_5h", "other"].contains(&labels["window"].as_str()),
            "{labels:?}"
        );
        if let Some(cause) = labels.get("cause") {
            assert!(
                ["expired", "claimed"].contains(&cause.as_str()),
                "{labels:?}"
            );
        }
        for (name, value) in labels {
            for forbidden in ["session", "prompt", "path", "model", "repo", "/"] {
                assert!(
                    !name.contains(forbidden) && !value.contains(forbidden),
                    "label {name}={value} carries {forbidden}"
                );
            }
        }
    }

    // At most 1000 series for ULL (LOSS-INV3), and the same bound in the
    // library's own count.
    assert!(found.len() <= MAX_SERIES, "{} series", found.len());
    assert!(!found.is_empty());

    // A scrape inside the refresh interval reads nothing from the hub.
    let reads = hub.reads.load(Ordering::SeqCst);
    assert!(
        reads >= 33 * 2,
        "every account and window kind was read once, got {reads}"
    );
    feed.refresh_now(&LossInputs {
        accounts: &accounts,
        health: &health,
        standings: Ok(&RecordedStandings::default()),
        now_ms: now_ms + 1_000,
    })
    .await;
    assert_eq!(
        hub.reads.load(Ordering::SeqCst),
        reads,
        "a scrape became a read per window"
    );

    // After the interval the hub is read again, and a hub that has pruned its
    // history lowers no counter (LOSS-INV2 with AL18's retention).
    hub.pruned.store(true, Ordering::SeqCst);
    let later = feed
        .refresh_now(&LossInputs {
            accounts: &accounts,
            health: &health,
            standings: Ok(&RecordedStandings::default()),
            now_ms: now_ms + REFRESH_INTERVAL_MS + 1,
        })
        .await;
    assert!(
        hub.reads.load(Ordering::SeqCst) > reads,
        "the interval did not refresh"
    );
    let again = samples(&exposition(
        later,
        accounts,
        now_ms + REFRESH_INTERVAL_MS + 1,
    ));
    assert_eq!(
        again, found,
        "a counter changed or fell after the hub pruned its history"
    );
}

#[tokio::test]
async fn test_without_a_history_source_the_families_are_described_and_empty() {
    let feed = LossFeed::default();
    let loss = feed
        .refresh_now(&LossInputs {
            accounts: &fleet(0),
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms: 0,
        })
        .await;
    let text = exposition(loss, Vec::new(), 0);
    for family in ULL_FAMILIES {
        assert!(text.contains(&format!("# TYPE {family} counter")));
    }
    assert!(samples(&text).is_empty());
}

const UNSPENT: &str = "ah_llm_proxy_account_unspent_ratio";
const HOURS: &str = "ah_llm_proxy_account_hours_to_reset";
const HOUR_MS: i64 = 3_600_000;

/// The value of the gauge `family` of `account`'s `window`, if it has a series.
fn gauge(
    found: &[(String, BTreeMap<String, String>, f64)],
    family: &str,
    account: &str,
    window: &str,
) -> Option<f64> {
    let mut hits = found.iter().filter(|(name, labels, _)| {
        name == family && labels["account"] == account && labels["window"] == window
    });
    let value = hits.next().map(|(_, _, value)| *value);
    assert!(
        hits.next().is_none(),
        "duplicate series of {family} for {account}"
    );
    value
}

/// LOSS-T-7 and LOSS-T-8 (LOSS-AREQ2): the at-risk gauges of the real exporter
/// over the recorded fixture, on a fake clock moved around the reset.
///
/// Fixture (the vacuity guard): `acct-05` (the recorded `acct-loss` history)
/// has a reading and its window resets at the fixture's reset; `acct-06` has
/// a reset but no reading; `acct-07` is already past its reset. A scoped
/// window of `acct-05` and a `per_minute` window of `acct-06` must not export.
#[tokio::test]
async fn test_at_risk_gauge_tracks_the_remaining_share() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let reset = fixture.reset_ms;
    let hub = Arc::new(FixtureHub::new(&fixture));
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    // This process started before the recorded history (LOSS-AREQ7): every
    // window of it ended while the feed counted.
    assert!(feed.count_from(0));
    let loss_index = (0..33)
        .find(|index| {
            hub.templates.keys().nth(index % hub.templates.len()).map(String::as_str)
                == Some("acct-loss")
        })
        .expect("an index that replays the recorded loss history");
    assert_eq!(
        loss_index, 5,
        "the account names below assume the sorted templates"
    );

    let window = |kind: &str, scope: &str, used: Option<f64>, reset_at: Option<i64>| WindowStatus {
        window_kind: kind.to_string(),
        scope: scope.to_string(),
        status: "ok".to_string(),
        utilization: used,
        reset_at_ms: reset_at,
        observed_at_ms: reset - 10 * HOUR_MS,
    };
    let accounts_at = |now_ms: i64| {
        let mut accounts = fleet(now_ms);
        accounts[5].windows = vec![
            window("weekly", "", Some(0.25), Some(reset)),
            window("weekly", "model-a", Some(0.5), Some(reset)),
        ];
        accounts[6].windows = vec![
            window("weekly", "", None, Some(reset)),
            window("per_minute", "", Some(0.9), Some(reset)),
        ];
        accounts[7].windows = vec![window("weekly", "", Some(0.4), Some(reset - 10 * HOUR_MS))];
        accounts
    };
    // Three scrapes before the reset and two after, each past the feed's
    // refresh interval so every one recomputes the losses.
    let scrape = |now_ms: i64| {
        let feed = &feed;
        let accounts = accounts_at(now_ms);
        async move {
            let loss = feed
                .refresh_now(&LossInputs {
                    accounts: &accounts,
                    health: &[],
                    standings: Ok(&RecordedStandings::default()),
                    now_ms,
                })
                .await;
            exposition(loss, accounts, now_ms)
        }
    };
    let gauges = |text: &str| samples_of(text, &[UNSPENT, HOURS]);
    let ended_loss = |text: &str, account: &str| -> f64 {
        samples(text)
            .iter()
            .filter(|(family, labels, _)| {
                family == ULL_FAMILIES[1]
                    && labels["account"] == account
                    && labels["window"] == "weekly"
                    && labels["outcome"] == "loss"
            })
            .map(|(_, _, value)| *value)
            .sum()
    };
    let lost = |text: &str, account: &str| -> f64 {
        samples(text)
            .iter()
            .filter(|(family, labels, _)| {
                family == ULL_FAMILIES[0]
                    && labels["account"] == account
                    && labels["window"] == "weekly"
            })
            .map(|(_, _, value)| *value)
            .sum()
    };
    let near = |got: Option<f64>, want: f64, what: &str| {
        let got = got.unwrap_or_else(|| panic!("{what}: no series"));
        assert!((got - want).abs() < 1e-9, "{what}: {got} != {want}");
    };

    // Three hours before the reset.
    let text = scrape(reset - 3 * HOUR_MS).await;
    for family in [UNSPENT, HOURS] {
        assert!(
            text.contains(&format!("# TYPE {family} gauge")),
            "no TYPE for {family}"
        );
        assert!(
            text.contains(&format!("# HELP {family} ")),
            "no HELP for {family}"
        );
    }
    let found = gauges(&text);
    // LOSS-T-7: the gauge is one minus the reading, and NaN without a
    // reading (LOSS-INV1: no value is invented;
    // Remote-LLM-Proxy.md#every-account-on-every-series: the account is still on the series).
    near(
        gauge(&found, UNSPENT, "acct-05", "weekly"),
        0.75,
        "unspent of the read window",
    );
    assert!(
        gauge(&found, UNSPENT, "acct-06", "weekly").is_some_and(f64::is_nan),
        "a value was invented, or the account left the series"
    );
    // LOSS-T-8: hours count down from the reset on the fake clock.
    near(
        gauge(&found, HOURS, "acct-05", "weekly"),
        3.0,
        "hours, 3 h before",
    );
    near(
        gauge(&found, HOURS, "acct-06", "weekly"),
        3.0,
        "hours without a reading",
    );
    near(
        gauge(&found, HOURS, "acct-07", "weekly"),
        0.0,
        "hours of a window past its reset",
    );
    // Vacuity guard and the bounds: the three fixture windows are all there
    // and nothing but account-wide weekly and 5-hour windows is exported.
    assert!(gauge(&found, UNSPENT, "acct-07", "weekly").is_some());
    assert_eq!(gauge(&found, HOURS, "acct-06", "other"), None);
    for (family, labels, _) in &found {
        let names: Vec<&str> = labels.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            ["account", "agent", "window"],
            "labels of {family}: {labels:?}"
        );
        assert!(
            ["weekly", "rolling_5h"].contains(&labels["window"].as_str()),
            "{labels:?}"
        );
    }
    // 33 accounts of two windows each, read or not: two series per
    // account-window, inside the 1000 of LOSS-INV3 beside the loss counters
    // (66 account-windows, 132 gauge series).
    assert_eq!(found.len(), 2 * 66, "{} gauge series", found.len());
    assert_eq!(lost(&text, "acct-05"), 0.0, "a loss before the reset");
    assert_eq!(ended_loss(&text, "acct-05"), 0.0);

    // One hour before: the same reading, two hours less.
    let text = scrape(reset - HOUR_MS).await;
    let found = gauges(&text);
    near(
        gauge(&found, UNSPENT, "acct-05", "weekly"),
        0.75,
        "unspent, 1 h before",
    );
    near(
        gauge(&found, HOURS, "acct-05", "weekly"),
        1.0,
        "hours, 1 h before",
    );
    assert_eq!(lost(&text, "acct-05"), 0.0, "a loss before the reset");

    // The at-risk expression, evaluated by hand over the scrape (promtool is
    // not in the dev shell): the windows within 24 h and not yet reset are
    // acct-05 (reading) and acct-06 (no reading: NaN, which `>= 0` drops).
    assert!(
        AT_RISK_PROMQL_24H.contains("unspent_ratio >= 0")
            && AT_RISK_PROMQL_24H.contains("hours_to_reset > 0")
            && AT_RISK_PROMQL_24H.contains("<= 24")
    );
    let at_risk: f64 = found
        .iter()
        .filter(|(family, labels, value)| {
            family == UNSPENT
                && *value >= 0.0
                && gauge(&found, HOURS, &labels["account"], &labels["window"])
                    .is_some_and(|hours| hours > 0.0 && hours <= 24.0)
        })
        .map(|(_, _, value)| *value)
        .sum();
    // acct-05 weekly (0.75); acct-06 has no reading, acct-07 is past its
    // reset and acct-05/acct-06's scoped and per_minute windows are not
    // exported; the other 30 accounts reset in 1_000_000 ms (under 24 h) with
    // two windows each at 0.9 unspent.
    near(
        Some(at_risk),
        0.75 + 30.0 * 2.0 * 0.9,
        "at-risk share by hand",
    );

    // After the reset: zero hours, and the loss counter has moved by exactly
    // the one window (LOSS-T-8).
    let text = scrape(fixture.now_ms).await;
    let found = gauges(&text);
    near(
        gauge(&found, HOURS, "acct-05", "weekly"),
        0.0,
        "hours after the reset",
    );
    let loss_once = lost(&text, "acct-05");
    assert!(
        loss_once > 0.0,
        "the window past its reset was not counted as a loss"
    );
    assert_eq!(ended_loss(&text, "acct-05"), 1.0, "the window ended once");

    // Later scrapes (a recompute each) count it no second time.
    for later in [1, 2] {
        let text = scrape(fixture.now_ms + later * (REFRESH_INTERVAL_MS + 1)).await;
        near(
            gauge(&gauges(&text), HOURS, "acct-05", "weekly"),
            0.0,
            "hours stay 0",
        );
        assert_eq!(lost(&text, "acct-05"), loss_once, "the loss moved again");
        assert_eq!(ended_loss(&text, "acct-05"), 1.0, "the window ended twice");
    }
}

// ---------------------------------------------------------------------------
// Zero-born series and the pruned-history guard (LSM2 follow-up, 2026-11-17;
// LOSS-AREQ1, LOSS-INV2, LOSS-INV3, LOSS-T-4, LOSS-T-5, "every counter never
// decreases").
// ---------------------------------------------------------------------------

type Sample = (String, BTreeMap<String, String>, f64);

const WEEK_MS: i64 = 7 * 24 * HOUR_MS;

/// A series' identity in a scrape: family and sorted labels.
fn series_id(sample: &Sample) -> String {
    format!("{} {:?}", sample.0, sample.1)
}

/// What `increase()` over the two scrapes `before` and `after` gives for each
/// series that has a sample in both: the rise, or the new value after a
/// reset. A series born in `after` has no base and is absent from the result
/// (https://prometheus.io/docs/prometheus/latest/querying/functions/#increase).
fn prom_increase(before: &[Sample], after: &[Sample]) -> BTreeMap<String, f64> {
    let base: BTreeMap<String, f64> = before.iter().map(|s| (series_id(s), s.2)).collect();
    after
        .iter()
        .filter_map(|s| {
            let id = series_id(s);
            let was = *base.get(&id)?;
            Some((id, if s.2 >= was { s.2 - was } else { s.2 }))
        })
        .collect()
}

/// The hub of the fixture's lossy account with two weekly windows (one a week
/// before the other), each ending with 0.38 unspent, plus whatever the test
/// removes from it later.
struct ScriptedHub {
    histories: std::sync::Mutex<BTreeMap<String, AccountLimitHistory>>,
    /// The rows of the last weekly history served.
    weekly_rows_served: AtomicUsize,
}

impl ScriptedHub {
    /// `accounts` each replay the fixture's weekly loss history twice: the
    /// window ending at `reset_ms` and the one a week before it.
    fn new(fixture: &Fixture, accounts: &[&str], windows: usize) -> Self {
        let template = fixture
            .entries
            .iter()
            .map(|entry| &entry.history)
            .find(|h| h.account_id == "claude:acct-loss" && h.window_kind == "weekly")
            .expect("the recorded loss history");
        let histories: BTreeMap<String, AccountLimitHistory> = accounts
            .iter()
            .map(|name| {
                let mut history = template.clone();
                history.account_id = format!("claude:{name}");
                history.rows = (0..windows as i64)
                    .rev()
                    .flat_map(|back| {
                        template.rows.iter().cloned().map(move |mut row| {
                            row.observed_at_ms -= back * WEEK_MS;
                            row.reset_at_ms = row.reset_at_ms.map(|at| at - back * WEEK_MS);
                            row.observation_id = format!("{}-{back}", row.observation_id);
                            row
                        })
                    })
                    .collect();
                (history.account_id.clone(), history)
            })
            .collect();
        Self {
            histories: histories.into(),
            weekly_rows_served: AtomicUsize::new(0),
        }
    }

    /// The hub of one account with the weekly `readings`, each `(observed at,
    /// used share, reset)`.
    fn of_readings(account: &str, readings: &[(i64, f64, i64)]) -> Self {
        let history = AccountLimitHistory {
            now_ms: 0,
            account_id: format!("claude:{account}"),
            window_kind: "weekly".to_string(),
            scope: String::new(),
            limit: 5000,
            truncated: false,
            rows: Vec::new(),
            view: None,
        };
        let hub = Self {
            histories: BTreeMap::from([(history.account_id.clone(), history)]).into(),
            weekly_rows_served: AtomicUsize::new(0),
        };
        hub.add_readings(account, readings);
        hub
    }

    /// More weekly readings of `account` arrive.
    fn add_readings(&self, account: &str, readings: &[(i64, f64, i64)]) {
        self.add_rows(&format!("claude:{account}"), readings);
    }

    /// The first 5-hour `readings` of `account`, kept under a key of their own.
    fn add_five_hour_readings(&self, account: &str, readings: &[(i64, f64, i64)]) {
        let weekly = format!("claude:{account}");
        let mut history = self.histories.lock().unwrap()[&weekly].clone();
        history.window_kind = "rolling_5h".to_string();
        history.rows.clear();
        let key = five_hour_key(&weekly);
        self.histories.lock().unwrap().insert(key.clone(), history);
        self.add_rows(&key, readings);
    }

    fn add_rows(&self, key: &str, readings: &[(i64, f64, i64)]) {
        let mut all = self.histories.lock().unwrap();
        let rows = &mut all.get_mut(key).unwrap().rows;
        rows.extend(
            readings.iter().map(|(at_ms, used, reset_ms)| AccountLimitHistoryRow {
                observed_at_ms: *at_ms,
                label: None,
                used_percent: Some(used * 100.0),
                used: None,
                limit_value: None,
                unit: None,
                status: "ok".to_string(),
                reset_at_ms: Some(*reset_ms),
                window_seconds: None,
                source: "proxy_header".to_string(),
                source_detail: None,
                device_id: "device-invented".to_string(),
                observation_id: format!("obs-{at_ms}"),
                future_skew: false,
            }),
        );
    }

    /// The hub prunes the oldest window of `account` (AL18 retention).
    fn prune_oldest_window(&self, account: &str, reset_ms: i64) {
        let mut all = self.histories.lock().unwrap();
        let history = all.get_mut(&format!("claude:{account}")).unwrap();
        history.rows.retain(|row| row.reset_at_ms == Some(reset_ms));
    }

    /// The hub thins its history (AL18): the weekly reading of `account` at
    /// `at_ms` goes.
    fn drop_reading(&self, account: &str, at_ms: i64) {
        let mut all = self.histories.lock().unwrap();
        let rows = &mut all.get_mut(&format!("claude:{account}")).unwrap().rows;
        let before = rows.len();
        rows.retain(|row| row.observed_at_ms != at_ms);
        assert_eq!(rows.len() + 1, before, "one reading goes");
    }

    /// The hub prunes everything of `account`.
    fn prune_all(&self, account: &str) {
        let mut all = self.histories.lock().unwrap();
        all.get_mut(&format!("claude:{account}")).unwrap().rows.clear();
    }
}

/// Where [`ScriptedHub`] keeps the 5-hour history of `account_id`.
fn five_hour_key(account_id: &str) -> String {
    format!("{account_id} rolling_5h")
}

impl LimitHistorySource for ScriptedHub {
    fn history<'a>(
        &'a self,
        account_id: &'a str,
        window_kind: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<AccountLimitHistory>> {
        Box::pin(async move {
            let all = self.histories.lock().unwrap();
            match all.get(account_id) {
                Some(history) if window_kind == "weekly" => {
                    self.weekly_rows_served.store(history.rows.len(), Ordering::SeqCst);
                    Ok(history.clone())
                }
                Some(_) if all.contains_key(&five_hour_key(account_id)) => {
                    Ok(all[&five_hour_key(account_id)].clone())
                }
                Some(history) => Ok(AccountLimitHistory {
                    window_kind: window_kind.to_string(),
                    rows: Vec::new(),
                    ..history.clone()
                }),
                None => anyhow::bail!("no history of {account_id}"),
            }
        })
    }
}

/// `ScriptedHub` behind a gate (LOSS-AREQ6 tests): a read waits while the
/// gate is closed, never answers for an account in `stalled`, and fails while
/// `down` is set. `entered` counts the reads that reached it.
struct GatedHub {
    inner: ScriptedHub,
    closed: tokio::sync::watch::Sender<bool>,
    stalled: BTreeSet<String>,
    down: std::sync::atomic::AtomicBool,
    entered: AtomicUsize,
}

impl GatedHub {
    fn new(inner: ScriptedHub, stalled: &[&str]) -> Self {
        Self {
            inner,
            closed: tokio::sync::watch::channel(false).0,
            stalled: stalled.iter().map(|name| format!("claude:{name}")).collect(),
            down: false.into(),
            entered: AtomicUsize::new(0),
        }
    }
}

impl LimitHistorySource for GatedHub {
    fn history<'a>(
        &'a self,
        account_id: &'a str,
        window_kind: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<AccountLimitHistory>> {
        Box::pin(async move {
            self.entered.fetch_add(1, Ordering::SeqCst);
            if self.stalled.contains(account_id) {
                std::future::pending::<()>().await;
            }
            let mut gate = self.closed.subscribe();
            let _ = gate.wait_for(|closed| !closed).await;
            if self.down.load(Ordering::SeqCst) {
                anyhow::bail!("the hub is unreachable");
            }
            self.inner.history(account_id, window_kind).await
        })
    }
}

/// The non-blocking scrape of production: `collect` and render.
async fn scrape_now(feed: &LossFeed, accounts: &[AccountStatus], now_ms: i64) -> Vec<Sample> {
    let loss = feed
        .collect(&LossInputs {
            accounts,
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms,
        })
        .await;
    samples(&exposition(loss, accounts.to_vec(), now_ms))
}

/// LOSS-T-21 (LOSS-AREQ6): a scrape never waits on the hub. After one refresh
/// that read the window, the hub stops answering; a scrape after the cache
/// expired returns within 200 ms with the last values and starts one
/// background refresh, ten more scrapes start no other, and once the hub
/// answers the next scrape shows the loss the refresh read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_stalled_hub_never_delays_the_loss_render() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let reset = fixture.reset_ms;
    let hub = Arc::new(GatedHub::new(
        ScriptedHub::new(&fixture, &["acct-stall"], 1),
        &[],
    ));
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    let accounts = vec![weekly_account("acct-stall", reset)];
    let expired = ("cause", "expired");

    // Vacuity guard: the first refresh read the window (still open: 0).
    feed.refresh_now(&LossInputs {
        accounts: &accounts,
        health: &[],
        standings: Ok(&RecordedStandings::default()),
        now_ms: reset - HOUR_MS,
    })
    .await;
    // The weekly and the 5-hour history of the account (LOSS-AREQ7).
    assert_eq!(hub.entered.load(Ordering::SeqCst), 2);
    let before = scrape_now(&feed, &accounts, reset - HOUR_MS).await;
    assert_eq!(
        find(&before, ULL_FAMILIES[0], "acct-stall", expired),
        Some(&0.0)
    );

    // The hub stops answering; the window has ended and the cache expired.
    hub.closed.send_replace(true);
    let after = reset + HOUR_MS;
    let started = std::time::Instant::now();
    let stale = scrape_now(&feed, &accounts, after).await;
    let took = started.elapsed();
    assert!(
        took < std::time::Duration::from_millis(200),
        "the scrape took {took:?}"
    );
    assert_eq!(
        find(&stale, ULL_FAMILIES[0], "acct-stall", expired),
        Some(&0.0),
        "the scrape must serve the last values: {stale:?}"
    );
    // Vacuity guard: the background refresh is running, held by the hub.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while hub.entered.load(Ordering::SeqCst) < 4 {
        assert!(
            std::time::Instant::now() < deadline,
            "no background refresh started"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    for _ in 0..10 {
        let started = std::time::Instant::now();
        scrape_now(&feed, &accounts, after).await;
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        hub.entered.load(Ordering::SeqCst),
        4,
        "one refresh at a time, however many scrapes"
    );

    // The hub answers again: the refresh finishes and the loss shows.
    hub.closed.send_replace(false);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let found = scrape_now(&feed, &accounts, after).await;
        match find(&found, ULL_FAMILIES[0], "acct-stall", expired) {
            Some(loss) if (loss - 0.38).abs() < 1e-9 => break,
            other => assert!(
                std::time::Instant::now() < deadline,
                "the refresh never landed: {other:?}"
            ),
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(hub.entered.load(Ordering::SeqCst), 4);
}

/// The sample of the refresh families (LOSS-AREQ6) in `text`.
fn refresh_sample(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
}

/// LOSS-T-22 (LOSS-AREQ6): one account's read never answers. On tokio's
/// paused clock the refresh ends at the read timeout, the other account's
/// loss is counted, and the read counter and the refresh timestamp say so; a
/// refresh in which every read fails counts the failures and leaves the
/// timestamp where it was.
#[tokio::test(start_paused = true)]
async fn test_a_stalled_history_read_times_out_and_is_skipped() {
    use llm_api_proxy::remote::loss_metrics::READ_TIMEOUT;

    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let reset = fixture.reset_ms;
    let hub = Arc::new(GatedHub::new(
        ScriptedHub::new(&fixture, &["acct-ok", "acct-silent"], 1),
        &["acct-silent"],
    ));
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    // This process started before the recorded history (LOSS-AREQ7): every
    // window of it ended while the feed counted.
    assert!(feed.count_from(0));
    let accounts = vec![
        weekly_account("acct-ok", reset),
        weekly_account("acct-silent", reset),
    ];
    let now_ms = reset + HOUR_MS;

    let started = tokio::time::Instant::now();
    let loss = tokio::time::timeout(
        READ_TIMEOUT * 10,
        feed.refresh_now(&LossInputs {
            accounts: &accounts,
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms,
        }),
    )
    .await
    .expect("a stalled read must not hold the refresh");
    let took = started.elapsed();
    // Vacuity guard: both accounts' weekly and 5-hour reads reached the hub.
    assert_eq!(hub.entered.load(Ordering::SeqCst), 4);
    assert!(
        took >= READ_TIMEOUT && took < READ_TIMEOUT * 2,
        "the refresh took {took:?}"
    );
    let text = exposition(loss, accounts.clone(), now_ms);
    let found = samples(&text);
    let expired = ("cause", "expired");
    assert!(
        (find(&found, ULL_FAMILIES[0], "acct-ok", expired).copied().expect("acct-ok") - 0.38).abs()
            < 1e-9
    );
    // Declared at 0 from the first scrape (LOSS-AREQ7); the timed-out read
    // counts nothing.
    assert_eq!(
        find(&found, ULL_FAMILIES[0], "acct-silent", expired),
        Some(&0.0)
    );
    let reads = |text: &str, result: &str| {
        refresh_sample(
            text,
            &format!("ah_llm_proxy_loss_history_reads_total{{result=\"{result}\"}}"),
        )
    };
    assert_eq!(reads(&text, "ok"), Some(2.0));
    assert_eq!(reads(&text, "timeout"), Some(2.0));
    assert_eq!(reads(&text, "failed"), Some(0.0));
    let stamp = "ah_llm_proxy_loss_last_refresh_timestamp_seconds";
    assert_eq!(refresh_sample(&text, stamp), Some(now_ms as f64 / 1000.0));

    // The hub goes down: every read fails, the timestamp stays.
    hub.down.store(true, Ordering::SeqCst);
    let later = now_ms + REFRESH_INTERVAL_MS;
    let loss = tokio::time::timeout(
        READ_TIMEOUT * 10,
        feed.refresh_now(&LossInputs {
            accounts: &accounts,
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms: later,
        }),
    )
    .await
    .expect("refresh");
    let text = exposition(loss, accounts, later);
    assert_eq!(reads(&text, "ok"), Some(2.0));
    assert_eq!(reads(&text, "timeout"), Some(4.0));
    assert_eq!(reads(&text, "failed"), Some(2.0));
    assert_eq!(
        refresh_sample(&text, stamp),
        Some(now_ms as f64 / 1000.0),
        "a refresh that read nothing must not advance the timestamp"
    );
    // The counters keep their last values (the ledger's windows).
    assert!(
        (find(&samples(&text), ULL_FAMILIES[0], "acct-ok", expired)
            .copied()
            .expect("kept")
            - 0.38)
            .abs()
            < 1e-9
    );
}

/// A Claude account with one weekly window, named `name`.
fn weekly_account(name: &str, now_ms: i64) -> AccountStatus {
    let mut account = fleet(now_ms).remove(0);
    account.account = name.to_string();
    account.windows.retain(|window| window.window_kind == "weekly");
    account
}

/// One scrape: collect and render, no account having a standing record.
async fn scrape(feed: &LossFeed, accounts: &[AccountStatus], now_ms: i64) -> Vec<Sample> {
    scrape_with(feed, accounts, Ok(&RecordedStandings::default()), now_ms).await
}

/// The answer of a registry that holds `acct-w` and these standing records, or
/// this error of reading it.
fn served(standings: Result<&RecordedStandings, &str>) -> ServedAccounts {
    ServedAccounts {
        accounts: vec![(ah_credentials::AgentSoftware::Claude, "acct-w".to_string())],
        standings: standings.cloned().map_err(str::to_string),
    }
}

/// One scrape with these standing records, or this error of reading them.
async fn scrape_with(
    feed: &LossFeed,
    accounts: &[AccountStatus],
    standings: Result<&RecordedStandings, &str>,
    now_ms: i64,
) -> Vec<Sample> {
    let registry = feed.read_registry(async { served(standings) }).await;
    let loss = feed
        .refresh_now(&LossInputs {
            accounts,
            health: &[],
            standings: registry.standings.as_ref().map_err(String::as_str),
            now_ms,
        })
        .await;
    samples(&exposition(loss, accounts.to_vec(), now_ms))
}

fn find<'a>(
    found: &'a [Sample],
    family: &str,
    account: &str,
    label: (&str, &str),
) -> Option<&'a f64> {
    found
        .iter()
        .find(|(name, labels, _)| {
            name == family
                && labels["account"] == account
                && labels["window"] == "weekly"
                && labels.get(label.0).map(String::as_str) == Some(label.1)
        })
        .map(|(_, _, value)| value)
}

/// The first loss of a series is visible to `increase()`: every series is
/// exported at 0 before any window ended, so the scrape that first shows 0.38
/// has a base to rise from. The control is the same loss seen by a series that
/// was born at its value, which `increase()` cannot see.
#[tokio::test]
async fn test_the_first_loss_of_a_series_is_visible_to_increase() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let reset = fixture.reset_ms;
    // One window only: it ends at `reset`, with 0.38 unspent and no limit.
    let hub = Arc::new(ScriptedHub::new(&fixture, &["acct-first"], 1));
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    let accounts = vec![weekly_account("acct-first", reset)];

    // Before the reset: the window is still open, nothing has been lost.
    let before = scrape(&feed, &accounts, reset - HOUR_MS).await;
    // Vacuity guard: the series exist at 0 now, both families, and the
    // outcomes the dashboards sum (LOSS-AREQ1).
    let expired = ("cause", "expired");
    assert_eq!(
        find(&before, ULL_FAMILIES[0], "acct-first", expired),
        Some(&0.0)
    );
    for outcome in ["loss", "spent", "limited", "unknown", "unreachable"] {
        assert_eq!(
            find(&before, ULL_FAMILIES[1], "acct-first", ("outcome", outcome)),
            Some(&0.0),
            "outcome {outcome} is not born at 0"
        );
    }

    // After the reset, past the refresh interval.
    let after = scrape(&feed, &accounts, reset + HOUR_MS).await;
    let rose = prom_increase(&before, &after);
    let loss = |text: &[Sample]| find(text, ULL_FAMILIES[0], "acct-first", expired).copied();
    assert!(
        (loss(&after).expect("series") - 0.38).abs() < 1e-9,
        "{after:?}"
    );
    let id = |family: &str, label: (&str, &str)| {
        series_id(
            &after
                .iter()
                .find(|(name, labels, _)| {
                    name == family
                        && labels["account"] == "acct-first"
                        && labels["window"] == "weekly"
                        && labels[label.0] == label.1
                })
                .cloned()
                .expect("series"),
        )
    };
    let seen = rose[&id(ULL_FAMILIES[0], expired)];
    assert!(
        (seen - 0.38).abs() < 1e-9,
        "increase() saw {seen}, not 0.38"
    );
    assert_eq!(rose[&id(ULL_FAMILIES[1], ("outcome", "loss"))], 1.0);

    // Control: a process that started after the window ended does not export
    // it (LOSS-AREQ7): a series born at 0.38 would have no base, and
    // increase() would say nothing about it. The loss belongs to the process
    // that saw the window end; the hub keeps it.
    let late = LossFeed::default();
    assert!(late.set_history_source(hub));
    let born_late = scrape(&late, &accounts, reset + HOUR_MS).await;
    assert_eq!(loss(&born_late), Some(0.0), "{born_late:?}");
}

/// LOSS-T-23 (LOSS-AREQ7): every series starts at 0 in a new process and
/// counts only what ends after the start. The hub holds an account whose
/// weekly window ended a week ago with 0.38 unspent (its lifetime loss) and
/// whose current window is still open. A new feed exports every series of
/// the account at 0 at its first scrape, before any history is read, and
/// after its first refresh; the current window ending adds 1 and 0.38, which
/// `increase()` sees whole; a second feed (a restart) is at 0 again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_every_series_starts_at_zero_and_counts_only_what_ends_after_the_start() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let reset = fixture.reset_ms;
    // Two weekly windows: one ended at `reset - WEEK_MS`, one ends at `reset`.
    let hub = Arc::new(ScriptedHub::new(&fixture, &["acct-life"], 2));
    let accounts = vec![weekly_account("acct-life", reset)];
    let start = reset - HOUR_MS;
    let expired = ("cause", "expired");
    let outcomes = ["loss", "spent", "limited", "unknown", "unreachable"];
    let all_zero = |found: &[Sample], what: &str| {
        assert_eq!(
            find(found, ULL_FAMILIES[0], "acct-life", expired),
            Some(&0.0),
            "{what}: {found:?}"
        );
        for outcome in outcomes {
            assert_eq!(
                find(found, ULL_FAMILIES[1], "acct-life", ("outcome", outcome)),
                Some(&0.0),
                "{what}: outcome {outcome}: {found:?}"
            );
        }
    };

    // The first scrape, before any refresh has finished: declared at 0.
    let gate = Arc::new(GatedHub::new(
        ScriptedHub::new(&fixture, &["acct-life"], 2),
        &[],
    ));
    gate.closed.send_replace(true);
    let declared = LossFeed::default();
    assert!(declared.set_history_source(gate.clone()));
    let first = scrape_now(&declared, &accounts, start).await;
    all_zero(&first, "first scrape");
    gate.closed.send_replace(false);

    // The first refresh: the hub holds the week-old loss, which ended before
    // this process started, so it is not exported.
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    let refreshed = scrape(&feed, &accounts, start).await;
    all_zero(&refreshed, "first refresh");
    // Vacuity guard: the detector does see the old loss (a feed counting
    // from before it exports it), so the 0 above is the cut, not an empty read.
    let old = LossFeed::default();
    assert!(old.set_history_source(hub.clone()));
    assert!(old.count_from(0));
    let lifetime = scrape(&old, &accounts, start).await;
    assert!(
        (find(&lifetime, ULL_FAMILIES[0], "acct-life", expired)
            .copied()
            .expect("old loss")
            - 0.38)
            .abs()
            < 1e-9
    );

    // The current window ends after the start: +1 loss, +0.38.
    let after = scrape(&feed, &accounts, reset + HOUR_MS).await;
    assert_eq!(
        find(&after, ULL_FAMILIES[1], "acct-life", ("outcome", "loss")),
        Some(&1.0)
    );
    let rose = prom_increase(&refreshed, &after);
    let expired_series = after
        .iter()
        .find(|(name, labels, _)| {
            name == ULL_FAMILIES[0]
                && labels["account"] == "acct-life"
                && labels["window"] == "weekly"
                && labels["cause"] == "expired"
        })
        .expect("the expired series");
    let seen = rose[&series_id(expired_series)];
    assert!(
        (seen - 0.38).abs() < 1e-9,
        "increase() saw {seen}: {rose:?}"
    );

    // A restart: a new process starts from 0 again.
    let restarted = LossFeed::default();
    assert!(restarted.set_history_source(hub));
    let again = scrape(&restarted, &accounts, reset + HOUR_MS).await;
    all_zero(&again, "after a restart");
}

/// A hub that prunes its history lowers no exported value, in either family,
/// whether it prunes one window of an account or everything of another, and
/// the five-minute cache serves the same values in between. The control is a
/// process started after the pruning (a restart), whose recomputed totals are
/// lower: the limit the exporter cannot remove without state outside the hub
/// (MAS-INV29).
#[tokio::test]
async fn test_a_pruned_history_never_lowers_an_exported_counter() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let reset = fixture.reset_ms;
    let now = reset + HOUR_MS;
    let hub = Arc::new(ScriptedHub::new(
        &fixture,
        &["acct-a", "acct-b", "acct-c"],
        2,
    ));
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    // This process started before the recorded history (LOSS-AREQ7): every
    // window of it ended while the feed counted.
    assert!(feed.count_from(0));
    let accounts: Vec<_> = ["acct-a", "acct-b", "acct-c", "acct-unread"]
        .iter()
        .map(|name| weekly_account(name, now))
        .collect();
    let expired = ("cause", "expired");
    let lost = ("outcome", "loss");

    let first = scrape(&feed, &accounts, now).await;
    // Vacuity guard: two windows ended with 0.38 each, and the account whose
    // history cannot be read counts nothing: it is declared at 0
    // (LOSS-AREQ7), never given a value (LOSS-INV1).
    for name in ["acct-a", "acct-b", "acct-c"] {
        let ratio = *find(&first, ULL_FAMILIES[0], name, expired).expect("series");
        assert!((ratio - 0.76).abs() < 1e-9, "{name}: {ratio}");
        assert_eq!(find(&first, ULL_FAMILIES[1], name, lost), Some(&2.0));
    }
    assert!(
        first
            .iter()
            .filter(|(_, labels, _)| labels["account"] == "acct-unread")
            .all(|(_, _, value)| *value == 0.0)
    );
    assert_eq!(
        find(&first, ULL_FAMILIES[0], "acct-unread", expired),
        Some(&0.0)
    );

    // The hub prunes the older window of `acct-a` and all of `acct-b`.
    hub.prune_oldest_window("acct-a", reset);
    hub.prune_all("acct-b");

    // Inside the refresh interval: the cache answers.
    let cached = scrape(&feed, &accounts, now + 1_000).await;
    assert_eq!(cached, first);
    // After it: the hub is read again and the recomputation is lower.
    let second = scrape(&feed, &accounts, now + REFRESH_INTERVAL_MS + 1).await;
    for (family, labels, value) in &first {
        let id = series_id(&(family.clone(), labels.clone(), *value));
        let now_value = second
            .iter()
            .find(|s| series_id(s) == id)
            .unwrap_or_else(|| panic!("series vanished: {id}"))
            .2;
        assert!(now_value >= *value, "{id} fell from {value} to {now_value}");
    }
    // No decrease means no reset for Prometheus: the increase is 0 everywhere
    // in the pruned family, not the recomputed value.
    assert!(prom_increase(&first, &second).values().all(|rise| *rise == 0.0));

    // Control: a process started after the pruning counts from 0
    // (LOSS-AREQ7): a restart is a counter reset, never a lower recomputed
    // total that Prometheus would have to guess about.
    let restarted = LossFeed::default();
    assert!(restarted.set_history_source(hub));
    let fresh = scrape(&restarted, &accounts, now + REFRESH_INTERVAL_MS + 1).await;
    assert_eq!(find(&fresh, ULL_FAMILIES[0], "acct-a", expired), Some(&0.0));
    assert_eq!(find(&fresh, ULL_FAMILIES[0], "acct-b", expired), Some(&0.0));
}

/// The ledger keeps the `claimed` and the `expired` series apart, and keeps
/// every window it counted when a later history holds less (LOSS-T-5) or
/// judges it otherwise (LOSS-AREQ7).
#[test]
fn test_the_ledger_keeps_the_claimed_and_expired_split_monotone() {
    let window = |week: i64, outcome, unspent, claimed| EndedWindow {
        agent: "claude".to_string(),
        account: "acct-x".to_string(),
        window: WindowClass::Weekly,
        reset_at_ms: week * WEEK_MS,
        ended_at_ms: week * WEEK_MS,
        known_at_ms: week * WEEK_MS,
        u_end: Some(1.0 - unspent),
        unspent: Some(unspent),
        outcome,
        claimed,
        standing: None,
    };
    let ledger = LossLedger::default();
    let count = |kind: &str, ended: &[EndedWindow]| {
        ledger.absorb(kind, ended, WEEK_MS);
        ledger.totals()
    };
    let first = count(
        "weekly",
        &[
            window(1, Outcome::Loss, 0.4, false),
            window(2, Outcome::Loss, 0.2, false),
            window(3, Outcome::Spent, 0.5, true),
        ],
    );
    let second = count("weekly", &[window(2, Outcome::Loss, 0.2, false)]);
    assert_eq!(first, second, "a smaller history lowered something");
    let x =
        |totals: &LossTotals, cause| totals.ratio("claude", "acct-x", WindowClass::Weekly, cause);
    assert!((x(&second, "expired") - 0.6).abs() < 1e-9);
    assert!((x(&second, "claimed") - 0.5).abs() < 1e-9);
    assert_eq!(
        second.ended("claude", "acct-x", WindowClass::Weekly, Outcome::Loss),
        2
    );
    // The series an emptied history no longer has survive too.
    assert_eq!(first, count("weekly", &[]));

    // The same window a little later in the provider's report and judged
    // otherwise is still counted once; the same reset of another window kind
    // is a window of its own, also when both kinds have the class `other`.
    let mut rejudged = window(2, Outcome::Unknown, 0.2, false);
    rejudged.reset_at_ms += RESET_TOLERANCE_MS;
    assert_eq!(first, count("weekly", &[rejudged.clone()]));
    rejudged.window = WindowClass::Rolling5h;
    let other_class = count("rolling_5h", &[rejudged.clone()]);
    assert_eq!(
        other_class.ended("claude", "acct-x", WindowClass::Rolling5h, Outcome::Unknown),
        1
    );
    rejudged.window = WindowClass::Other;
    count("usage_daily", &[rejudged.clone()]);
    let two_kinds = count("usage_monthly", &[rejudged]);
    assert_eq!(
        two_kinds.ended("claude", "acct-x", WindowClass::Other, Outcome::Unknown),
        2
    );
}

/// Zero-born series respect the 1000-series bound (LOSS-INV3): the fleet of
/// 33 accounts with a weekly and a 5-hour window (66 account-windows) is
/// seeded with all seven series each (462), and a fleet of 75 accounts (150
/// account-windows) gives way to six levels (900) instead of exceeding the
/// bound.
#[tokio::test]
async fn test_zero_born_series_stay_within_the_series_bound() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let hub = Arc::new(FixtureHub::new(&fixture));
    hub.pruned.store(true, Ordering::SeqCst); // no window ever ended: zero-born only
    let now = fixture.now_ms;

    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    let accounts = fleet(now);
    let found = scrape(&feed, &accounts, now).await;
    assert_eq!(found.len(), 66 * 7, "seven levels of 66 account-windows");
    assert!(found.iter().all(|(_, _, value)| *value == 0.0));
    assert!(
        found
            .iter()
            .any(|(_, labels, _)| labels.get("cause").map(String::as_str) == Some("claimed"))
    );
    assert!(found.len() <= MAX_SERIES);

    // 75 accounts (150 account-windows): seven levels would be 1050, so the
    // seeding gives way to six (900) instead of exceeding the bound.
    let template = fleet(now);
    let big: Vec<AccountStatus> = (0..75)
        .map(|index| {
            let mut account = template[index % template.len()].clone();
            account.account = format!("acct-big-{index:02}");
            account
        })
        .collect();
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub));
    let found = scrape(&feed, &big, now).await;
    assert_eq!(found.len(), 150 * 6, "six levels of 150 account-windows");
    assert!(found.len() <= MAX_SERIES);
    // The expired loss is the first level: every account-window has it.
    let expired = found
        .iter()
        .filter(|(family, labels, _)| family == ULL_FAMILIES[0] && labels["cause"] == "expired")
        .count();
    assert_eq!(expired, 150);
}

/// An account served and never read (no window in the status) is on both loss families from the
/// first scrape, at 0, for its weekly and 5-hour windows
/// (Remote-LLM-Proxy.md#every-account-on-every-series), beside the read accounts of the fleet.
#[tokio::test]
async fn test_an_account_with_no_window_read_is_on_both_loss_families() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let hub = Arc::new(FixtureHub::new(&fixture));
    hub.pruned.store(true, Ordering::SeqCst);
    let now = fixture.now_ms;
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub));
    let mut accounts = fleet(now);
    let mut unread = accounts[0].clone();
    unread.account = "acct-33".to_string();
    unread.windows.clear();
    accounts.push(unread);
    let found = scrape(&feed, &accounts, now).await;
    for window in ["weekly", "rolling_5h"] {
        for family in ULL_FAMILIES {
            let series: Vec<f64> = found
                .iter()
                .filter(|(name, labels, _)| {
                    name == family && labels["account"] == "acct-33" && labels["window"] == window
                })
                .map(|(_, _, value)| *value)
                .collect();
            assert!(
                !series.is_empty() && series.iter().all(|value| *value == 0.0),
                "{family} {window} of the unread account: {series:?}"
            );
        }
    }
    // Vacuity guard: the read accounts are there too, and the bound holds.
    assert!(found.iter().any(|(_, labels, _)| labels["account"] == "acct-00"));
    assert!(found.len() <= MAX_SERIES);
}

/// A fleet that grows after the first scrape keeps every series it exported
/// (a granted level is never taken back, so nothing flaps) and the accounts
/// that arrive later are seeded only as far as the bound still allows: the
/// total stays at or under [`MAX_SERIES`] instead of growing with the fleet.
#[tokio::test]
async fn test_a_growing_fleet_keeps_its_series_and_the_bound() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).expect("fixture");
    let hub = Arc::new(FixtureHub::new(&fixture));
    hub.pruned.store(true, Ordering::SeqCst);
    let now = fixture.now_ms;
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub));

    let accounts = fleet(now);
    let first = scrape(&feed, &accounts, now).await;
    assert_eq!(first.len(), 66 * 7);

    // Eleven more accounts (22 account-windows) join before the next refresh.
    let mut grown = accounts.clone();
    for (index, template) in accounts.iter().take(11).enumerate() {
        let mut account = template.clone();
        account.account = format!("late-{index:02}");
        grown.push(account);
    }
    let second = scrape(&feed, &grown, now + REFRESH_INTERVAL_MS + 1).await;
    let ids: std::collections::BTreeSet<String> = second.iter().map(series_id).collect();
    for sample in &first {
        assert!(
            ids.contains(&series_id(sample)),
            "a series of the first scrape vanished: {sample:?}"
        );
    }
    assert!(second.len() <= MAX_SERIES, "{} series", second.len());
    assert!(
        grown.iter().take(33).all(|account| second
            .iter()
            .filter(|(_, labels, _)| labels["account"] == account.account)
            .count()
            == 14),
        "the accounts of the first scrape lost or gained series"
    );
}

// ---------------------------------------------------------------------------
// LSM9: what a weekly window counts as, and when the gauge speaks
// ---------------------------------------------------------------------------

const DAY_MS: i64 = 24 * HOUR_MS;

/// The announced reset the LSM9 histories are built around, an arbitrary
/// instant.
const RESET: i64 = 1_794_837_600_000;

/// A feed over `hub` in a process that started at `started_ms`.
fn feed_from(hub: &Arc<ScriptedHub>, started_ms: i64) -> LossFeed {
    let feed = LossFeed::default();
    assert!(feed.set_history_source(hub.clone()));
    assert!(feed.count_from(started_ms));
    feed
}

/// The `window` windows of `acct-w` counted in `found`, by outcome, without
/// the outcomes at 0.
fn outcomes(found: &[Sample], window: &str) -> BTreeMap<String, f64> {
    found
        .iter()
        .filter(|(family, labels, value)| {
            family == ULL_FAMILIES[1]
                && labels["account"] == "acct-w"
                && labels["window"] == window
                && *value != 0.0
        })
        .map(|(_, labels, value)| (labels["outcome"].clone(), *value))
        .collect()
}

fn counts<const N: usize>(expected: [(&str, f64); N]) -> BTreeMap<String, f64> {
    expected
        .into_iter()
        .map(|(outcome, count)| (outcome.to_string(), count))
        .collect()
}

/// The weekly loss of `acct-w`, in fractions of one window.
fn weekly_loss(found: &[Sample]) -> f64 {
    *find(found, ULL_FAMILIES[0], "acct-w", ("cause", "expired")).expect("the loss series")
}

/// LOSS-T-30, the exporter's half (issue 728): readings of 26 other resets
/// arrive in the hub between two refreshes and the account then reads its first
/// reset again. No weekly counter moves, neither at once nor once an early end
/// would have been certain, and the reset counts one window.
#[tokio::test]
async fn test_a_phantom_burst_moves_no_exported_counter() {
    let burst_ms = RESET - 4 * DAY_MS;
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[
            (burst_ms - 2 * DAY_MS, 0.1, RESET),
            (burst_ms - HOUR_MS, 0.3, RESET),
        ],
    ));
    let feed = feed_from(&hub, burst_ms - DAY_MS);
    let accounts = vec![weekly_account("acct-w", RESET)];
    let before = scrape(&feed, &accounts, burst_ms - HOUR_MS / 2).await;
    assert_eq!(outcomes(&before, "weekly"), counts([]));
    assert_eq!(hub.weekly_rows_served.load(Ordering::SeqCst), 2);

    let mut burst: Vec<_> = (0..26)
        .map(|index| {
            let hours = if index < 13 { index - 13 } else { index - 12 };
            (burst_ms + index * 60_000, 0.0, RESET + hours * HOUR_MS)
        })
        .collect();
    burst.push((burst_ms + 2 * HOUR_MS, 0.31, RESET));
    // Vacuity guard: 26 resets besides the standing one.
    let resets: BTreeSet<i64> = burst.iter().map(|(_, _, reset)| *reset).collect();
    assert_eq!(resets.len(), 27);
    hub.add_readings("acct-w", &burst);

    for hours in [3, 8] {
        let after = scrape(&feed, &accounts, burst_ms + hours * HOUR_MS).await;
        // Vacuity guard: this refresh read the burst.
        assert_eq!(
            hub.weekly_rows_served.load(Ordering::SeqCst),
            2 + burst.len()
        );
        assert_eq!(after, before, "{hours} h after the burst a counter moved");
    }

    hub.add_readings("acct-w", &[(RESET - HOUR_MS, 0.6, RESET)]);
    let ended = scrape(&feed, &accounts, RESET + 14 * HOUR_MS).await;
    assert_eq!(outcomes(&ended, "weekly"), counts([("loss", 1.0)]));
    assert!((weekly_loss(&ended) - 0.4).abs() < 1e-9, "{ended:?}");
}

/// The standing record of `acct-w`, disabled since `since_ms`.
fn disabled_since(since_ms: i64) -> RecordedStandings {
    standing_since(StandingState::Disabled, since_ms)
}

/// The standing record of `acct-w`, in `state` since `since_ms`.
fn standing_since(state: StandingState, since_ms: i64) -> RecordedStandings {
    RecordedStandings::new([(
        "claude".to_string(),
        "acct-w".to_string(),
        ah_credentials::AccountStanding {
            state,
            since_ms,
            ..Default::default()
        },
    )])
}

/// LOSS-T-31, the exporter's half (rule D): the window of an account disabled
/// before it ended is unreachable, once, also after the account has left the
/// registry; a record that began after the end changes nothing.
#[tokio::test]
async fn test_a_disabled_accounts_window_is_unreachable_and_counted_once() {
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[(RESET - HOUR_MS, 0.25, RESET)],
    ));
    let accounts = vec![weekly_account("acct-w", RESET)];
    let now_ms = RESET + HOUR_MS;

    // Vacuity guard: without a record the window is a loss of 0.75, and so it
    // is when the record began after the end.
    for standings in [
        RecordedStandings::default(),
        disabled_since(RESET + HOUR_MS / 2),
    ] {
        let feed = feed_from(&hub, RESET - DAY_MS);
        let found = scrape_with(&feed, &accounts, Ok(&standings), now_ms).await;
        assert_eq!(outcomes(&found, "weekly"), counts([("loss", 1.0)]));
        assert!((weekly_loss(&found) - 0.75).abs() < 1e-9, "{found:?}");
    }

    let feed = feed_from(&hub, RESET - DAY_MS);
    let disabled = disabled_since(RESET - DAY_MS);
    let found = scrape_with(&feed, &accounts, Ok(&disabled), now_ms).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("unreachable", 1.0)]));
    assert_eq!(weekly_loss(&found), 0.0);
    // A later refresh, the record gone from the registry: counted once.
    let enabled = scrape(&feed, &accounts, now_ms + HOUR_MS).await;
    assert_eq!(enabled, found, "the window was counted again");
}

/// Each change of a standing record begins it anew. One made between a window's
/// end and the refresh that judges it hides no earlier record this process has
/// read (LOSS-INV5): the account stays unreachable at that end.
#[tokio::test]
async fn test_a_standing_changed_after_the_end_keeps_the_window_unreachable() {
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[(RESET - HOUR_MS, 0.25, RESET)],
    ));
    let accounts = vec![weekly_account("acct-w", RESET)];
    let changed_ms = RESET + 120_000;
    for state in [StandingState::Active, StandingState::PaymentExpired] {
        let changed = standing_since(state, changed_ms);

        // Vacuity guard: the changed record alone says nothing of the end.
        let late = feed_from(&hub, RESET - DAY_MS);
        let found = scrape_with(&late, &accounts, Ok(&changed), RESET + HOUR_MS).await;
        assert_eq!(outcomes(&found, "weekly"), counts([("loss", 1.0)]));

        let feed = feed_from(&hub, RESET - DAY_MS);
        let disabled = disabled_since(RESET - DAY_MS);
        let open = scrape_with(&feed, &accounts, Ok(&disabled), RESET - HOUR_MS / 2).await;
        assert_eq!(outcomes(&open, "weekly"), counts([]));
        let found = scrape_with(&feed, &accounts, Ok(&changed), RESET + HOUR_MS).await;
        assert_eq!(outcomes(&found, "weekly"), counts([("unreachable", 1.0)]));
    }

    // A record that only a scrape between two refreshes read is kept too.
    let feed = feed_from(&hub, RESET - DAY_MS);
    let active = RecordedStandings::default();
    scrape_with(&feed, &accounts, Ok(&active), RESET - 60_000).await;
    let disabled = disabled_since(RESET - 30_000);
    hub.weekly_rows_served.store(0, Ordering::SeqCst);
    let between = scrape_with(&feed, &accounts, Ok(&disabled), RESET - 1).await;
    assert_eq!(outcomes(&between, "weekly"), counts([]));
    // Vacuity guard: that scrape was no refresh.
    assert_eq!(hub.weekly_rows_served.load(Ordering::SeqCst), 0);
    let changed = standing_since(StandingState::Active, changed_ms);
    let found = scrape_with(&feed, &accounts, Ok(&changed), RESET + HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("unreachable", 1.0)]));

    // An account gone from the registry keeps the records read before.
    let feed = feed_from(&hub, RESET - DAY_MS);
    let disabled = disabled_since(RESET - DAY_MS);
    scrape_with(&feed, &accounts, Ok(&disabled), RESET - HOUR_MS / 2).await;
    let found = scrape_with(&feed, &accounts, Ok(&active), RESET + HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("unreachable", 1.0)]));

    // Enabled before the end: the earlier record does not reach it.
    let feed = feed_from(&hub, RESET - DAY_MS);
    let disabled = disabled_since(RESET - DAY_MS);
    scrape_with(&feed, &accounts, Ok(&disabled), RESET - HOUR_MS).await;
    let enabled = standing_since(StandingState::Active, RESET - HOUR_MS / 2);
    let found = scrape_with(&feed, &accounts, Ok(&enabled), RESET + HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("loss", 1.0)]));
}

/// Two scrapes overlap while the standing record changes twice. They read the
/// registry one after the other, so the records are kept in order and the one in
/// force at the window's end is not lost (LOSS-INV5).
#[tokio::test(start_paused = true)]
async fn test_overlapping_scrapes_keep_the_standing_records_in_order() {
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[(RESET - HOUR_MS, 0.25, RESET)],
    ));
    let accounts = vec![weekly_account("acct-w", RESET)];
    let feed = feed_from(&hub, RESET - DAY_MS);
    let disabled = disabled_since(RESET - DAY_MS);
    scrape_with(&feed, &accounts, Ok(&disabled), RESET - HOUR_MS / 2).await;

    let enabled = standing_since(StandingState::Active, RESET + 60_000);
    let expired = standing_since(StandingState::PaymentExpired, RESET + 120_000);
    let reading = AtomicUsize::new(0);
    let slow = feed.read_registry(async {
        reading.store(1, Ordering::SeqCst);
        tokio::time::sleep(REGISTRY_WAIT / 10).await;
        reading.store(0, Ordering::SeqCst);
        served(Ok(&enabled))
    });
    let fast = async {
        // Vacuity guard: the first scrape is reading when this one begins.
        assert_eq!(reading.load(Ordering::SeqCst), 1);
        feed.read_registry(async { served(Ok(&expired)) }).await
    };
    let (first, second) = tokio::join!(biased; slow, fast);
    assert!(first.standings.is_ok() && second.standings.is_ok());

    let found = scrape_with(&feed, &accounts, Ok(&expired), RESET + HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("unreachable", 1.0)]));
}

/// A registry that cannot be read is not one in which nothing changed
/// (LOSS-INV5): no window is counted until it is read again, whether or not
/// records were read before.
#[tokio::test]
async fn test_an_unreadable_registry_never_makes_an_account_active() {
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[(RESET - HOUR_MS, 0.25, RESET)],
    ));
    let accounts = vec![weekly_account("acct-w", RESET)];
    // Disabled after the first scrape of `known` and before the window's end.
    let disabled = disabled_since(RESET - 60_000);
    let unreadable = Err("the registry is locked");

    let known = feed_from(&hub, RESET - DAY_MS);
    let active = RecordedStandings::default();
    let open = scrape_with(&known, &accounts, Ok(&active), RESET - HOUR_MS / 2).await;
    assert_eq!(outcomes(&open, "weekly"), counts([]));
    let unknown = feed_from(&hub, RESET - DAY_MS);
    for feed in [known, unknown] {
        let found = scrape_with(&feed, &accounts, unreadable, RESET + HOUR_MS).await;
        assert_eq!(outcomes(&found, "weekly"), counts([]));
        let found = scrape_with(&feed, &accounts, Ok(&disabled), RESET + 2 * HOUR_MS).await;
        assert_eq!(outcomes(&found, "weekly"), counts([("unreachable", 1.0)]));
    }
}

/// A scrape waits a bounded time for another one that hangs in the registry
/// read. It is still told the accounts; the standing records count as unread. A
/// read that is only slow lets the next scrape go ahead, and counts as unread too.
#[tokio::test(start_paused = true)]
async fn test_a_hung_registry_read_does_not_hold_the_next_scrape() {
    let feed = LossFeed::default();
    let disabled = disabled_since(RESET);
    let mut hung = Box::pin(feed.read_registry(std::future::pending()));
    assert!(futures::poll!(&mut hung).is_pending());

    let started = tokio::time::Instant::now();
    let answer = tokio::time::timeout(
        REGISTRY_WAIT * 2,
        feed.read_registry(async { served(Ok(&disabled)) }),
    )
    .await
    .expect("the wait is bounded");
    assert!(started.elapsed() >= REGISTRY_WAIT);
    assert_eq!(answer.accounts.len(), 1);
    assert!(answer.standings.is_err());

    // Vacuity guard: once the hung scrape is gone the same read is taken.
    drop(hung);
    let answer = feed.read_registry(async { served(Ok(&disabled)) }).await;
    assert!(answer.standings.is_ok());

    let slow = feed.read_registry(async {
        tokio::time::sleep(REGISTRY_WAIT * 3).await;
        served(Ok(&disabled))
    });
    let next = async {
        tokio::time::sleep(REGISTRY_WAIT + REGISTRY_WAIT / 2).await;
        feed.read_registry(async { served(Ok(&disabled)) }).await
    };
    let (slow, next) = tokio::join!(biased; slow, next);
    assert_eq!(slow.accounts.len(), 1);
    assert!(slow.standings.is_err());
    assert!(next.standings.is_ok());
}

/// A restart in the six hours before an early provider reset is certain
/// (LOSS-AREQ1, LOSS-AREQ7): the process running when it becomes certain counts
/// the window at its next refresh, and the other does not.
#[tokio::test]
async fn test_a_restart_in_the_six_hour_wait_counts_the_window_once() {
    let early_ms = RESET - 4 * DAY_MS;
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[
            (early_ms - HOUR_MS, 0.4, RESET),
            (early_ms, 0.01, early_ms + WEEK_MS),
        ],
    ));
    let accounts = vec![weekly_account("acct-w", RESET)];
    let counted = counts([("unknown", 1.0)]);

    // Restarted two hours after the early end: the first process saw it happen
    // but could not tell, the second counts it.
    let first = feed_from(&hub, early_ms - DAY_MS);
    let found = scrape(&first, &accounts, early_ms + HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([]), "too early to tell");
    let second = feed_from(&hub, early_ms + 2 * HOUR_MS);
    let found = scrape(&second, &accounts, early_ms + 3 * HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([]), "too early to tell");
    let found = scrape(&second, &accounts, early_ms + 7 * HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counted);
    assert_eq!(weekly_loss(&found), 0.0);

    // Restarted after it was certain: the first process counted it already.
    let found = scrape(&first, &accounts, early_ms + 7 * HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counted);
    let third = feed_from(&hub, early_ms + 7 * HOUR_MS);
    let found = scrape(&third, &accounts, early_ms + 8 * HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([]));

    // The account returns to the old reset only now, too late to undo the
    // reported end: that reset passes and no process counts the window again.
    hub.add_readings(
        "acct-w",
        &[
            (early_ms + 9 * HOUR_MS, 0.5, RESET),
            (RESET - HOUR_MS, 0.7, RESET),
        ],
    );
    let fourth = feed_from(&hub, early_ms + 10 * HOUR_MS);
    for (feed, expected) in [
        (&first, counted),
        (&third, counts([])),
        (&fourth, counts([])),
    ] {
        let found = scrape(feed, &accounts, RESET + HOUR_MS).await;
        assert_eq!(outcomes(&found, "weekly"), expected);
    }
}

/// The hub thins its history (AL18), which can take the reading that dated the
/// moment an early end became certain. A process started after that moment has
/// seen the window by then and does not count it (LOSS-AREQ7).
#[tokio::test]
async fn test_a_thinned_history_counts_no_window_of_the_process_before() {
    let early_ms = RESET - 4 * DAY_MS;
    let later_ms = early_ms + 45 * 60_000;
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[
            (early_ms - HOUR_MS, 0.4, RESET),
            (early_ms, 0.01, early_ms + WEEK_MS),
            (later_ms, 0.02, early_ms + WEEK_MS),
        ],
    ));
    let accounts = vec![weekly_account("acct-w", RESET)];
    let restarted_ms = early_ms + 6 * HOUR_MS + 15 * 60_000;

    let before = feed_from(&hub, early_ms - DAY_MS);
    let found = scrape(&before, &accounts, early_ms + 6 * HOUR_MS + 60_000).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("unknown", 1.0)]));
    let after = feed_from(&hub, restarted_ms);
    let found = scrape(&after, &accounts, restarted_ms + 60_000).await;
    assert_eq!(outcomes(&found, "weekly"), counts([]));

    hub.drop_reading("acct-w", early_ms);
    let now_ms = early_ms + 3 * DAY_MS;
    // Vacuity guard: the history now dates the certainty after the restart, so
    // a process that had not seen the window would count it.
    let unseen = feed_from(&hub, restarted_ms);
    let found = scrape(&unseen, &accounts, now_ms).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("unknown", 1.0)]));
    let found = scrape(&after, &accounts, now_ms).await;
    assert_eq!(outcomes(&found, "weekly"), counts([]));
}

/// LOSS-T-32 (rule C): the unspent gauge speaks only for the window its
/// reading was taken in. A reading that names no reset is shown for one window
/// length.
#[test]
fn test_the_unspent_gauge_is_nan_after_the_reset_until_the_next_reading() {
    let gauges = |kind: &str, used: f64, observed_at_ms: i64, reset_at_ms, now_ms: i64| {
        let mut account = weekly_account("acct-w", now_ms);
        account.windows = vec![WindowStatus {
            window_kind: kind.to_string(),
            scope: String::new(),
            status: "ok".to_string(),
            utilization: Some(used),
            reset_at_ms,
            observed_at_ms,
        }];
        let text = exposition(LossStatus::default(), vec![account], now_ms);
        let found = samples_of(&text, &[UNSPENT, HOURS]);
        let value = |family| gauge(&found, family, "acct-w", kind).expect("the account's series");
        (value(UNSPENT), value(HOURS))
    };

    let used_up = |now_ms| gauges("weekly", 1.0, RESET - 3 * DAY_MS, Some(RESET), now_ms);
    // Vacuity guard: just before the reset the gauge is 0, not NaN.
    assert_eq!(used_up(RESET - 1).0, 0.0);
    for now_ms in [RESET, RESET + 6 * DAY_MS] {
        let (unspent, hours) = used_up(now_ms);
        assert!(unspent.is_nan(), "the last window's {unspent} is shown");
        assert_eq!(hours, 0.0);
    }
    let read_ms = RESET + 6 * DAY_MS;
    let (unspent, hours) = gauges("weekly", 0.1, read_ms, Some(RESET + WEEK_MS), read_ms);
    assert!((unspent - 0.9).abs() < 1e-9, "{unspent}");
    assert_eq!(hours, 24.0);

    for (kind, length_ms) in [("weekly", WEEK_MS), ("rolling_5h", 5 * HOUR_MS)] {
        let (unspent, hours) = gauges(kind, 0.25, RESET, None, RESET + length_ms - 1);
        assert_eq!(unspent, 0.75, "{kind}");
        assert!(hours.is_nan(), "{kind}: an invented reset: {hours}");
        let (unspent, _) = gauges(kind, 0.25, RESET, None, RESET + length_ms);
        assert!(unspent.is_nan(), "{kind}: {unspent}");
    }
}

/// LOSS-T-33 (rule C): the weeks after a read weekly window in which nobody
/// read the account are `unknown` windows, also in a process that has seen no
/// traffic of it; no 5-hour window is assumed.
#[tokio::test]
async fn test_a_weekly_window_nobody_read_is_counted_unknown() {
    let hub = Arc::new(ScriptedHub::of_readings(
        "acct-w",
        &[(RESET - HOUR_MS, 0.4, RESET)],
    ));
    hub.add_five_hour_readings("acct-w", &[(RESET - HOUR_MS, 0.2, RESET)]);
    let feed = feed_from(&hub, RESET - DAY_MS);
    // As after a restart: the account is served, no window of it was observed.
    let mut account = weekly_account("acct-w", RESET);
    account.windows.clear();
    let accounts = vec![account];

    // Vacuity guard: the read window of each kind has its own outcome first.
    let found = scrape(&feed, &accounts, RESET + HOUR_MS).await;
    assert_eq!(outcomes(&found, "weekly"), counts([("loss", 1.0)]));
    assert_eq!(outcomes(&found, "rolling_5h"), counts([("loss", 1.0)]));

    let expected = counts([("loss", 1.0), ("unknown", 2.0)]);
    let found = scrape(&feed, &accounts, RESET + 15 * DAY_MS).await;
    assert_eq!(outcomes(&found, "weekly"), expected);
    assert_eq!(outcomes(&found, "rolling_5h"), counts([("loss", 1.0)]));

    hub.add_readings("acct-w", &[(RESET + 16 * DAY_MS, 0.1, RESET + 3 * WEEK_MS)]);
    let found = scrape(&feed, &accounts, RESET + 17 * DAY_MS).await;
    assert_eq!(hub.weekly_rows_served.load(Ordering::SeqCst), 2);
    assert_eq!(outcomes(&found, "weekly"), expected);
    assert_eq!(outcomes(&found, "rolling_5h"), counts([("loss", 1.0)]));
}

// ---------------------------------------------------------------------------
// LSM2b: the proxy's history read against the real hub
// ---------------------------------------------------------------------------

/// The real Agent Harbor server, in process, configured as the fleet's hub
/// is: single-user, with REST authentication (an owner API key and a session
/// secret). Service tokens are minted over its real HTTP route.
struct Hub {
    harness: ah_rest_server::test_harness::rest_harness::RestHarness,
    owner_key: String,
}

impl Hub {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(std::collections::HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
            deployment_mode: ah_rest_server::config::DeploymentMode::SingleUser,
            acp: ah_rest_server::config::AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..ah_rest_server::config::AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        };
        let harness = ah_rest_server::test_harness::rest_harness::RestHarness::start_with_config(
            Arc::new(ah_rest_server::test_harness::test_controller::TestTaskController::new()),
            config,
        )
        .await;
        Self { harness, owner_key }
    }

    fn url(&self) -> String {
        self.harness.rest_url.clone()
    }

    /// `ah servers proxy service-token mint --scope …` over HTTP: the status
    /// and the token (empty when refused).
    async fn mint(&self, scopes: &[&str]) -> (u16, String) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/v1/llm-proxy/service-tokens", self.url()))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&serde_json::json!({ "name": "lsm2b-proxy", "scopes": scopes }))
            .send()
            .await
            .expect("mint request");
        let status = response.status().as_u16();
        let body: serde_json::Value = response.json().await.unwrap_or_default();
        (
            status,
            body["token"].as_str().unwrap_or_default().to_string(),
        )
    }

    /// A GET of `path` with the service token: the status.
    async fn get_status(&self, path: &str, token: &str) -> u16 {
        reqwest::Client::new()
            .get(format!("{}{path}", self.url()))
            .header("authorization", format!("Bearer {token}"))
            .send()
            .await
            .expect("get")
            .status()
            .as_u16()
    }
}

/// The proxy's own client for `token`, as `serve-remote` builds it.
fn proxy_client(hub: &Hub, token: &str) -> Arc<llm_api_proxy::remote::ServerClient> {
    proxy_client_at(&hub.url(), token)
}

/// The same client for the server at `url`.
fn proxy_client_at(url: &str, token: &str) -> Arc<llm_api_proxy::remote::ServerClient> {
    Arc::new(
        llm_api_proxy::remote::ServerClient::without_connection_reuse(
            url,
            llm_api_proxy::remote::ServiceToken::new(token).expect("service token"),
            None,
            std::time::Duration::from_secs(5),
        )
        .expect("server client"),
    )
}

const HUB_ACCOUNT: &str = "claude:account-A";

/// One weekly reading of [`HUB_ACCOUNT`] as the proxy reports it.
fn weekly_reading(
    local_seq: i64,
    observed_at_ms: i64,
    used_percent: f64,
    reset_at_ms: i64,
) -> ah_rest_api_contract::AccountLimitObservationUpload {
    ah_rest_api_contract::AccountLimitObservationUpload {
        observation_id: ah_account_limits::ObservationId::generate(observed_at_ms)
            .as_str()
            .to_string(),
        local_seq,
        account_id: HUB_ACCOUNT.to_string(),
        agent: "claude".to_string(),
        limit_provider: "anthropic".to_string(),
        window_kind: "weekly".to_string(),
        scope: String::new(),
        label: None,
        used_percent: Some(used_percent),
        used: None,
        limit_value: None,
        unit: None,
        status: "ok".to_string(),
        reset_at_ms: Some(reset_at_ms),
        window_seconds: Some(WEEK_MS / 1000),
        observed_at_raw_ms: observed_at_ms,
        reset_basis: "absolute".to_string(),
        source: "proxy_header".to_string(),
        source_detail: Some("anthropic-ratelimit-unified".to_string()),
    }
}

/// Report, through the proxy's real ingest poster, a weekly window that
/// ended an hour ago at 40% used, and the first reading of the next one.
async fn report_a_rollover(client: &llm_api_proxy::remote::ServerClient, now_ms: i64) {
    use llm_api_proxy::account_limits::{IngestAnswer, IngestPoster as _};
    let ended_at = now_ms - HOUR_MS;
    let batch = ah_rest_api_contract::AccountLimitObservationsBatch {
        sent_at_ms: now_ms,
        observations: vec![
            weekly_reading(1, now_ms - 2 * HOUR_MS, 40.0, ended_at),
            weekly_reading(2, now_ms - HOUR_MS / 2, 5.0, ended_at + WEEK_MS),
        ],
        refreshed: Vec::new(),
        facts: Vec::new(),
        roster: None,
        device_status: None,
        bindings: Vec::new(),
    };
    let answer = client.post(&batch).await.expect("post the readings");
    assert!(
        matches!(answer, IngestAnswer::Acked(_)),
        "the hub did not store the readings: {answer:?}"
    );
}

/// The account the proxy knows, with the weekly window it observed.
fn hub_account(now_ms: i64) -> AccountStatus {
    let mut account = weekly_account("account-A", now_ms);
    account.agent = "claude".to_string();
    account
}

/// LSM2b, the reproduction: a proxy service token without the read scope
/// (`account-limits:write` only, all the CLI could mint before LSM2b) is
/// refused the history read by the real hub, so the exporter skips every
/// window and counts nothing: the account's series are declared at 0
/// (LOSS-AREQ7) and stay there. The write itself is
/// accepted, which shows the token is otherwise valid.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_write_only_proxy_token_is_refused_the_history_read() {
    let hub = Hub::start().await;
    let (status, token) = hub.mint(&["account-limits:write"]).await;
    assert_eq!(status, 201, "mint a write-only service token");
    let client = proxy_client(&hub, &token);
    let now_ms = Utc::now().timestamp_millis();
    report_a_rollover(&client, now_ms).await;

    let refused = client
        .history(HUB_ACCOUNT, "weekly")
        .await
        .expect_err("a write-only token must not read the history");
    let message = format!("{refused:#}");
    assert!(
        message.contains("HTTP 401") || message.contains("HTTP 403"),
        "refused for the wrong reason: {message}"
    );

    let feed = LossFeed::default();
    assert!(feed.set_history_source(client.clone()));
    // Counting from before the rollover, so only the refusal can keep the
    // loss out of the counters.
    assert!(feed.count_from(0));
    let accounts = vec![hub_account(now_ms)];
    let loss = feed
        .refresh_now(&LossInputs {
            accounts: &accounts,
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms,
        })
        .await;
    let found = samples(&exposition(loss, accounts, now_ms));
    // The account is declared at 0 (LOSS-AREQ7); a refused read counts
    // nothing. Vacuity guard: the declared series are there to be checked.
    assert!(!found.is_empty());
    assert!(
        found.iter().all(|(_, _, value)| *value == 0.0),
        "counts from a refused read: {found:?}"
    );
}

/// LSM2b: a proxy service token minted with `account-limits:read` reads the
/// hub's history through the proxy's real `ServerClient`, and the exporter
/// fills both families from it: the weekly window that ended at 40% used is
/// one loss of 0.60.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_read_scoped_proxy_token_fills_the_loss_counters_from_the_hub() {
    let hub = Hub::start().await;
    let (status, token) = hub.mint(&["account-limits:write", "account-limits:read"]).await;
    assert_eq!(status, 201, "mint a service token with the read scope");
    let client = proxy_client(&hub, &token);
    let now_ms = Utc::now().timestamp_millis();
    report_a_rollover(&client, now_ms).await;

    let history = client.history(HUB_ACCOUNT, "weekly").await.expect("read the history");
    // Vacuity guard: the hub answers the two readings just reported, so the
    // counters below come from the hub and not from an empty read.
    assert_eq!(history.rows.len(), 2, "{history:?}");

    let feed = LossFeed::default();
    assert!(feed.set_history_source(client.clone()));
    // The proxy was running when the reported window ended (LOSS-AREQ7).
    assert!(feed.count_from(0));
    let accounts = vec![hub_account(now_ms)];
    let loss = feed
        .refresh_now(&LossInputs {
            accounts: &accounts,
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms,
        })
        .await;
    let found = samples(&exposition(loss, accounts, now_ms));
    let value = |family: &str, label: &str, wanted: &str| {
        found
            .iter()
            .filter(|(name, labels, _)| {
                name == family
                    && labels.get("account").map(String::as_str) == Some("account-A")
                    && labels.get("window").map(String::as_str) == Some("weekly")
                    && labels.get(label).map(String::as_str) == Some(wanted)
            })
            .map(|(_, _, value)| *value)
            .sum::<f64>()
    };
    assert_eq!(value(ULL_FAMILIES[1], "outcome", "loss"), 1.0, "{found:?}");
    let ratio = value(ULL_FAMILIES[0], "cause", "expired");
    assert!(
        (ratio - 0.60).abs() < 1e-9,
        "unspent share {ratio}: {found:?}"
    );
}

/// LSM9 (LOSS-AREQ6, LOSS-AREQ7): the histories of every served account are
/// read, so also of one the hub knows nothing of. The real hub answers `404`
/// for it, which is "no history" and an `ok` read; a read the hub refuses still
/// counts as `failed`, and so does any other `404` (a server without the
/// route). A bare listener answers that one, because the real hub has the route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_account_without_history_is_not_a_failed_read() {
    let hub = Hub::start().await;
    let (status, token) = hub.mint(&["account-limits:write", "account-limits:read"]).await;
    assert_eq!(status, 201, "mint a service token with the read scope");
    let reader = proxy_client(&hub, &token);
    let now_ms = Utc::now().timestamp_millis();
    report_a_rollover(&reader, now_ms).await;
    // Vacuity guard: the hub does answer 404 for the account it never saw.
    let path = "/api/v1/account-limits/claude%3Aaccount-B/history?window_kind=weekly";
    assert_eq!(hub.get_status(path, &token).await, 404);

    let (status, token) = hub.mint(&["account-limits:write"]).await;
    assert_eq!(status, 201, "mint a write-only service token");
    let writer = proxy_client(&hub, &token);

    let accounts = vec![
        hub_account(now_ms),
        weekly_account("account-B", now_ms + DAY_MS),
    ];
    for (client, ok, failed) in [(reader, 4, 0), (writer, 0, 4)] {
        let feed = LossFeed::default();
        assert!(feed.set_history_source(client));
        let loss = feed
            .refresh_now(&LossInputs {
                accounts: &accounts,
                health: &[],
                standings: Ok(&RecordedStandings::default()),
                now_ms,
            })
            .await;
        // `ok`, `timeout`, `failed`, of two accounts with two windows each.
        assert_eq!(loss.reads, Some([ok, 0, failed]));
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let router = axum::Router::new().fallback(|| async {
        (
            axum::http::StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({"detail": "no such route"})),
        )
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let feed = LossFeed::default();
    assert!(feed.set_history_source(proxy_client_at(&url, &token)));
    let loss = feed
        .refresh_now(&LossInputs {
            accounts: &accounts,
            health: &[],
            standings: Ok(&RecordedStandings::default()),
            now_ms,
        })
        .await;
    server.abort();
    assert_eq!(loss.reads, Some([0, 0, 4]), "a 404 that names no account");
}

/// LSM2b: the read scope opens the history route and nothing else. The same
/// token is refused the other account-limits reads (the list, one account),
/// the credential registry's reads, and the ingest (it lacks the write
/// scope); a token the hub never issued is refused the history read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_the_read_scope_opens_only_the_history_route() {
    let hub = Hub::start().await;
    let (status, writer) = hub.mint(&["account-limits:write"]).await;
    assert_eq!(status, 201);
    let now_ms = Utc::now().timestamp_millis();
    report_a_rollover(&proxy_client(&hub, &writer), now_ms).await;
    let (status, reader) = hub.mint(&["account-limits:read"]).await;
    assert_eq!(status, 201, "mint a read-only service token");

    // Vacuity guard: the read-only token reads the history.
    let history = proxy_client(&hub, &reader)
        .history(HUB_ACCOUNT, "weekly")
        .await
        .expect("the read scope reads the history");
    assert_eq!(history.rows.len(), 2);

    for path in [
        "/api/v1/account-limits".to_string(),
        "/api/v1/account-limits/claude%3Aaccount-A".to_string(),
        "/api/v1/credentials".to_string(),
    ] {
        let status = hub.get_status(&path, &reader).await;
        assert!(
            status == 401 || status == 403,
            "the read scope opened {path}: HTTP {status}"
        );
    }

    use llm_api_proxy::account_limits::{IngestAnswer, IngestPoster as _};
    let batch = ah_rest_api_contract::AccountLimitObservationsBatch {
        sent_at_ms: now_ms,
        observations: vec![weekly_reading(1, now_ms, 6.0, now_ms + WEEK_MS)],
        refreshed: Vec::new(),
        facts: Vec::new(),
        roster: None,
        device_status: None,
        bindings: Vec::new(),
    };
    let answer = proxy_client(&hub, &reader).post(&batch).await.expect("post");
    assert!(
        matches!(answer, IngestAnswer::Status(401 | 403)),
        "a read-only token wrote observations: {answer:?}"
    );

    let unknown = format!("ahps_lsm2b-never-issued-{}", uuid::Uuid::new_v4().simple());
    let refused = proxy_client(&hub, &unknown)
        .history(HUB_ACCOUNT, "weekly")
        .await
        .expect_err("a token the hub never issued must not read the history");
    assert!(format!("{refused:#}").contains("HTTP 401"), "{refused:#}");
}
