// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The selection and admission counters of the remote proxy host (OBS-AREQ17,
//! metacraft-pm `infrastructure/fleet-observability.md` § 4.9 "New proxy
//! counters"; `specs/Remote-LLM-Proxy.md` § Selection and admission counters;
//! milestone EWS11 of `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`,
//! tests T1 to T10).
//!
//! # Mocks
//!
//! - The ranking tests (T2 to T4) run the real proxy selection with the
//!   admission stage (`candidate_order_admitted`, the call the listener makes
//!   for every opening) over real registry [`Account`] values and a real
//!   [`LimitBook`] that recorded Anthropic's unified limit headers
//!   (`observe_headers`), and turn the bound account into the real
//!   [`BindingDecision`] the listener counts. Nothing is mocked.
//! - The end-to-end tests (T1, T9) run the real `llm-api-proxy serve-remote`
//!   binary and read its `/metrics`. The provider is the loopback simulator of
//!   `tests/support/remote_proxy.rs` (external determinism: no metered or
//!   credentialed call to a real provider); it answers each account's requests
//!   with that account's invented weekly limit headers, so the proxy's limit
//!   book holds the weekly windows the reset ordering is measured on.
//! - Every account name, key and token is an invented test value
//!   (`account-A`, `account-B`, …).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use ah_credentials::{
    Account, AdmissionInputs, LaunchClass, LiveSessionCounts, OverdueBoostSettings, PolicyWeights,
    RotationState,
};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use llm_api_proxy::admin::PrometheusText;
use llm_api_proxy::remote::observability::{SelectionCounters, render_selection_counters};
use llm_api_proxy::remote::selection::{
    AdmittedOrder, BindingDecision, LimitBook, OrderInputs, ResetOrderOutcome, SelectionReason,
    SelectionSettings, candidate_order_admitted,
};

#[path = "support/remote_proxy.rs"]
mod support;

const NOW_SECS: i64 = 1_800_000_000;
const HOUR: i64 = 3_600;
/// The fleet's configured cap (`max-concurrent-per-account`).
const FLEET_CAP: u32 = 25;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(NOW_SECS, 0).expect("timestamp")
}

// ---------------------------------------------------------------------------
// The ranking fixtures (T2 to T4)
// ---------------------------------------------------------------------------

/// One account of a recorded fleet.
#[derive(Clone, Copy)]
struct Spec {
    name: &'static str,
    /// Percent of the 5-hour window used.
    five_used: u32,
    /// Seconds to the 5-hour reset.
    five_reset_secs: i64,
    /// Percent of the weekly window used.
    weekly_used: u32,
    /// Seconds to the weekly reset.
    weekly_reset_secs: i64,
    /// Live sessions bound to it.
    live: u32,
}

impl Spec {
    /// A healthy account: 10% of its 5-hour window used, reset in an hour.
    const fn weekly(name: &'static str, weekly_used: u32, weekly_reset_secs: i64) -> Self {
        Self {
            name,
            five_used: 10,
            five_reset_secs: HOUR,
            weekly_used,
            weekly_reset_secs,
            live: 0,
        }
    }

    const fn live(mut self, live: u32) -> Self {
        self.live = live;
        self
    }

    /// The 5-hour window: `used` percent, `reset_secs` to its reset.
    const fn five_hour(mut self, used: u32, reset_secs: i64) -> Self {
        self.five_used = used;
        self.five_reset_secs = reset_secs;
        self
    }
}

/// A recorded fleet: the registry accounts, the limit book that read both
/// windows of each, and the live load.
struct Fleet {
    accounts: Vec<Account>,
    book: LimitBook,
    live: LiveSessionCounts,
}

impl Fleet {
    fn record(specs: &[Spec]) -> Self {
        let book = LimitBook::default();
        for spec in specs {
            let five_reset = (NOW_SECS + spec.five_reset_secs).to_string();
            let weekly_reset = (NOW_SECS + spec.weekly_reset_secs).to_string();
            let five_used = format!("{:.2}", f64::from(spec.five_used) / 100.0);
            let weekly_used = format!("{:.2}", f64::from(spec.weekly_used) / 100.0);
            let recorded = book.observe_headers(
                AgentSoftware::Claude,
                spec.name,
                [
                    ("anthropic-ratelimit-unified-5h-status", "allowed"),
                    (
                        "anthropic-ratelimit-unified-5h-utilization",
                        five_used.as_str(),
                    ),
                    ("anthropic-ratelimit-unified-5h-reset", five_reset.as_str()),
                    ("anthropic-ratelimit-unified-7d-status", "allowed"),
                    (
                        "anthropic-ratelimit-unified-7d-utilization",
                        weekly_used.as_str(),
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
                "both windows of {} were not read: {recorded:?}",
                spec.name
            );
        }
        Self {
            accounts: specs
                .iter()
                .map(|spec| Account::new(spec.name.to_string(), AgentSoftware::Claude))
                .collect(),
            book,
            live: specs.iter().map(|spec| (spec.name.to_string(), spec.live)).collect(),
        }
    }

    /// The order the listener's admission-gated selection gives an opening on
    /// this fleet, with the hints `hints` sets.
    fn open(&self, hints: Hints<'_>) -> AdmittedOrder {
        let weights: PolicyWeights = SelectionSettings {
            max_concurrent_per_account: FLEET_CAP,
            ..SelectionSettings::default()
        }
        .weights();
        let (rotation, limited, snapshots) = (
            RotationState::default(),
            HashSet::new(),
            self.book.snapshots(),
        );
        let admission = AdmissionInputs {
            // As the listener passes it (`RemoteAccounts::ranked`).
            no_telemetry_cap: Some(ah_credentials::SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
            ..AdmissionInputs::new(LaunchClass::Interactive)
        };
        candidate_order_admitted(
            &OrderInputs {
                agent: AgentSoftware::Claude,
                accounts: &self.accounts,
                policy: None,
                default_account: None,
                session_affinity: hints.session_affinity,
                // No capture session of this opening is live: a session
                // affinity is a hint like the others, honoured below the bound.
                session_affinity_live: false,
                native_session_affinity: hints.native_session_affinity,
                associated_account: hints.associated_account,
                exclude: &[],
                alternates_only: false,
                live: &self.live,
                limited: &limited,
                limits: &snapshots,
                weights: &weights,
                overdue: &OverdueBoostSettings::default(),
                rotation: &rotation,
                now: now(),
            },
            &admission,
        )
        .expect("order")
    }

    /// The account an unnamed opening with `hints` binds (the first of the
    /// order, as `select_impl` tries it) and its decision.
    fn bind(&self, hints: Hints<'_>) -> (String, BindingDecision) {
        let order = self.open(hints);
        let first = order.ranked.first().expect("a candidate");
        (
            first.name.clone(),
            BindingDecision::of_admitted(first, &order.reset_order),
        )
    }
}

/// The hints of an opening (named accounts are bound before any ranking).
#[derive(Default, Clone, Copy)]
struct Hints<'a> {
    session_affinity: Option<&'a str>,
    native_session_affinity: Option<&'a str>,
    associated_account: Option<&'a str>,
}

/// Two accounts the ordering tells apart: `account-A` resets in a day,
/// `account-B` in four, both half spent.
fn two_apart() -> [Spec; 2] {
    [
        Spec::weekly("account-A", 50, 24 * HOUR),
        Spec::weekly("account-B", 50, 96 * HOUR),
    ]
}

/// `test_reset_order_named_and_affinity_are_never_applicable` (EWS11 T2,
/// OBS-AREQ17 item 5): on a fleet where an unnamed opening is measured, a
/// named, a session-affinity, a native-session-affinity and an
/// associated-account binding are each `not_applicable`, even when the hint is
/// the earliest-reset account.
///
/// Falsified by deciding applicability from the competitors alone (MUT M2).
#[test]
fn test_reset_order_named_and_affinity_are_never_applicable() {
    let fleet = Fleet::record(&two_apart());

    // Vacuity guard: the same fleet measures an unnamed opening.
    let (bound, decision) = fleet.bind(Hints::default());
    assert_eq!(bound, "account-A", "{decision:?}");
    assert_eq!(decision.reset_order, ResetOrderOutcome::Earliest);

    for hint in ["account-A", "account-B"] {
        for (label, hints, reason) in [
            (
                "session affinity",
                Hints {
                    session_affinity: Some(hint),
                    ..Hints::default()
                },
                SelectionReason::SessionAffinity,
            ),
            (
                "native session affinity",
                Hints {
                    native_session_affinity: Some(hint),
                    ..Hints::default()
                },
                SelectionReason::NativeSessionAffinity,
            ),
            (
                "associated account",
                Hints {
                    associated_account: Some(hint),
                    ..Hints::default()
                },
                SelectionReason::AssociatedAccount,
            ),
        ] {
            let (bound, decision) = fleet.bind(hints);
            assert_eq!(bound, hint, "{label}");
            assert_eq!(decision.reason, reason, "{label}");
            assert_eq!(
                decision.reset_order,
                ResetOrderOutcome::NotApplicable,
                "{label} on {hint}"
            );
        }
    }

    // A named account is bound before any ranking; its decision is the one
    // `select_impl` builds for it, and the measured facts never apply to it.
    let order = fleet.open(Hints::default());
    assert_eq!(
        order.reset_order.outcome("account-A", SelectionReason::Named),
        ResetOrderOutcome::NotApplicable
    );
    assert_eq!(
        BindingDecision::unranked(SelectionReason::Named, None).reset_order,
        ResetOrderOutcome::NotApplicable
    );
}

/// `test_reset_order_competitor_thresholds` (EWS11 T3, OBS-AREQ17 item 5): a
/// candidate under 10% unspent, or with a weekly reset within 6 h of the
/// earliest, is not a competitor, so the binding is `not_applicable`; at
/// exactly 10% unspent and exactly 6 h apart it is one.
///
/// Falsified by dropping or moving the 10% threshold or the 6 h separation
/// (MUT M3).
#[test]
fn test_reset_order_competitor_thresholds() {
    let outcome = |specs: &[Spec]| Fleet::record(specs).bind(Hints::default()).1.reset_order;
    let early = Spec::weekly("account-A", 50, 24 * HOUR);

    // 91% used is 9% unspent: not a competitor; 90% used is 10%: one. The
    // later account is the one that varies, so the earliest stays bound.
    assert_eq!(
        outcome(&[early, Spec::weekly("account-B", 91, 96 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "9% unspent is no competitor"
    );
    assert_ne!(
        outcome(&[early, Spec::weekly("account-B", 90, 96 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "10% unspent is a competitor"
    );
    // The earliest itself under 10%: the only competitor left is the later one.
    assert_eq!(
        outcome(&[
            Spec::weekly("account-A", 91, 24 * HOUR),
            Spec::weekly("account-B", 50, 96 * HOUR),
        ]),
        ResetOrderOutcome::NotApplicable,
        "an earliest reset with 9% unspent is no competitor"
    );

    // 5 h 59 min apart: told apart from nothing; exactly 6 h: applicable.
    assert_eq!(
        outcome(&[early, Spec::weekly("account-B", 50, 30 * HOUR - 60)]),
        ResetOrderOutcome::NotApplicable,
        "resets 5 h 59 min apart"
    );
    assert_ne!(
        outcome(&[early, Spec::weekly("account-B", 50, 30 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "resets 6 h apart"
    );

    // A third account within 6 h of the earliest is part of the leading group:
    // binding it is `earliest`, and it adds no competitor by itself.
    assert_eq!(
        outcome(&[early, Spec::weekly("account-C", 50, 28 * HOUR)]),
        ResetOrderOutcome::NotApplicable,
        "two resets 4 h apart only"
    );
}

/// `test_reset_order_blocked_and_other` (EWS11 T4): a binding elsewhere is
/// `blocked` when the admission stage denied the earliest-reset competitor or
/// it was at its concurrency bound, and `other` when it was not refused (here
/// `select_impl` moving past it, as it does for an account whose credential
/// cannot be resolved); binding the earliest is `earliest`.
///
/// Falsified by counting `blocked` as `other` or the reverse (MUT M4).
#[test]
fn test_reset_order_blocked_and_other() {
    // Admission denies `account-A`: 95% of its 5-hour window spent with 4 h
    // left and a live session (the denial of SEL-P-S10).
    let denied = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).five_hour(95, 4 * HOUR).live(1),
        Spec::weekly("account-B", 50, 96 * HOUR),
    ]);
    let (bound, decision) = denied.bind(Hints::default());
    assert_eq!(
        bound, "account-B",
        "the gate denied account-A: {decision:?}"
    );
    assert_eq!(
        decision.reset_order,
        ResetOrderOutcome::Blocked,
        "admission denial"
    );

    // `account-A` at the configured cap.
    let at_cap = Fleet::record(&[
        Spec::weekly("account-A", 50, 24 * HOUR).live(FLEET_CAP),
        Spec::weekly("account-B", 50, 96 * HOUR),
    ]);
    let (bound, decision) = at_cap.bind(Hints::default());
    assert_eq!(bound, "account-B", "account-A is at its cap: {decision:?}");
    assert_eq!(
        decision.reset_order,
        ResetOrderOutcome::Blocked,
        "cap refusal"
    );

    // Nothing refused `account-A`: it is first; a binding of the second
    // account of the same order is a miss.
    let free = Fleet::record(&two_apart());
    let order = free.open(Hints::default());
    let [first, second] = &order.ranked[..2] else {
        panic!("two ranked accounts: {:?}", order.ranked);
    };
    assert_eq!(first.name, "account-A");
    assert_eq!(
        BindingDecision::of_admitted(first, &order.reset_order).reset_order,
        ResetOrderOutcome::Earliest
    );
    assert_eq!(second.name, "account-B");
    assert_eq!(
        BindingDecision::of_admitted(second, &order.reset_order).reset_order,
        ResetOrderOutcome::Other,
        "a binding elsewhere with no refusal is a miss"
    );
}

// ---------------------------------------------------------------------------
// The exposition of the counters (T9, T10: the reset-order family)
// ---------------------------------------------------------------------------

/// The exposition of `counters`, rendered by the function `render_metrics`
/// calls.
fn render(counters: &SelectionCounters) -> String {
    let mut text = PrometheusText::new();
    render_selection_counters(&mut text, &counters.snapshot());
    text.finish()
}

/// `(labels, value)` of each sample of `family` (with its prefix) in `text`.
fn samples(text: &str, family: &str) -> Vec<(BTreeMap<String, String>, f64)> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(family)?;
            let (labels, value) = match rest.strip_prefix('{') {
                Some(rest) => {
                    let (labels, value) = rest.split_once("} ")?;
                    (labels, value)
                }
                None => ("", rest.strip_prefix(' ')?),
            };
            let labels = labels
                .split(',')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').expect("label pair");
                    (name.to_string(), value.trim_matches('"').to_string())
                })
                .collect();
            Some((labels, value.parse().expect("sample value")))
        })
        .collect()
}

const RESET_ORDER: &str = "ah_llm_proxy_account_reset_order_bindings_total";

/// `test_selection_counters_exported_at_zero_before_the_first_event` (EWS11 T9,
/// OBS-AREQ17 item 5), on the rendered counters: every seeded agent has the
/// whole closed set at 0 before any binding, the first binding reads 0 to 1,
/// and an agent is never taken back.
///
/// Falsified by creating a series at its first increment, or by dropping an
/// outcome from the closed set (MUT M9).
#[test]
fn test_selection_counters_exported_at_zero_before_the_first_event() {
    let counters = SelectionCounters::default();
    let text = render(&counters);
    assert!(
        text.contains(&format!("# TYPE {RESET_ORDER} counter")),
        "described with no agent known: {text}"
    );
    assert!(samples(&text, RESET_ORDER).is_empty(), "{text}");

    counters.seed_agents(["claude".to_string(), "codex".to_string()]);
    let before = samples(&render(&counters), RESET_ORDER);
    // Vacuity guard: the expected size comes from the closed set, not from
    // the exposition.
    assert_eq!(before.len(), 2 * ResetOrderOutcome::ALL.len(), "{before:?}");
    for agent in ["claude", "codex"] {
        for outcome in ResetOrderOutcome::ALL {
            let found = before
                .iter()
                .find(|(labels, _)| {
                    labels["agent"] == agent && labels["outcome"] == outcome.as_str()
                })
                .unwrap_or_else(|| panic!("{agent}/{} missing: {before:?}", outcome.as_str()));
            assert_eq!(found.1, 0.0);
        }
    }

    counters.record_reset_order("claude", ResetOrderOutcome::Earliest);
    // Seeding again with fewer agents takes none back.
    counters.seed_agents(Vec::new());
    let after = samples(&render(&counters), RESET_ORDER);
    assert_eq!(after.len(), before.len(), "{after:?}");
    let value = |agent: &str, outcome: &str| {
        after
            .iter()
            .find(|(labels, _)| labels["agent"] == agent && labels["outcome"] == outcome)
            .map(|(_, value)| *value)
    };
    assert_eq!(value("claude", "earliest"), Some(1.0));
    assert_eq!(value("claude", "other"), Some(0.0));
    assert_eq!(value("codex", "earliest"), Some(0.0));

    // A binding of an agent never seeded brings its whole set.
    counters.record_reset_order("goose", ResetOrderOutcome::Other);
    let grown = samples(&render(&counters), RESET_ORDER);
    assert_eq!(grown.len(), 3 * ResetOrderOutcome::ALL.len(), "{grown:?}");
}

/// `test_selection_counter_labels_are_bounded` (EWS11 T10, OBS-AREQ17 item 5,
/// LOSS-INV3), for the reset-order family: exactly the labels `agent` and
/// `outcome`, every outcome in the closed set.
///
/// Falsified by adding a label (a session id, a model) or an outcome outside
/// the set (MUT M10).
#[test]
fn test_selection_counter_labels_are_bounded() {
    let counters = SelectionCounters::default();
    for outcome in ResetOrderOutcome::ALL {
        counters.record_reset_order("claude", outcome);
    }
    let closed: HashSet<&str> = ResetOrderOutcome::ALL.iter().map(|o| o.as_str()).collect();
    let found = samples(&render(&counters), RESET_ORDER);
    assert_eq!(found.len(), closed.len(), "{found:?}");
    for (labels, _) in &found {
        let names: Vec<&str> = labels.keys().map(String::as_str).collect();
        assert_eq!(names, ["agent", "outcome"], "{labels:?}");
        assert!(closed.contains(labels["outcome"].as_str()), "{labels:?}");
    }
}

// ---------------------------------------------------------------------------
// End to end through `serve-remote` (T1, T9)
// ---------------------------------------------------------------------------

use support::*;

/// A throwaway admin token (listed by digest in the hashes file).
const ADMIN_TOKEN: &str = "ahadm_test_admin_token_selmetrics";

/// The invented accounts of the end-to-end fleet: Claude `account-A` (weekly
/// reset in a day) and `account-B` (in four days), both half spent, each with
/// its own invented key, and one Codex account.
const E2E_CLAUDE: [(&str, &str, i64); 2] = [
    ("account-A", "sk-ant-test-account-a", 24 * HOUR),
    ("account-B", "sk-ant-test-account-b", 96 * HOUR),
];

/// A provider answering each Claude account's requests with that account's
/// weekly window (half used) and a quiet 5-hour window.
async fn weekly_provider(dir: &std::path::Path) -> ProviderSim {
    let start = chrono::Utc::now().timestamp();
    ProviderSim::start_with(
        dir,
        Arc::new(move |request: &ObservedRequest| {
            let mut response = SimResponse::ok();
            let key = request.header_values("x-api-key").into_iter().next().unwrap_or_default();
            let Some((_, _, weekly)) = E2E_CLAUDE.iter().find(|(_, k, _)| *k == key) else {
                return response;
            };
            response.headers.extend(
                [
                    (
                        "anthropic-ratelimit-unified-5h-status",
                        "allowed".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-5h-utilization",
                        "0.10".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-5h-reset",
                        (start + HOUR).to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-status",
                        "allowed".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-utilization",
                        "0.50".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-reset",
                        (start + weekly).to_string(),
                    ),
                ]
                .map(|(name, value)| (name.to_string(), value)),
            );
            response
        }),
    )
    .await
}

/// The `/metrics` exposition, read with the admin token.
async fn scrape(proxy: &ProxyProcess, ca_pem: &str) -> String {
    let admin = bearer(ADMIN_TOKEN);
    let request = format!(
        "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {admin}\r\nConnection: close\r\n\r\n"
    );
    let response = fetch(proxy.addr(), ca_pem, &request).await;
    assert_eq!(response.status, 200, "metrics: {}", response.body_text());
    response.body_text()
}

/// Open a capture session with `body` and send one request through it, so
/// the provider's limit headers reach the proxy's limit book.
async fn open_and_use(proxy: &ProxyProcess, ca_pem: &str, body: serde_json::Value) {
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &body).await;
    assert_eq!(response.status, 201, "{body}: {}", response.body_text());
    let session = basic(&capture_session_id(&response), VALID_TOKEN);
    let answer = fetch(
        proxy.addr(),
        ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&session),
            r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await;
    assert_eq!(answer.status, 200, "{body}: {}", answer.body_text());
}

/// Sum of the samples of `family` per `agent` label.
fn per_agent(text: &str, family: &str) -> BTreeMap<String, f64> {
    let mut sums = BTreeMap::new();
    for (labels, value) in samples(text, family) {
        *sums.entry(labels["agent"].clone()).or_insert(0.0) += value;
    }
    sums
}

/// `test_reset_order_outcomes_partition_the_bindings` (EWS11 T1, OBS-AREQ17
/// item 5), with T9 on the live exposition: before any session every agent the
/// registry holds is exported at 0 for every outcome; after a recorded binding
/// set (named, session-affinity and unnamed openings on a fleet whose weekly
/// resets the ordering tells apart), per agent, `earliest + blocked + other +
/// not_applicable` equals the bindings `account_bindings_total` counted.
///
/// Falsified by skipping the reset-order count on one binding path (MUT M1),
/// and (the zero series) by creating a series at its first increment (MUT M9).
#[tokio::test]
async fn test_reset_order_outcomes_partition_the_bindings() {
    let mut log = TestLog::new("test_reset_order_outcomes_partition_the_bindings");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = weekly_provider(work.path()).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for (name, key, _) in E2E_CLAUDE {
        setup
            .add_account(
                AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key }),
            )
            .await;
    }
    setup
        .add_account(
            AgentSoftware::Codex,
            "account-C",
            serde_json::json!({ "OPENAI_API_KEY": "sk-test-account-c" }),
        )
        .await;
    let hashes = work.path().join("admin-token-hashes");
    std::fs::write(
        &hashes,
        format!(
            "# throwaway admin token\n{} ops\n",
            DeviceToken::new(ADMIN_TOKEN).sha256_hex()
        ),
    )
    .expect("write admin hashes");
    setup.extra_args.extend([
        "--admin-auth".to_string(),
        format!("token-hashes:{}", hashes.display()),
    ]);
    let proxy = setup.start(&mut log, "selmetrics").await;
    let ca_pem = setup.ca_pem();

    // T9: before any session, both agents of the registry at 0.
    let before = scrape(&proxy, &ca_pem).await;
    let zero = samples(&before, RESET_ORDER);
    log.check(
        zero.len() == 2 * ResetOrderOutcome::ALL.len() && zero.iter().all(|(_, v)| *v == 0.0),
        format!("every outcome of claude and codex at 0 before a binding: {zero:?}"),
    );

    // The weekly windows reach the limit book through named sessions.
    for (name, _, _) in E2E_CLAUDE {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("named-{name}"), "agent": "claude", "account": name }),
        )
        .await;
    }
    // Unnamed openings, each a new AH session; then a reopened AH session
    // (session affinity, decision Q34).
    for index in 0..20 {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": format!("unnamed-{index}"), "agent": "claude" }),
        )
        .await;
    }
    for _ in 0..2 {
        open_and_use(
            &proxy,
            &ca_pem,
            serde_json::json!({ "ah_session_id": "unnamed-0", "agent": "claude" }),
        )
        .await;
    }

    let after = scrape(&proxy, &ca_pem).await;
    log.line(format!("metrics after:\n{after}"));
    let bindings = per_agent(&after, "ah_llm_proxy_account_bindings_total");
    let reset_order = per_agent(&after, RESET_ORDER);
    let outcome = |name: &str| {
        samples(&after, RESET_ORDER)
            .into_iter()
            .filter(|(labels, _)| labels["agent"] == "claude" && labels["outcome"] == name)
            .map(|(_, value)| value)
            .sum::<f64>()
    };
    // Vacuity guard: 24 Claude bindings, of which named and affinity ones
    // (not applicable) and measured ones.
    log.check(
        bindings.get("claude") == Some(&24.0),
        format!("24 Claude bindings counted: {bindings:?}"),
    );
    log.check(
        outcome("not_applicable") >= 4.0,
        format!("the named and affinity bindings are not applicable: {reset_order:?}"),
    );
    log.check(
        outcome("earliest") >= 1.0,
        format!("at least one measured binding went to the earliest reset: {reset_order:?}"),
    );
    for (agent, count) in &bindings {
        log.check(
            reset_order.get(agent) == Some(count),
            format!(
                "{agent}: reset-order outcomes {reset_order:?} add up to the bindings {bindings:?}"
            ),
        );
    }
    log.check(
        reset_order.get("codex") == Some(&0.0),
        format!("codex keeps its zero series: {reset_order:?}"),
    );
}
