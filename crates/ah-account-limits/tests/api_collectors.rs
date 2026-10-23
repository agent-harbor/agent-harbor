// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rank-2 provider API collectors against their fixture provider
//! (`specs/Account-Limits-Dashboard.md` § Rank 2). Milestone AL10 brought
//! `anthropic.oauth_usage` so the scheduler has a real collector; milestone
//! AL12 (Claude slice) names its tests here; the ChatGPT and Gemini
//! collectors and their legs are milestone AL12b.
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
    api_collectors::{ANTHROPIC_OAUTH_BETA, ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS},
    model::CredentialKindFact,
};
use ah_cred_test_server::usage::{RecordedHeader, UsageFixture, UsageReply, UsageScript};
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

    fn last_headers(&self) -> Vec<RecordedHeader> {
        self.state
            .usage_request_headers(UsageFixture::Anthropic)
            .expect("the fixture recorded a request")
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
        oauth_scopes: None,
    }
}

fn ctx() -> CollectContext {
    CollectContext {
        device_id: "dev-al12-collector".into(),
        now_ms: NOW_MS,
    }
}

/// The fixture body's resets (`ah_cred_test_server::usage::anthropic_usage_body`),
/// Unix milliseconds: 2026-10-22T15:00:00Z and 2026-10-27T09:00:00Z.
const FIVE_HOUR_RESET_MS: i64 = 1_792_681_200_000;
const WEEKLY_RESET_MS: i64 = 1_793_091_600_000;

/// Against the fixture, `five_hour`, `seven_day`, `seven_day_opus`,
/// `seven_day_sonnet` and `extra_usage` map to `rolling_5h`, `weekly`,
/// `weekly/opus`, `weekly/sonnet` and `credits` with the fixture's
/// percentages and resets, as `provider_api` observations of this device.
/// The request carries the OAuth beta, the client's fixed headers and the
/// bearer, and no other credential-bearing header.
#[tokio::test]
async fn e2e_anthropic_oauth_usage_collector_produces_windows() {
    let fixture = Fixture::start().await;
    let collector = AnthropicOauthUsageCollector::with_base_url(&fixture.url);
    let oauth = account(CredentialKindFact::RotatingToken, Some(NOW_MS + 3_600_000));
    assert_eq!(collector.host(&oauth), "127.0.0.1");

    let collected = collector.collect(&oauth, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls(), 1, "one call per collection");
    let window = |kind: WindowKind, scope: &str| {
        collected
            .windows
            .iter()
            .find(|window| window.values.window_kind == kind && window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {kind:?}/{scope} window in {:?}", collected.windows))
    };
    let weekly_reset = WEEKLY_RESET_MS;
    for (kind, scope, used, reset) in [
        (WindowKind::Rolling5h, "", 31.0, FIVE_HOUR_RESET_MS),
        (WindowKind::Weekly, "", 58.0, weekly_reset),
        (WindowKind::Weekly, "opus", 12.0, weekly_reset),
        (WindowKind::Weekly, "sonnet", 44.0, weekly_reset),
    ] {
        let window = window(kind, scope);
        assert_eq!(window.values.used_percent, Some(used), "{kind:?}/{scope}");
        assert_eq!(window.values.reset_at_ms, Some(reset), "{kind:?}/{scope}");
    }
    let credits = window(WindowKind::Credits, "");
    assert_eq!(credits.values.unit.as_deref(), Some("usd"));
    assert_eq!(credits.values.used, Some(5.0), "500 cents used");
    for window in &collected.windows {
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(window.values.account_id, "claude:work-a");
        assert_eq!(window.values.agent, "claude");
        assert_eq!(window.values.device_id, "dev-al12-collector");
        assert_eq!(window.values.observed_at_ms, NOW_MS);
        assert_eq!(
            window.values.source_detail.as_deref(),
            Some("/api/oauth/usage")
        );
    }
    // The body names no plan, and the collector invents none.
    assert!(collected.facts.is_none());

    let headers = fixture.last_headers();
    let value = |name: &str| {
        headers
            .iter()
            .find(|header| header.name == name)
            .map(|header| header.value.clone())
    };
    assert_eq!(
        value("anthropic-beta"),
        Some(Some(ANTHROPIC_OAUTH_BETA.to_string()))
    );
    for (name, expected) in ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS {
        assert_eq!(value(name), Some(Some(expected.to_string())), "{name}");
    }
    assert!(
        value("authorization").is_some(),
        "the bearer is presented: {headers:?}"
    );
    // Nothing else that can carry a credential: the bearer is the only one,
    // and no cookie, API key or refresh token rides along.
    let credential_bearing = [
        "authorization",
        "cookie",
        "x-api-key",
        "proxy-authorization",
    ];
    let bearers: Vec<&str> = headers
        .iter()
        .map(|header| header.name.as_str())
        .filter(|name| credential_bearing.contains(name))
        .collect();
    assert_eq!(bearers, ["authorization"], "{headers:?}");
    let known: Vec<&str> = ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS
        .iter()
        .map(|(name, _)| *name)
        .chain(["authorization", "host", "accept-encoding", "user-agent"])
        .collect();
    let unexpected: Vec<&RecordedHeader> =
        headers.iter().filter(|header| !known.contains(&header.name.as_str())).collect();
    assert!(unexpected.is_empty(), "unexpected headers: {unexpected:?}");
}

/// The Claude leg of AL12's mapping test: the scripted 401, 429 with
/// `Retry-After` and a drifted body map to `Invalid`, `Throttled` and
/// `Drift`, one call each, and no error carries body text or the credential.
/// An expired access token and a setup token make no call at all.
#[tokio::test]
async fn test_api_collectors_map_401_429_and_drift() {
    let fixture = Fixture::start().await;
    let collector = AnthropicOauthUsageCollector::with_base_url(&fixture.url);
    let oauth = account(CredentialKindFact::RotatingToken, Some(NOW_MS + 3_600_000));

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
            !text.contains("Fixture") && !text.contains("usage_v2"),
            "no body text in an error: {text}"
        );
        assert_eq!(fixture.calls(), 1, "one call per collection");
    }

    // No call is made for an expired access token or a setup token (the
    // Claude Code client never calls the endpoint with one; see the module
    // documentation of `ah_account_limits::api_collectors`).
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

/// The usage endpoint's scope. A login whose stored scopes lack
/// `user:profile` is not supported and makes no call (Claude Code does not
/// call the endpoint with one); one that states `user:profile` is called; one
/// whose scopes are not stored is called, and a 403 maps to `NoUsageScope`,
/// never `Invalid`: the credential may still be good for inference.
#[tokio::test]
async fn test_anthropic_oauth_usage_collector_honours_the_usage_scope() {
    let fixture = Fixture::start().await;
    let collector = AnthropicOauthUsageCollector::with_base_url(&fixture.url);
    let with_scopes = |scopes: &[&str]| AccountRef {
        oauth_scopes: Some(scopes.iter().map(|scope| scope.to_string()).collect()),
        ..account(CredentialKindFact::RotatingToken, Some(NOW_MS + 3_600_000))
    };

    let inference_only = with_scopes(&["user:inference"]);
    assert!(!collector.supports(&inference_only));
    assert_eq!(
        collector.collect(&inference_only, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    assert_eq!(fixture.calls(), 0, "no call without user:profile");

    let login = with_scopes(&["user:inference", "user:profile"]);
    assert!(collector.supports(&login));
    collector.collect(&login, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls(), 1);

    fixture.state.set_usage_script(
        UsageScript::default().with(UsageFixture::Anthropic, UsageReply::forbidden()),
    );
    let unknown = account(CredentialKindFact::RotatingToken, Some(NOW_MS + 3_600_000));
    assert!(
        collector.supports(&unknown),
        "unknown scopes are not assumed missing"
    );
    let error = collector.collect(&unknown, &ctx()).await.expect_err("a 403");
    assert_eq!(error, CollectError::NoUsageScope);
    assert_ne!(error.code(), CollectError::Invalid.code());
    let text = format!("{error} {error:?}");
    assert!(!text.contains(TOKEN), "no credential in an error");
    assert!(
        !text.contains("Fixture"),
        "no body text in an error: {text}"
    );
    assert_eq!(fixture.calls(), 1, "one call");
}
