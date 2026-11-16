// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The unspent-limits-loss series on the proxy's exporter (milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`; LOSS-T-6, LOSS-INV3 of
//! `specs/Loss-Metrics.md`) and the at-risk gauges (milestone LSM3; LOSS-T-7,
//! LOSS-T-8).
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
//!   window `unreachable` while no standing source exists.
//! - **The clock** is the `now_ms` the feed is given, and the
//!   `generated_at_ms` of the rendered status: the at-risk test moves both
//!   through fixed instants around the fixture's reset.
//!
//! Every account name and value here is synthetic.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_credentials::account_health::{
    AccountHealthRecord, HealthState, SecondChannelOutcome, SecondChannelResult, UnhealthyCause,
};
use ah_credentials::unspent_loss::{LimitHistorySource, MAX_SERIES};
use ah_rest_api_contract::AccountLimitHistory;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use llm_api_proxy::remote::loss_metrics::{
    AT_RISK_PROMQL_24H, LossFeed, LossInputs, LossStatus, REFRESH_INTERVAL_MS,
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
        verifier: None,
        // LSM4's cold-cache counters: not under test here, and empty counters
        // render nothing, so the ULL families are read unchanged.
        cold_cache_loss: Default::default(),
        loss,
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
        .collect(&LossInputs {
            accounts: &accounts,
            health: &health,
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

    // At most 400 series for ULL (LOSS-INV3), and the same bound in the
    // library's own count.
    assert!(found.len() <= MAX_SERIES, "{} series", found.len());
    assert!(!found.is_empty());

    // A scrape inside the refresh interval reads nothing from the hub.
    let reads = hub.reads.load(Ordering::SeqCst);
    assert!(
        reads >= 33 * 2,
        "every account and window kind was read once, got {reads}"
    );
    feed.collect(&LossInputs {
        accounts: &accounts,
        health: &health,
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
        .collect(&LossInputs {
            accounts: &accounts,
            health: &health,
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
        .collect(&LossInputs {
            accounts: &fleet(0),
            health: &[],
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
                .collect(&LossInputs {
                    accounts: &accounts,
                    health: &[],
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
    // LOSS-T-7: the gauge is one minus the reading, and has no series without
    // a reading (LOSS-INV1).
    near(
        gauge(&found, UNSPENT, "acct-05", "weekly"),
        0.75,
        "unspent of the read window",
    );
    assert_eq!(
        gauge(&found, UNSPENT, "acct-06", "weekly"),
        None,
        "a value was invented"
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
    // 33 accounts of two windows each, minus what has no reading: at most
    // two series per account-window, inside the 400 of LOSS-INV3 beside the
    // loss counters (66 account-windows, 132 gauge series).
    assert!(found.len() <= 2 * 66, "{} gauge series", found.len());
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
    // acct-05 (reading) and acct-06 (no reading, so nothing to sum).
    assert!(
        AT_RISK_PROMQL_24H.contains("hours_to_reset > 0") && AT_RISK_PROMQL_24H.contains("<= 24")
    );
    let at_risk: f64 = found
        .iter()
        .filter(|(family, labels, _)| {
            family == UNSPENT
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
