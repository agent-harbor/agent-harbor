// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The selection strategies of a remote proxy host
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1, "How a strategy
//! name travels"; milestone M7 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`): the
//! capture-session request's `selection_strategy`, the capability the host
//! advertises and the `remote_proxy_unknown_strategy` refusal.
//!
//! Every test runs the real `llm-api-proxy serve-remote` binary as a separate
//! process with a real temporary `ah-credentials` registry of three fake
//! Claude API keys, and talks to it over real TLS.
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server stands in for
//!   `api.anthropic.com`; it answers every request `200` with the unified
//!   rate-limit headers a Claude account's responses carry, chosen by the
//!   `x-api-key` it received (the fake key of the account), so the proxy's
//!   limit book reads a known 5-hour share per account, exactly as it does
//!   from the real provider. Justification: external determinism, no metered
//!   call, and the headroom each strategy orders by is known in advance.
//! - **Static device-token verifier** (`--device-tokens`), as in the other
//!   `serve-remote` tests.
//!
//! Every key, token and account here is a fake test value.

#[path = "support/remote_proxy.rs"]
mod support;

use support::*;

const REQUEST_BODY: &str = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
const PLACEHOLDER: &str = "ah-proxy-managed";

/// The three accounts, with the share of their 5-hour window the provider
/// reports as used (so the headroom each has): alpha 30 % (0.7 left), beta
/// 40 % (0.6 left), gamma 10 % (0.9 left).
const ACCOUNTS: [(&str, &str); 3] = [("alpha", "0.30"), ("beta", "0.40"), ("gamma", "0.10")];

fn key_of(account: &str) -> String {
    format!("sk-ant-api03-fake-{account}-account-key")
}

fn used_by(key: &str) -> &'static str {
    ACCOUNTS
        .iter()
        .find(|(account, _)| key_of(account) == key)
        .map_or("0.00", |(_, used)| used)
}

/// The provider: `200` with the unified 5-hour and weekly headers of the
/// account whose key the request carried.
fn provider_with_limits() -> Responder {
    Arc::new(|request: &ObservedRequest| {
        let key = request.header_values("x-api-key").concat();
        let reset = (chrono::Utc::now().timestamp() + 3 * 3600).to_string();
        let weekly_reset = (chrono::Utc::now().timestamp() + 5 * 86_400).to_string();
        let mut response = SimResponse::ok();
        response.headers.extend([
            (
                "anthropic-ratelimit-unified-5h-status".to_string(),
                "allowed".to_string(),
            ),
            (
                "anthropic-ratelimit-unified-5h-utilization".to_string(),
                used_by(&key).to_string(),
            ),
            ("anthropic-ratelimit-unified-5h-reset".to_string(), reset),
            (
                "anthropic-ratelimit-unified-7d-status".to_string(),
                "allowed".to_string(),
            ),
            (
                "anthropic-ratelimit-unified-7d-utilization".to_string(),
                "0.10".to_string(),
            ),
            (
                "anthropic-ratelimit-unified-7d-reset".to_string(),
                weekly_reset,
            ),
        ]);
        response
    })
}

struct Opened {
    status: u16,
    json: serde_json::Value,
}

impl Opened {
    fn account(&self) -> String {
        self.json["account"].as_str().unwrap_or_default().to_string()
    }

    fn auth(&self) -> String {
        basic(
            self.json["capture_session_id"].as_str().expect("capture_session_id"),
            VALID_TOKEN,
        )
    }
}

async fn open(proxy: &ProxyProcess, ca_pem: &str, body: serde_json::Value) -> Opened {
    let response = open_capture_session(proxy.addr(), ca_pem, VALID_TOKEN, &body).await;
    Opened {
        status: response.status,
        json: serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null),
    }
}

/// One request through the session `auth` names, so the proxy reads the
/// account's limit headers and the session's use is recent.
async fn call(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> u16 {
    let request = format!(
        "POST /p/{PROVIDER_HOST}/v1/messages HTTP/1.1\r\nHost: {PUBLIC_NAME}\r\ncontent-type: application/json\r\nProxy-Authorization: {auth}\r\nx-api-key: {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{REQUEST_BODY}",
        REQUEST_BODY.len()
    );
    fetch(proxy.addr(), ca_pem, &request).await.status
}

fn named(id: &str, account: &str) -> serde_json::Value {
    serde_json::json!({ "ah_session_id": id, "agent": "claude", "account": account })
}

fn with_strategy(id: &str, strategy: &str) -> serde_json::Value {
    serde_json::json!({ "ah_session_id": id, "agent": "claude", "selection_strategy": strategy })
}

/// ASTR-AREQ1 on the proxy host: with three accounts of known headroom (alpha
/// 0.7, beta 0.6, gamma 0.9) that were used in the order alpha, beta, gamma,
/// `highest-limit` chooses gamma (the most headroom) and `round-robin` cycles
/// alpha, beta, gamma (the least recently used first); a hint (steps 1 to 3)
/// is not affected by a strategy; a name the host does not serve is refused
/// with the names it serves, and `auto` is `balanced`.
#[tokio::test]
async fn a_launch_names_the_strategy_that_orders_the_scored_selection() {
    let mut log = TestLog::new("a_launch_names_the_strategy_that_orders_the_scored_selection");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start_with(work.path(), provider_with_limits()).await;
    let mut setup = ProxySetup::bare(work.path()).with_provider(&provider);
    for (name, _) in ACCOUNTS {
        setup
            .add_account(
                ah_credentials::AgentSoftware::Claude,
                name,
                serde_json::json!({ "ANTHROPIC_API_KEY": key_of(name) }),
            )
            .await;
    }
    // Room for every session below, so the cap never decides.
    setup.set_config_extra("[credentials.selection]\nmax-concurrent-per-account = 10\n");
    let proxy = setup.start(&mut log, "strategies").await;
    let ca_pem = setup.ca_pem();

    // The accounts are used in the order alpha, beta, gamma: each has its
    // limit headers read and a session whose last use is later than the
    // previous account's.
    for (index, (name, _)) in ACCOUNTS.iter().enumerate() {
        let session = open(&proxy, &ca_pem, named(&format!("seed-{name}"), name)).await;
        log.check(
            session.status == 201 && session.account() == *name,
            format!("the named session of {name} is issued: {}", session.json),
        );
        log.check(
            call(&proxy, &ca_pem, &session.auth()).await == 200,
            format!("the request {index} of {name} is served"),
        );
        sleep(Duration::from_millis(20)).await;
    }

    // `highest-limit`: gamma, which has the most headroom (0.9) although it
    // was used most recently. Vacuity guard: `round-robin` over the same
    // accounts does not choose it.
    let highest = open(&proxy, &ca_pem, with_strategy("highest", "highest-limit")).await;
    log.check(
        highest.status == 201 && highest.account() == "gamma",
        format!(
            "highest-limit chooses the account with the most headroom: {}",
            highest.json
        ),
    );

    // `round-robin`: the least recently used account each time, so three
    // consecutive choices cycle through the three accounts. Each choice is a
    // new session, which makes its account the most recently used.
    // After the seeds and the `highest-limit` session the order of last use is
    // alpha, beta, gamma (the new gamma session is the latest).
    let mut cycle = Vec::new();
    for index in 0..3 {
        sleep(Duration::from_millis(20)).await;
        let opened = open(
            &proxy,
            &ca_pem,
            with_strategy(&format!("rr-{index}"), "round-robin"),
        )
        .await;
        log.line(format!("round-robin {index}: {}", opened.json));
        log.check(opened.status == 201, "a round-robin session is issued");
        cycle.push(opened.account());
    }
    log.check(
        cycle == ["alpha", "beta", "gamma"],
        format!("round-robin cycles from the least recently used account: {cycle:?}"),
    );
    // Negative control for the vacuity guard: the same state, asked
    // `highest-limit`, is gamma again, which `round-robin`'s next choice (the
    // least recently used: alpha) is not.
    let again = open(
        &proxy,
        &ca_pem,
        with_strategy("highest-again", "highest-limit"),
    )
    .await;
    log.check(
        again.account() == "gamma",
        format!("highest-limit is not the cycle: {}", again.json),
    );
    let next = open(&proxy, &ca_pem, with_strategy("rr-next", "round-robin")).await;
    log.check(
        next.account() != "gamma",
        format!(
            "round-robin is not the account with the most headroom: {}",
            next.json
        ),
    );

    // Steps 1 to 3 come before any strategy: a named account and a hint win.
    let pinned = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "named-over-strategy", "agent": "claude",
            "account": "beta", "selection_strategy": "highest-limit"
        }),
    )
    .await;
    log.check(
        pinned.account() == "beta" && pinned.json["selection_reason"] == "named",
        format!(
            "a named account is not affected by a strategy: {}",
            pinned.json
        ),
    );
    let hinted = open(
        &proxy,
        &ca_pem,
        serde_json::json!({
            "ah_session_id": "hinted-over-strategy", "agent": "claude",
            "associated_account": "beta", "selection_strategy": "highest-limit"
        }),
    )
    .await;
    log.check(
        hinted.account() == "beta" && hinted.json["selection_reason"] == "associated_account",
        format!(
            "the device's hint is not affected by a strategy: {}",
            hinted.json
        ),
    );

    // `auto` is `balanced`, and so is no strategy at all: both are issued by
    // the scored selection and say so.
    for (id, body) in [
        ("auto", with_strategy("auto", "auto")),
        ("balanced", with_strategy("balanced", "balanced")),
        (
            "none",
            serde_json::json!({ "ah_session_id": "none", "agent": "claude" }),
        ),
    ] {
        let opened = open(&proxy, &ca_pem, body).await;
        log.check(
            opened.status == 201
                && matches!(
                    opened.json["selection_reason"].as_str(),
                    Some("policy" | "only_account")
                ),
            format!("{id} is the scored selection: {}", opened.json),
        );
    }

    // A strategy the host does not serve is refused, naming the names it serves,
    // and no session is issued for it.
    for unknown in ["cheapest", "default", "Round Robin"] {
        let refused = open(&proxy, &ca_pem, with_strategy("refused", unknown)).await;
        let message = refused.json["message"].as_str().unwrap_or_default();
        log.check(
            refused.status == 400
                && refused.json["error"] == "remote_proxy_unknown_strategy"
                && ["balanced", "highest-limit", "round-robin"]
                    .iter()
                    .all(|name| message.contains(name)),
            format!(
                "{unknown:?} is refused with the served names: {}",
                refused.json
            ),
        );
    }
    // A long name is not echoed whole.
    let long = open(&proxy, &ca_pem, with_strategy("long", &"x".repeat(5000))).await;
    log.check(
        long.status == 400 && long.json["message"].as_str().is_some_and(|m| m.len() < 500),
        "a long strategy name is bounded in the refusal",
    );

    // The host advertises the capability, without a token.
    let health = fetch(
        proxy.addr(),
        &ca_pem,
        &get("/.well-known/agent-harbor/health", None),
    )
    .await;
    let health: serde_json::Value = serde_json::from_slice(&health.body).expect("health JSON");
    log.check(
        health["capabilities"]["selection_strategies"]
            == serde_json::json!(["balanced", "highest-limit", "round-robin"]),
        format!("the host advertises selection_strategies: {health}"),
    );
}
