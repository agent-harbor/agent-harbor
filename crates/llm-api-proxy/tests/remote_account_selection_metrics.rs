// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The metric of new bindings by days-to-reset at the remote proxy host
//! (`MAS-AREQ7`, `specs/Credentials-Management.md` § Expiry-weighted ordering,
//! the requirement's "Observation": "a metric of bindings by days-to-reset
//! bucket"; `specs/Account-Selection-Test-Strategy.md` § Expiry-weighted
//! ordering).
//!
//! # Mocks
//!
//! None. The test runs the real proxy selection
//! (`llm_api_proxy::remote::selection::candidate_order_explained`) over real
//! registry [`Account`] values and a real [`LimitBook`] that records the
//! Anthropic unified limit headers of responses (`observe_headers`), the 5-hour
//! and the weekly window of every account, exactly as the proxy host reads its
//! limit telemetry. Each binding is counted by the real
//! [`BindingCounters`] the listener counts its issued capture sessions in, from
//! the real [`BindingDecision`] the selection produced, and rendered by the
//! real Prometheus writer ([`PrometheusText`], [`render_bindings`], the very
//! function `render_metrics` calls). The fixtures are invented; `Account`
//! values are in-memory and carry no credential.

use std::collections::{BTreeMap, HashSet};

use ah_credentials::{Account, LiveSessionCounts, OverdueBoostSettings, RotationState};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::admin::PrometheusText;
use llm_api_proxy::remote::observability::{BindingCounters, render_bindings};
use llm_api_proxy::remote::selection::{
    BindingDecision, LimitBook, OrderInputs, SelectionReason, SelectionSettings,
    candidate_order_explained,
};

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

/// A recorded fleet: the registry accounts, the limit book that read both
/// windows of each, and the live load.
struct Fleet {
    accounts: Vec<Account>,
    book: LimitBook,
    live: LiveSessionCounts,
    cap: u32,
}

impl Fleet {
    /// `(name, weekly reset in hours or None for no reading, percent of the
    /// week used)`. Every account with a reading also has a **5-hour** window
    /// that resets in one hour, so a days-to-reset taken from the wrong window
    /// lands every account in the first bucket.
    fn record(accounts: &[(&str, Option<i64>, u32)], cap: u32) -> Self {
        let book = LimitBook::default();
        for (name, weekly_reset_in_hours, used_percent) in accounts {
            let Some(hours) = weekly_reset_in_hours else {
                continue;
            };
            let weekly_reset = (NOW_SECS + hours * HOUR).to_string();
            let five_hour_reset = (NOW_SECS + HOUR).to_string();
            let utilization = format!("{:.2}", f64::from(*used_percent) / 100.0);
            let recorded = book.observe_headers(
                AgentSoftware::Claude,
                name,
                [
                    ("anthropic-ratelimit-unified-5h-status", "allowed"),
                    ("anthropic-ratelimit-unified-5h-utilization", "0.10"),
                    (
                        "anthropic-ratelimit-unified-5h-reset",
                        five_hour_reset.as_str(),
                    ),
                    ("anthropic-ratelimit-unified-7d-status", "allowed"),
                    (
                        "anthropic-ratelimit-unified-7d-utilization",
                        utilization.as_str(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-reset",
                        weekly_reset.as_str(),
                    ),
                ],
                NOW_SECS * 1000,
            );
            assert!(
                recorded.len() >= 2,
                "both windows of {name} were not read: {recorded:?}"
            );
        }
        Self {
            accounts: accounts
                .iter()
                .map(|(name, _, _)| Account::new((*name).to_string(), AgentSoftware::Claude))
                .collect(),
            book,
            live: LiveSessionCounts::new(),
            cap,
        }
    }

    fn load(mut self, name: &str, sessions: u32) -> Self {
        self.live.insert(name.to_string(), sessions);
        self
    }

    /// The decision of the binding the real selection makes on this fleet: its
    /// first account, with the decision the listener exports.
    fn bind(&self) -> (String, BindingDecision) {
        let weights = SelectionSettings {
            max_concurrent_per_account: self.cap,
            ..SelectionSettings::default()
        }
        .weights();
        let limited = HashSet::new();
        let snapshots = self.book.snapshots();
        let rotation = RotationState::default();
        let order = candidate_order_explained(&OrderInputs {
            agent: AgentSoftware::Claude,
            accounts: &self.accounts,
            policy: None,
            default_account: None,
            session_affinity: None,
            session_affinity_live: false,
            native_session_affinity: None,
            forked_from_affinity: None,
            associated_account: None,
            exclude: &[],
            alternates_only: false,
            live: &self.live,
            limited: &limited,
            limits: &snapshots,
            weights: &weights,
            overdue: &OverdueBoostSettings::default(),
            rotation: &rotation,
            now: now(),
        })
        .expect("order");
        let first = order.first().expect("a candidate");
        (first.name.clone(), BindingDecision::of(first))
    }
}

/// The exposition of `counters`, rendered by the real writer.
fn render(counters: &BindingCounters) -> String {
    let mut text = PrometheusText::new();
    render_bindings(&mut text, &counters.snapshot());
    text.finish()
}

/// `test_binding_metrics_count_by_days_to_reset_bucket` (`MAS-AREQ7`,
/// `MAS-INV28`): bindings made on fixtures with known weekly resets are counted
/// in the bucket of the account's **weekly** reset (never its 5-hour one) and
/// labelled by the decision reason and whether the reset ordering decided it;
/// the exposition names an account only in the existing `account` label.
///
/// Falsified by taking the days-to-reset from the 5-hour window: every account
/// lands in the `0-1` bucket and this test goes red.
#[test]
fn test_binding_metrics_count_by_days_to_reset_bucket() {
    // Invented fleets. Weekly resets: zed 3 h (bucket 0-1), mid 40 h (1-2,
    // 1.67 days), amy 100 h (4-7, 4.17 days), plus an account with no weekly
    // reading (unknown). Every 5-hour window resets in one hour.
    let fleet = |cap| {
        Fleet::record(
            &[
                ("zed", Some(3), 40),
                ("mid", Some(40), 10),
                ("amy", Some(100), 10),
            ],
            cap,
        )
    };
    // The reset ordering decides this one (as in the expiry test): `zed` has
    // used 95 % and resets in 40 h, `amy` has used 10 % and resets in 100 h.
    let spent = || Fleet::record(&[("zed", Some(40), 95), ("amy", Some(100), 10)], 2);
    let full = || fleet(1).load("zed", 1).load("mid", 1).load("amy", 1);

    // (fleet, the account the real selection binds, its decision reason, whether
    // the reset ordering decided it, the bucket of its weekly reset).
    let cases: Vec<(Fleet, &str, SelectionReason, bool, &str)> = vec![
        (spent(), "zed", SelectionReason::Policy, true, "1-2"),
        (fleet(1), "zed", SelectionReason::Policy, false, "0-1"),
        (fleet(1), "zed", SelectionReason::Policy, false, "0-1"),
        (
            fleet(1).load("zed", 1),
            "mid",
            SelectionReason::Policy,
            false,
            "1-2",
        ),
        (
            fleet(1).load("zed", 1).load("mid", 1),
            "amy",
            SelectionReason::Policy,
            false,
            "4-7",
        ),
        // Every account at the cap: the load fallback, the weekly reset breaks
        // the tie, and the decision says so.
        (full(), "zed", SelectionReason::LoadFallback, true, "0-1"),
        // One account with no weekly reading: bound as the only account, in the
        // unknown bucket (neither favoured nor excluded, `MAS-INV4`).
        (
            Fleet::record(&[("aaa", None, 0)], 2),
            "aaa",
            SelectionReason::OnlyAccount,
            false,
            "unknown",
        ),
    ];

    let counters = BindingCounters::default();
    let mut expected: BTreeMap<(String, &str, &str, bool), u64> = BTreeMap::new();
    for (index, (fleet, account, reason, decided, bucket)) in cases.iter().enumerate() {
        let (bound, decision) = fleet.bind();
        assert_eq!(
            bound.as_str(),
            *account,
            "case {index}: the account the selection binds"
        );
        assert_eq!(
            decision.reason, *reason,
            "case {index}: the decision reason"
        );
        assert_eq!(
            decision.reset_ordering_decided, *decided,
            "case {index}: whether the reset ordering decided it"
        );
        assert_eq!(
            decision.days_to_reset_bucket(),
            *bucket,
            "case {index}: the bucket of {account}'s weekly reset"
        );
        counters.record(AgentSoftware::Claude.cli_arg(), &bound, &decision);
        *expected.entry((bound, reason.as_str(), *bucket, *decided)).or_default() += 1;
    }

    // The counted series are exactly the bindings made, by account, decision
    // reason, bucket and decision flag.
    let counted: BTreeMap<(String, String, String, bool), u64> = counters
        .snapshot()
        .into_iter()
        .map(|series| {
            assert_eq!(series.agent, "claude");
            (
                (
                    series.account,
                    series.reason,
                    series.days_to_reset,
                    series.reset_ordering_decided,
                ),
                series.count,
            )
        })
        .collect();
    let expected: BTreeMap<(String, String, String, bool), u64> = expected
        .into_iter()
        .map(|((account, reason, bucket, decided), count)| {
            (
                (account, reason.to_string(), bucket.to_string(), decided),
                count,
            )
        })
        .collect();
    assert_eq!(counted, expected, "the counted bindings");
    // The same series counted twice adds up.
    assert_eq!(
        counted[&(
            "zed".to_string(),
            "policy".to_string(),
            "0-1".to_string(),
            false
        )],
        2,
        "two bindings of zed by policy in the 0-1 bucket"
    );

    // The exposition: one counter family, the labels agent, account, reason,
    // days_to_reset and reset_ordering_decided, nothing else.
    let text = render(&counters);
    assert!(
        text.contains("# TYPE ah_llm_proxy_account_bindings_total counter"),
        "{text}"
    );
    for line in [
        r#"ah_llm_proxy_account_bindings_total{agent="claude",account="zed",reason="policy",days_to_reset="1-2",reset_ordering_decided="true"} 1"#,
        r#"ah_llm_proxy_account_bindings_total{agent="claude",account="zed",reason="policy",days_to_reset="0-1",reset_ordering_decided="false"} 2"#,
        r#"ah_llm_proxy_account_bindings_total{agent="claude",account="mid",reason="policy",days_to_reset="1-2",reset_ordering_decided="false"} 1"#,
        r#"ah_llm_proxy_account_bindings_total{agent="claude",account="amy",reason="policy",days_to_reset="4-7",reset_ordering_decided="false"} 1"#,
        r#"ah_llm_proxy_account_bindings_total{agent="claude",account="zed",reason="load_fallback",days_to_reset="0-1",reset_ordering_decided="true"} 1"#,
        r#"ah_llm_proxy_account_bindings_total{agent="claude",account="aaa",reason="only_account",days_to_reset="unknown",reset_ordering_decided="false"} 1"#,
    ] {
        assert!(
            text.lines().any(|candidate| candidate == line),
            "missing {line:?} in\n{text}"
        );
    }
    let allowed = [
        "agent",
        "account",
        "reason",
        "days_to_reset",
        "reset_ordering_decided",
    ];
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let labels = line
            .split_once('{')
            .and_then(|(_, rest)| rest.split_once('}'))
            .map(|(labels, _)| labels)
            .expect("a labelled sample");
        let keys: Vec<&str> = labels
            .split(',')
            .map(|pair| pair.split_once('=').expect("key=value").0)
            .collect();
        assert_eq!(keys, allowed, "the labels of {line}");
        // An account name appears only as the value of the `account` label: take
        // that label out and no name is left (no name in the reason, the
        // bucket or the metric name).
        let account = labels
            .split(',')
            .find_map(|pair| pair.strip_prefix("account=\""))
            .and_then(|value| value.strip_suffix('"'))
            .expect("an account label");
        let without_account = line.replacen(&format!("account=\"{account}\""), "", 1);
        for name in ["zed", "mid", "amy", "aaa"] {
            assert!(
                !without_account.contains(name),
                "{name} outside the account label of {line}"
            );
        }
    }
}
