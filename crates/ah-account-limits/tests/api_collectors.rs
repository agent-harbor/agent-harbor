// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rank-2 provider API collectors against their fixture provider
//! (`specs/Account-Limits-Dashboard.md` § Rank 2; milestone AL10 brings
//! `anthropic.oauth_usage` so the scheduler has a real collector, and
//! milestone AL12 adds the ChatGPT and Gemini collectors and their tests to
//! this file).
//!
//! # Mocks
//!
//! `ah-cred-test-server` replaces `api.anthropic.com`: tests must not call a
//! real provider (no real accounts in CI, external determinism, and blast
//! radius on the operator's accounts). The collector, its HTTP client and the
//! body parser are the production code. Account names and tokens are invented.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    CollectContext, CollectError, LimitProvider, LimitSource, WindowKind,
    model::CredentialKindFact,
};
use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_domain_types::AgentSoftware;

/// An invented access token, searched for in every error's text.
const TOKEN: &str = "sk-ant-oat01-AL10MARKER-collector-access-91c2";
const NOW_MS: i64 = 1_800_000_000_000;

struct Fixture {
    state: AppState,
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        let state = AppState::new(ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self {
            state,
            url: format!("http://{addr}"),
            task,
        }
    }

    fn calls(&self) -> u64 {
        self.state.usage_calls().get("anthropic").copied().unwrap_or(0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn account(kind: CredentialKindFact, expires_at_ms: Option<i64>) -> AccountRef {
    AccountRef {
        account_id: "claude:work-a".into(),
        agent: AgentSoftware::Claude,
        account_name: "work-a".into(),
        limit_provider: LimitProvider::Anthropic,
        credential_kind: Some(kind),
        headers: AccountHeaders::new([("authorization".to_string(), format!("Bearer {TOKEN}"))]),
        access_expires_at_ms: expires_at_ms,
    }
}

fn ctx() -> CollectContext {
    CollectContext {
        device_id: "dev-al10-collector".into(),
        now_ms: NOW_MS,
    }
}

/// A 200 maps to `provider_api` windows; 401, 429 + `Retry-After` and a
/// drifted body map to their typed errors with no body text; an expired
/// access token and a setup token make no call at all.
#[tokio::test]
async fn anthropic_oauth_usage_collector_maps_the_fixture_answers() {
    let fixture = Fixture::start().await;
    let collector = AnthropicOauthUsageCollector::with_base_url(&fixture.url);
    let oauth = account(CredentialKindFact::RotatingToken, Some(NOW_MS + 3_600_000));
    assert_eq!(collector.host(&oauth), "127.0.0.1");

    let collected = collector.collect(&oauth, &ctx()).await.expect("a 200 collects");
    let kinds: Vec<(WindowKind, String)> = collected
        .windows
        .iter()
        .map(|window| (window.values.window_kind, window.values.scope.clone()))
        .collect();
    assert!(
        kinds.contains(&(WindowKind::Rolling5h, String::new())),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&(WindowKind::Weekly, String::new())),
        "{kinds:?}"
    );
    for window in &collected.windows {
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(window.values.account_id, "claude:work-a");
        assert_eq!(window.values.device_id, "dev-al10-collector");
        assert_eq!(window.values.observed_at_ms, NOW_MS);
    }
    assert_eq!(fixture.calls(), 1);

    let scripted = [
        (UsageReply::unauthorized(), CollectError::Invalid),
        (
            UsageReply::throttled(120),
            CollectError::Throttled {
                retry_after: Some(Duration::from_secs(120)),
            },
        ),
        (
            UsageReply::drifted(),
            CollectError::Drift {
                surface: "anthropic.oauth_usage",
            },
        ),
    ];
    for (reply, expected) in scripted {
        fixture
            .state
            .set_usage_script(UsageScript::default().with(UsageFixture::Anthropic, reply));
        let error = collector.collect(&oauth, &ctx()).await.expect_err("scripted failure");
        assert_eq!(error, expected);
        let text = format!("{error} {error:?}");
        assert!(!text.contains(TOKEN), "no credential in an error");
        assert!(
            !text.contains("Fixture"),
            "no body text in an error: {text}"
        );
        assert_eq!(fixture.calls(), 1, "one call per collection");
    }

    // No call is made for an expired access token or an unsupported setup token.
    fixture.state.set_usage_script(UsageScript::default());
    let expired = account(CredentialKindFact::RotatingToken, Some(NOW_MS - 1));
    assert_eq!(
        collector.collect(&expired, &ctx()).await,
        Err(CollectError::CredentialExpiredAwaitingAgentRefresh)
    );
    let setup = account(CredentialKindFact::LongLivedIssuedToken, None);
    assert!(!collector.supports(&setup));
    assert_eq!(
        collector.collect(&setup, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    assert_eq!(fixture.calls(), 0, "neither made a call");
}

/// A connection that cannot be made is a transport error, not a credential
/// verdict.
#[tokio::test]
async fn anthropic_oauth_usage_collector_reports_transport_failures() {
    // A port that was just free: nothing listens on it once the probe closes.
    let probe = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind a probe");
    let url = format!("http://{}", probe.local_addr().expect("probe address"));
    drop(probe);
    let collector = AnthropicOauthUsageCollector::with_base_url(&url);
    let oauth = account(CredentialKindFact::RotatingToken, None);
    match collector.collect(&oauth, &ctx()).await {
        Err(CollectError::Transport { .. }) => {}
        other => panic!("expected a transport error, got {other:?}"),
    }
}
