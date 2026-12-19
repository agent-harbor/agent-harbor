// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every account the vault holds appears on every per-account series of
//! `serve-remote`'s `/metrics`, from the moment it is added
//! (`specs/Remote-LLM-Proxy.md` § Metrics, "Every account on every
//! per-account series").
//!
//! The test runs the real `serve-remote` binary against the loopback
//! provider simulator of `tests/support/remote_proxy.rs` (a mock: the test
//! needs a provider that answers on cue, which no real provider does). Every
//! account name and key here is synthetic.

use std::collections::{BTreeMap, BTreeSet};

#[path = "support/remote_proxy.rs"]
mod support;
use support::*;

const PREFIX: &str = "ah_llm_proxy_";

/// The per-account families: each names every vault account, used or not.
const PER_ACCOUNT_FAMILIES: [&str; 19] = [
    "account_healthy",
    "account_health_state",
    "account_limited",
    "account_window_utilization_ratio",
    "account_window_reset_timestamp_seconds",
    "account_live_sessions",
    "account_live_sessions_by_idle",
    "account_max_concurrent_sessions",
    "account_weekly_limit_interrupted_sessions_total",
    "account_unspent_ratio",
    "account_hours_to_reset",
    "account_tokens_total",
    "usage_unpriced_exchanges_total",
    "usage_list_price_cost_usd_total",
    "cold_cache_turns_total",
    "cold_cache_write_tokens_total",
    "cold_cache_loss_input_token_equivalents_total",
    "account_unspent_limit_loss_ratio_total",
    "account_windows_ended_total",
];

/// The per-account gauges: recomputed from the vault at each scrape.
const GAUGE_FAMILIES: [&str; 10] = [
    "account_healthy",
    "account_health_state",
    "account_limited",
    "account_window_utilization_ratio",
    "account_window_reset_timestamp_seconds",
    "account_live_sessions",
    "account_live_sessions_by_idle",
    "account_max_concurrent_sessions",
    "account_unspent_ratio",
    "account_hours_to_reset",
];

/// The loss counters: per account, exported only with a limit history source.
const LOSS_FAMILIES: [&str; 2] = [
    "account_unspent_limit_loss_ratio_total",
    "account_windows_ended_total",
];

/// Families with an `account` label whose series exist per event, not per
/// account: a label names what happened (a binding's reason, a refusal, a
/// cause, the model or usage state of an exchange, a rate-limit resource), so
/// an account with no such event has none. Any other family with an
/// `account` label must be in [`PER_ACCOUNT_FAMILIES`].
const EVENT_FAMILIES: [&str; 12] = [
    "account_bindings_total",
    "account_health_cause",
    "account_refused_since_timestamp_seconds",
    "account_refusal_last_recheck_timestamp_seconds",
    "account_refusal_rechecks_total",
    "account_refusal_resolved_timestamp_seconds",
    "usage_exchanges_total",
    "usage_tokens_total",
    "usage_reasoning_tokens_total",
    "account_ratelimit_limit",
    "account_ratelimit_remaining",
    "account_ratelimit_reset_timestamp_seconds",
];

/// Families that read a value rather than count: NaN while unread.
const READING_FAMILIES: [&str; 4] = [
    "account_window_utilization_ratio",
    "account_window_reset_timestamp_seconds",
    "account_unspent_ratio",
    "account_hours_to_reset",
];

/// One sample: family (without the prefix), labels, value.
type Sample = (String, BTreeMap<String, String>, f64);

fn parse(text: &str) -> Vec<Sample> {
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .filter_map(|line| {
            let line = line.strip_prefix(PREFIX)?;
            let (head, value) = line.rsplit_once(' ')?;
            let (family, labels) = match head.split_once('{') {
                Some((family, labels)) => (family, labels.strip_suffix('}')?),
                None => (head, ""),
            };
            let labels = labels
                .split(',')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').expect("label pair");
                    (name.to_string(), value.trim_matches('"').to_string())
                })
                .collect();
            Some((
                family.to_string(),
                labels,
                value.parse().expect("sample value"),
            ))
        })
        .collect()
}

/// `(agent, account)` of every sample of each family with an `account` label.
fn accounts_by_family(samples: &[Sample]) -> BTreeMap<String, BTreeSet<(String, String)>> {
    let mut by_family: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for (family, labels, _) in samples {
        if let Some(account) = labels.get("account") {
            let agent = labels.get("agent").cloned().unwrap_or_default();
            by_family.entry(family.clone()).or_default().insert((agent, account.clone()));
        }
    }
    by_family
}

fn values_of<'a>(
    samples: &'a [Sample],
    family: &'a str,
    account: &'a str,
) -> impl Iterator<Item = f64> + 'a {
    samples
        .iter()
        .filter(move |(name, labels, _)| {
            name == family && labels.get("account").map(String::as_str) == Some(account)
        })
        .map(|(_, _, value)| *value)
}

const ADMIN_TOKEN: &str = "ahadm_test_admin_token_every_account";

async fn scrape(proxy: &ProxyProcess, ca_pem: &str) -> Vec<Sample> {
    let admin = bearer(ADMIN_TOKEN);
    let request = format!(
        "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {admin}\r\nConnection: close\r\n\r\n"
    );
    let response = fetch(proxy.addr(), ca_pem, &request).await;
    assert_eq!(response.status, 200, "metrics: {}", response.body_text());
    parse(&response.body_text())
}

/// An account added while the proxy runs, and never used, appears on every
/// per-account series: count series at 0 (healthy at 1), reading series at
/// NaN. A removed account leaves the gauges.
#[tokio::test]
async fn test_an_account_added_and_never_used_appears_on_every_per_account_series() {
    let mut log =
        TestLog::new("test_an_account_added_and_never_used_appears_on_every_per_account_series");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for name in ["account-used", "account-idle"] {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": format!("sk-ant-api03-fake-{name}") }),
            )
            .await;
    }
    setup
        .add_account(
            ah_credentials::AgentSoftware::Codex,
            "account-other-agent",
            serde_json::json!({ "OPENAI_API_KEY": "sk-test-every-account-other" }),
        )
        .await;
    setup.set_default_account("claude", "account-used");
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
    let proxy = setup.start(&mut log, "every-account").await;
    let ca_pem = setup.ca_pem();

    // Use one account, so the per-event families have samples and the
    // used account's series hold real values.
    let opened = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "every-account", "agent": "claude" }),
    )
    .await;
    assert_eq!(opened.status, 201, "{}", opened.body_text());
    let session = basic(&capture_session_id(&opened), VALID_TOKEN);
    let answer = fetch(
        proxy.addr(),
        &ca_pem,
        &post(
            &format!("/p/{PROVIDER_HOST}/v1/messages"),
            Some(&session),
            r#"{"model":"claude-test","messages":[{"role":"user","content":"hi"}]}"#,
        ),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.body_text());

    // Added while the proxy runs, never used.
    setup
        .add_account(
            ah_credentials::AgentSoftware::Claude,
            "account-added",
            serde_json::json!({ "ANTHROPIC_API_KEY": "sk-ant-api03-fake-account-added" }),
        )
        .await;
    let samples = scrape(&proxy, &ca_pem).await;
    let by_family = accounts_by_family(&samples);
    let expected: BTreeSet<(String, String)> = [
        ("claude", "account-used"),
        ("claude", "account-idle"),
        ("claude", "account-added"),
        ("codex", "account-other-agent"),
    ]
    .into_iter()
    .map(|(agent, account)| (agent.to_string(), account.to_string()))
    .collect();

    // Every family with an `account` label is classified, so a new family
    // cannot escape the check below.
    let unclassified: Vec<&String> = by_family
        .keys()
        .filter(|family| {
            !PER_ACCOUNT_FAMILIES.contains(&family.as_str())
                && !EVENT_FAMILIES.contains(&family.as_str())
        })
        .collect();
    log.check(
        unclassified.is_empty(),
        format!(
            "families with an account label, neither per account nor per event: {unclassified:?}"
        ),
    );
    // Vacuity guard: the used account is live, so the idle zeros below are
    // not the only values.
    log.check(
        values_of(&samples, "account_live_sessions", "account-used").sum::<f64>() == 1.0,
        "the used account holds the one live session",
    );
    // Every per-account family names every account (a family with no sample
    // at all names none and fails here). The loss counters are exported only
    // with the hub's limit history, which this proxy has none of: they are
    // empty here, and tests/loss_metrics_export.rs shows them naming an
    // account with no window read.
    let gaps: Vec<String> = PER_ACCOUNT_FAMILIES
        .iter()
        .filter(|family| !LOSS_FAMILIES.contains(*family) || by_family.contains_key(**family))
        .filter_map(|family| {
            let named = by_family.get(*family).cloned().unwrap_or_default();
            let missing: Vec<_> = expected.difference(&named).collect();
            (!missing.is_empty()).then(|| format!("{family} misses {missing:?}"))
        })
        .collect();
    log.check(
        gaps.is_empty(),
        format!("every per-account family names every vault account: {gaps:#?}"),
    );
    for account in ["account-idle", "account-added", "account-other-agent"] {
        for family in READING_FAMILIES {
            let values: Vec<f64> = values_of(&samples, family, account).collect();
            log.check(
                !values.is_empty() && values.iter().all(|value| value.is_nan()),
                format!("{family} of {account} is NaN while unread: {values:?}"),
            );
        }
        for (family, value) in [
            ("account_healthy", 1.0),
            ("account_limited", 0.0),
            ("account_live_sessions", 0.0),
            ("account_live_sessions_by_idle", 0.0),
        ] {
            let values: Vec<f64> = values_of(&samples, family, account).collect();
            log.check(
                !values.is_empty() && values.iter().all(|seen| *seen == value),
                format!("{family} of {account} reads {value}: {values:?}"),
            );
        }
    }

    // Negative control: an account removed from the vault, never used,
    // leaves every per-account gauge (the gauges are recomputed from the vault
    // at each scrape; a counter keeps its series for the life of the process,
    // so `increase()` never sees one vanish).
    setup
        .remove_account(ah_credentials::AgentSoftware::Claude, "account-added")
        .await;
    let after = scrape(&proxy, &ca_pem).await;
    let removed = ("claude".to_string(), "account-added".to_string());
    let by_family_after = accounts_by_family(&after);
    for family in GAUGE_FAMILIES {
        let named = by_family_after.get(family).cloned().unwrap_or_default();
        log.check(
            !named.is_empty() && !named.contains(&removed),
            format!("{family} still names the other accounts and no longer the removed one"),
        );
    }
}
