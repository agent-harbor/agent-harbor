// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The setup-token probe, `anthropic.unified_probe`, against its fixture
//! provider (`specs/Account-Limits-Dashboard.md` § "Staleness-triggered
//! refresh and the setup-token probe"; milestone AL25).
//!
//! # Mocks
//!
//! `ah-cred-test-server`'s inference fixture replaces `api.anthropic.com`'s
//! Messages API: tests must never call a real provider, and least of all
//! with a request that spends an operator's quota (no real accounts in CI,
//! external determinism, blast radius). The fixture answers with the
//! `anthropic-ratelimit-unified-*` headers it is scripted with and records
//! each request's shape (`max_tokens`, model, message count; never the
//! content or the credential), so a probe that grew is caught. The
//! collector, its HTTP client and the header parser are the production
//! code. Account names and tokens are invented.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicUnifiedProbeCollector,
    CollectContext, CollectError, CollectorRank, HeaderFamily, HttpStatusClass, LimitProvider,
    LimitSource, WindowKind, WindowStatus, model::CredentialKindFact,
};
use ah_cred_test_server::inference::{
    InferenceReply, InferenceScript, UnifiedWindow, unified_headers,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_domain_types::AgentSoftware;

/// An invented setup token, searched for in every error's text.
const TOKEN: &str = "sk-ant-oat01-AL25MARKER-probe-setup-token-5d1e";
const NOW_MS: i64 = 1_800_000_000_000;
const RESET_5H_SECS: i64 = 1_800_000_000 + 3 * 3600;
const RESET_7D_SECS: i64 = 1_800_000_000 + 4 * 24 * 3600;

async fn fixture() -> (AppState, String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(ServerConfig::default());
    let (addr, task) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    (state, format!("http://{addr}"), task)
}

fn script(state: &AppState, reply: InferenceReply) {
    let mut script = InferenceScript::default();
    script.by_credential.insert(TOKEN.to_string(), reply.for_account("work-a"));
    state.set_inference_script(script);
}

fn windows(fifth: f64, status: &'static str) -> Vec<(String, String)> {
    unified_headers(&[
        UnifiedWindow {
            label: "5h",
            utilization: fifth,
            reset_unix_secs: RESET_5H_SECS,
            status,
        },
        UnifiedWindow {
            label: "7d",
            utilization: 0.1,
            reset_unix_secs: RESET_7D_SECS,
            status: "allowed",
        },
    ])
}

fn account(kind: CredentialKindFact, provider: LimitProvider) -> AccountRef {
    AccountRef {
        account_id: "claude:work-a".into(),
        agent: AgentSoftware::Claude,
        account_name: "work-a".into(),
        limit_provider: provider,
        credential_kind: Some(kind),
        headers: AccountHeaders::new([("Authorization".to_string(), format!("Bearer {TOKEN}"))]),
        access_expires_at_ms: None,
        oauth_scopes: Some(vec!["user:inference".into()]),
        google_cloud_project: None,
        browser_profile: None,
    }
}

fn setup_token() -> AccountRef {
    account(
        CredentialKindFact::LongLivedIssuedToken,
        LimitProvider::Anthropic,
    )
}

fn ctx() -> CollectContext {
    CollectContext {
        device_id: "dev-al25-probe".into(),
        now_ms: NOW_MS,
    }
}

/// One probe is one request of one output token and one fixed message, and
/// its answer's unified headers become `proxy_header` windows tagged
/// `setup-token-probe`, so a query on `source_detail` counts probe calls
/// apart from the proxy's own `anthropic-ratelimit-unified` readings.
/// Only a setup-token Claude account is served: an OAuth login (free usage
/// API), an API key and a setup token without a bearer are not, and no
/// request is made for them.
#[tokio::test]
async fn test_unified_probe_sends_one_minimal_request_and_records_the_unified_windows() {
    let (state, url, task) = fixture().await;
    script(&state, InferenceReply::ok(windows(0.42, "allowed")));
    let probe = AnthropicUnifiedProbeCollector::with_base_url(&url);
    assert_eq!(probe.rank(), CollectorRank::QuotaProbe);
    assert_eq!(probe.id().as_str(), "anthropic.unified_probe");

    let collected = probe.collect(&setup_token(), &ctx()).await.expect("a reading");
    let mut read: Vec<(WindowKind, Option<f64>, Option<i64>)> = collected
        .windows
        .iter()
        .map(|window| {
            (
                window.values.window_kind,
                window.values.used_percent.map(|used| used.round()),
                window.values.reset_at_ms,
            )
        })
        .collect();
    read.sort_by_key(|(kind, _, _)| kind.as_str());
    assert_eq!(
        read,
        vec![
            (
                WindowKind::Rolling5h,
                Some(42.0),
                Some(RESET_5H_SECS * 1000)
            ),
            (WindowKind::Weekly, Some(10.0), Some(RESET_7D_SECS * 1000)),
        ]
    );
    for window in &collected.windows {
        assert_eq!(window.values.source, LimitSource::ProxyHeader);
        // The literal is the operator's counting query
        // (`specs/Account-Limits-Dashboard.md` § "Counting probe calls"):
        // changing the spelling breaks every saved query.
        assert_eq!(
            window.values.source_detail.as_deref(),
            Some("setup-token-probe")
        );
        assert_ne!(
            window.values.source_detail.as_deref(),
            Some(HeaderFamily::AnthropicUnified.as_str())
        );
        assert_eq!(window.values.account_id, "claude:work-a");
        assert_eq!(window.values.device_id, "dev-al25-probe");
        assert_eq!(window.values.observed_at_ms, NOW_MS);
    }
    let requests = state.messages_requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request = &requests[0];
    assert_eq!(
        request.account, "work-a",
        "the request carried the account's bearer"
    );
    assert_eq!(request.max_tokens, Some(1));
    assert_eq!(request.messages, Some(1));
    assert_eq!(request.model.as_deref(), Some("claude-haiku-4-5"));
    assert_eq!(request.anthropic_version.as_deref(), Some("2023-06-01"));
    assert!(
        request.anthropic_beta.as_deref().is_some_and(
            |beta| beta.contains("oauth-2025-04-20") && beta.contains("claude-code-20250219")
        ),
        "{request:?}"
    );
    // The client identity a Claude subscription credential is served with,
    // as the proxy's subscription mode sends it.
    assert!(
        request
            .user_agent
            .as_deref()
            .is_some_and(|agent| agent.starts_with("claude-cli/")),
        "{request:?}"
    );
    assert_eq!(request.x_app.as_deref(), Some("cli"));
    assert!(request.claude_code_system, "{request:?}");

    // Not served: no request is made.
    let mut no_bearer = setup_token();
    no_bearer.headers = AccountHeaders::default();
    for (what, other) in [
        (
            "an OAuth login",
            account(CredentialKindFact::RotatingToken, LimitProvider::Anthropic),
        ),
        (
            "an API key",
            account(CredentialKindFact::StaticKey, LimitProvider::AnthropicApi),
        ),
        ("a setup token without a bearer", no_bearer),
    ] {
        assert!(!probe.supports(&other), "{what}");
        assert_eq!(
            probe.collect(&other, &ctx()).await,
            Err(CollectError::Unsupported),
            "{what}"
        );
    }
    assert_eq!(state.messages_requests().len(), 1, "no further request");
    task.abort();
}

/// A limited account's 429 is a reading (the `rejected` status, the reset,
/// the `Retry-After`); a 401 is `Invalid`, a 403 `NoUsageScope` (never a
/// verdict on the credential), a 5xx and an answer without the unified
/// headers are transport errors. No error's text holds the token.
#[tokio::test]
async fn test_unified_probe_reads_a_429_and_maps_refusals_without_leaking() {
    let (state, url, task) = fixture().await;
    let probe = AnthropicUnifiedProbeCollector::with_base_url(&url);

    let mut limited = windows(1.0, "rejected");
    limited.push(("retry-after".to_string(), "120".to_string()));
    script(&state, InferenceReply::rate_limited(limited));
    let collected = probe.collect(&setup_token(), &ctx()).await.expect("a 429 is a reading");
    let five = collected
        .windows
        .iter()
        .find(|window| window.values.window_kind == WindowKind::Rolling5h)
        .expect("the 5-hour window");
    assert_eq!(five.values.status, WindowStatus::Limited);
    // A refused probe spent quota too: it is tagged and countable as well.
    assert!(
        collected
            .windows
            .iter()
            .all(|window| window.values.source_detail.as_deref() == Some("setup-token-probe"))
    );
    assert_eq!(
        collected.retry_after,
        Some(std::time::Duration::from_secs(120))
    );

    let cases: Vec<(InferenceReply, CollectError)> = vec![
        (
            InferenceReply {
                status: 401,
                headers: Vec::new(),
                account: None,
                body: None,
            },
            CollectError::Invalid {
                status: Some(HttpStatusClass::Unauthorized),
            },
        ),
        (
            InferenceReply {
                status: 403,
                headers: windows(0.2, "allowed"),
                account: None,
                body: None,
            },
            CollectError::NoUsageScope,
        ),
        (
            InferenceReply {
                status: 529,
                headers: Vec::new(),
                account: None,
                body: None,
            },
            CollectError::Transport {
                code: "status_5xx",
                status: Some(HttpStatusClass::ServerError),
            },
        ),
        (
            InferenceReply::ok(Vec::new()),
            CollectError::transport(ah_account_limits::probe::NO_LIMIT_HEADERS),
        ),
    ];
    for (reply, expected) in cases {
        let status = reply.status;
        script(&state, reply);
        let error = probe.collect(&setup_token(), &ctx()).await.expect_err("an error");
        assert_eq!(error, expected, "HTTP {status}");
        assert!(!error.to_string().contains(TOKEN), "HTTP {status}: {error}");
        assert!(!format!("{error:?}").contains(TOKEN), "HTTP {status}");
    }
    task.abort();
}
