// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rank-2 provider API collectors against their fixture provider
//! (`specs/Account-Limits-Dashboard.md` § Rank 2). Milestone AL10 brought
//! `anthropic.oauth_usage` so the scheduler has a real collector; milestone
//! AL12 (Claude slice) names its tests here; milestone AL12b adds the
//! `openai_chatgpt.wham_usage` and `google_code_assist.retrieve_user_quota`
//! legs (the tests suffixed `_chatgpt_and_gemini` and the two `e2e_` tests
//! that name them); milestone AL14 the `github_copilot.copilot_internal_user`
//! and `openrouter.key` legs.
//!
//! # Mocks
//!
//! `ah-cred-test-server` replaces `api.anthropic.com`, `chatgpt.com`,
//! `cloudcode-pa.googleapis.com`, `api.github.com` and `openrouter.ai`: tests must not call a
//! real provider (no real accounts in CI, external determinism, and blast
//! radius on the operator's accounts). The collector, its HTTP client and the
//! body parser are the production code. Account names and tokens are invented.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    ChatgptWhamUsageCollector, CollectContext, CollectError, GithubCopilotUserCollector,
    GoogleCodeAssistQuotaCollector, HttpStatusClass, LimitProvider, LimitSource,
    OpenRouterKeyCollector, SignedInState, WindowKind, WindowStatus,
    api_collectors::{
        ANTHROPIC_OAUTH_BETA, ANTHROPIC_OAUTH_USAGE_CLIENT_HEADERS,
        CHATGPT_WHAM_USAGE_CLIENT_HEADERS, CODE_ASSIST_CLIENT_HEADERS,
    },
    model::CredentialKindFact,
};
use ah_cred_test_server::usage::{
    GEMINI_QUOTA_GET_CALLS, GOOGLE_OAUTH_TOKEN_CALLS, OPENAI_OAUTH_TOKEN_CALLS, RecordedHeader,
    UsageFixture, UsageReply, UsageScript,
};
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
        self.calls_of("anthropic")
    }

    /// The calls counted under `key` (a usage fixture or a token endpoint).
    fn calls_of(&self, key: &str) -> u64 {
        self.state.usage_calls().get(key).copied().unwrap_or(0)
    }

    /// The headers of `fixture`'s last request.
    fn headers_of(&self, fixture: UsageFixture) -> Vec<RecordedHeader> {
        self.state
            .usage_request_headers(fixture)
            .unwrap_or_else(|| panic!("the fixture recorded no {fixture:?} request"))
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
        google_cloud_project: None,
        browser_profile: None,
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
        (
            UsageReply::unauthorized(),
            CollectError::Invalid {
                status: Some(HttpStatusClass::Unauthorized),
            },
        ),
        (
            UsageReply::throttled(120),
            CollectError::Throttled {
                retry_after: Some(Duration::from_secs(120)),
            },
        ),
        (
            UsageReply::drifted(),
            CollectError::unknown_variant("anthropic.oauth_usage"),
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
    assert_ne!(error.code(), CollectError::INVALID.code());
    let text = format!("{error} {error:?}");
    assert!(!text.contains(TOKEN), "no credential in an error");
    assert!(
        !text.contains("Fixture"),
        "no body text in an error: {text}"
    );
    assert_eq!(fixture.calls(), 1, "one call");
}

// ---------------------------------------------------------------------------
// openai_chatgpt.wham_usage and google_code_assist.retrieve_user_quota
// (milestone AL12b)
// ---------------------------------------------------------------------------

/// Invented access tokens of the ChatGPT and Gemini legs, searched for in
/// every error's text.
const CHATGPT_TOKEN: &str = "eyJAL12BMARKER-chatgpt-access-44d0";
const GEMINI_TOKEN: &str = "ya29.AL12BMARKER-gemini-access-55e1";
/// An invented ChatGPT account id.
const CHATGPT_ACCOUNT_ID: &str = "acct-fixture-al12b-0001";

fn chatgpt_account(expires_at_ms: Option<i64>) -> AccountRef {
    AccountRef {
        account_id: "codex:work-c".into(),
        agent: AgentSoftware::Codex,
        account_name: "work-c".into(),
        limit_provider: LimitProvider::OpenAiChatgpt,
        credential_kind: Some(CredentialKindFact::RotatingToken),
        headers: AccountHeaders::new([
            (
                "authorization".to_string(),
                format!("Bearer {CHATGPT_TOKEN}"),
            ),
            (
                "chatgpt-account-id".to_string(),
                CHATGPT_ACCOUNT_ID.to_string(),
            ),
        ]),
        access_expires_at_ms: expires_at_ms,
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    }
}

fn gemini_account(expires_at_ms: Option<i64>, project: Option<&str>) -> AccountRef {
    AccountRef {
        account_id: "gemini:work-g".into(),
        agent: AgentSoftware::Gemini,
        account_name: "work-g".into(),
        limit_provider: LimitProvider::GoogleCodeAssist,
        credential_kind: Some(CredentialKindFact::LongLivedIssuedToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {GEMINI_TOKEN}"),
        )]),
        access_expires_at_ms: expires_at_ms,
        oauth_scopes: None,
        google_cloud_project: project.map(str::to_string),
        browser_profile: None,
    }
}

/// The value of header `name` in a recorded request: `None` when absent,
/// `Some(None)` when present without a kept value.
fn header_value(headers: &[RecordedHeader], name: &str) -> Option<Option<String>> {
    headers
        .iter()
        .find(|header| header.name == name)
        .map(|header| header.value.clone())
}

/// The request carried the fixed `client` headers with their values, the
/// bearer, and no other header that can carry a credential; `extra` names
/// the other account-bound headers expected.
fn assert_sends_only(headers: &[RecordedHeader], client: &[(&str, &str)], extra: &[&str]) {
    for (name, expected) in client {
        assert_eq!(
            header_value(headers, name),
            Some(Some(expected.to_string())),
            "{name}: {headers:?}"
        );
    }
    assert!(
        header_value(headers, "authorization").is_some(),
        "the bearer is presented: {headers:?}"
    );
    let known: Vec<&str> = client
        .iter()
        .map(|(name, _)| *name)
        .chain(extra.iter().copied())
        .chain(["authorization", "host", "accept-encoding", "content-length"])
        .collect();
    let unexpected: Vec<&RecordedHeader> =
        headers.iter().filter(|header| !known.contains(&header.name.as_str())).collect();
    assert!(unexpected.is_empty(), "unexpected headers: {unexpected:?}");
    for credential_bearing in [
        "cookie",
        "x-api-key",
        "x-goog-api-key",
        "proxy-authorization",
    ] {
        assert_eq!(
            header_value(headers, credential_bearing),
            None,
            "{credential_bearing}"
        );
    }
}

/// Against the fixture, the `wham/usage` body's `rate_limit` primary and
/// secondary windows, its additional limit and its credits map to
/// `rolling_5h`, `weekly`, `rolling_5h/codex_other` and `credits`, as
/// `provider_api` observations of this device with `source_detail`
/// `/backend-api/wham/usage`. The request carries the bearer,
/// `ChatGPT-Account-Id` and Codex's fixed headers, nothing else that can
/// carry a credential. `plan_type` lands in the credential facts as the plan
/// tier. A login whose reference names no account id is not supported and
/// makes no call.
#[tokio::test]
async fn e2e_chatgpt_wham_usage_collector_produces_windows() {
    let fixture = Fixture::start().await;
    let collector = ChatgptWhamUsageCollector::with_base_url(&fixture.url);
    let login = chatgpt_account(Some(NOW_MS + 3_600_000));
    assert_eq!(collector.host(&login), "127.0.0.1");
    assert!(collector.supports(&login));

    let collected = collector.collect(&login, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("chatgpt"), 1, "one call per collection");
    assert_eq!(
        collector.calls_per_collection(&login),
        1,
        "one host-cap slot"
    );
    let window = |kind: WindowKind, scope: &str| {
        collected
            .windows
            .iter()
            .find(|window| window.values.window_kind == kind && window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {kind:?}/{scope} window in {:?}", collected.windows))
    };
    // The fixture's Unix-second resets (`chatgpt_usage_body`).
    for (kind, scope, used, reset_ms) in [
        (WindowKind::Rolling5h, "", 23.0, 1_793_000_000_000),
        (WindowKind::Weekly, "", 47.0, 1_793_259_200_000),
        (WindowKind::Rolling5h, "codex_other", 8.0, 1_793_003_600_000),
    ] {
        let window = window(kind, scope);
        assert_eq!(window.values.used_percent, Some(used), "{kind:?}/{scope}");
        assert_eq!(
            window.values.reset_at_ms,
            Some(reset_ms),
            "{kind:?}/{scope}"
        );
    }
    assert_eq!(
        window(WindowKind::Rolling5h, "codex_other").values.label.as_deref(),
        Some("Codex Other")
    );
    let credits = window(WindowKind::Credits, "");
    assert_eq!(credits.values.limit_value, Some(12.5));
    assert_eq!(credits.values.unit.as_deref(), Some("credits"));
    assert_eq!(collected.windows.len(), 4, "{:?}", collected.windows);
    for window in &collected.windows {
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(window.values.account_id, "codex:work-c");
        assert_eq!(window.values.agent, "codex");
        assert_eq!(window.values.limit_provider, LimitProvider::OpenAiChatgpt);
        assert_eq!(window.values.device_id, "dev-al12-collector");
        assert_eq!(window.values.observed_at_ms, NOW_MS);
        assert_eq!(
            window.values.source_detail.as_deref(),
            Some("/backend-api/wham/usage")
        );
    }

    let facts = collected.facts.expect("plan_type lands in the credential facts");
    assert_eq!(facts.plan_tier.as_deref(), Some("pro"));
    assert_eq!(facts.account_id, "codex:work-c");
    assert_eq!(facts.device_id, "dev-al12-collector");
    assert_eq!(facts.source, LimitSource::ProviderApi);
    assert_eq!(facts.signed_in, SignedInState::SignedIn);

    let headers = fixture.headers_of(UsageFixture::Chatgpt);
    assert_eq!(
        header_value(&headers, "chatgpt-account-id"),
        Some(Some(CHATGPT_ACCOUNT_ID.to_string())),
        "ChatGPT-Account-Id is sent"
    );
    assert_sends_only(
        &headers,
        CHATGPT_WHAM_USAGE_CLIENT_HEADERS,
        &["chatgpt-account-id"],
    );

    // No account id, no call: the backend would pick a workspace by itself.
    let mut without_id = chatgpt_account(Some(NOW_MS + 3_600_000));
    without_id.headers = AccountHeaders::new([(
        "authorization".to_string(),
        format!("Bearer {CHATGPT_TOKEN}"),
    )]);
    assert!(!collector.supports(&without_id));
    assert_eq!(
        collector.collect(&without_id, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    // Neither is an API key (`openai-api`).
    let key = AccountRef {
        limit_provider: LimitProvider::OpenAiApi,
        ..chatgpt_account(None)
    };
    assert!(!collector.supports(&key));
    assert_eq!(fixture.calls_of("chatgpt"), 1, "no further call");
    assert_eq!(fixture.calls_of(OPENAI_OAUTH_TOKEN_CALLS), 0);
}

/// AL27: the `wham/usage` collector reads the account's banked resets from
/// the same one answer (no other call: the fixture counts one) as the
/// banked-reset row, beside the limits, and **never sends Codex's Luna
/// Reserve opt-in** (`x-openai-codex-luna-reserve`), not even when the
/// credential's own headers carry it. A reshaped `rate_limit_reset_credits`
/// drifts alone: the collection succeeds with the limits and names the
/// member's drift for the breakage report.
#[tokio::test]
async fn e2e_al27_chatgpt_wham_usage_collector_reads_banked_resets_and_never_sends_the_reserve_header()
 {
    use ah_account_limits::api_collectors::CODEX_LUNA_RESERVE_HEADER;
    use ah_account_limits::{RESET_CREDITS_SCOPE, RESET_CREDITS_UNIT};
    use ah_cred_test_server::usage::chatgpt_usage_body_with_reset_credits;

    let fixture = Fixture::start().await;
    let collector = ChatgptWhamUsageCollector::with_base_url(&fixture.url);
    let login = chatgpt_account(Some(NOW_MS + 3_600_000));
    fixture.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Chatgpt,
        UsageReply::json(chatgpt_usage_body_with_reset_credits(
            serde_json::json!({"available_count": 3}),
        )),
    ));
    let collected = collector.collect(&login, &ctx()).await.expect("a 200 collects");
    assert_eq!(
        fixture.calls_of("chatgpt"),
        1,
        "the count rides the one usage call"
    );
    assert_eq!(collected.windows.len(), 5, "{:?}", collected.windows);
    let banked = collected
        .windows
        .iter()
        .find(|window| {
            window.values.window_kind == WindowKind::Credits
                && window.values.scope == RESET_CREDITS_SCOPE
        })
        .expect("the banked-reset row");
    assert_eq!(banked.values.limit_value, Some(3.0));
    assert_eq!(banked.values.unit.as_deref(), Some(RESET_CREDITS_UNIT));
    assert_eq!(banked.values.status, WindowStatus::Ok);
    assert_eq!(banked.values.source, LimitSource::ProviderApi);
    assert!(collected.member_drifts.is_empty());
    let headers = fixture.headers_of(UsageFixture::Chatgpt);
    assert_eq!(
        header_value(&headers, CODEX_LUNA_RESERVE_HEADER),
        None,
        "the passive reader never opts in to Luna Reserve: {headers:?}"
    );
    assert_sends_only(
        &headers,
        CHATGPT_WHAM_USAGE_CLIENT_HEADERS,
        &["chatgpt-account-id"],
    );

    // Even a credential whose headers carry the opt-in does not send it.
    let mut carrying = chatgpt_account(Some(NOW_MS + 3_600_000));
    carrying.headers = AccountHeaders::new([
        (
            "authorization".to_string(),
            format!("Bearer {CHATGPT_TOKEN}"),
        ),
        (
            "chatgpt-account-id".to_string(),
            CHATGPT_ACCOUNT_ID.to_string(),
        ),
        ("X-OpenAI-Codex-Luna-Reserve".to_string(), "1".to_string()),
    ]);
    collector.collect(&carrying, &ctx()).await.expect("a 200 collects");
    let headers = fixture.headers_of(UsageFixture::Chatgpt);
    assert_eq!(
        header_value(&headers, CODEX_LUNA_RESERVE_HEADER),
        None,
        "{headers:?}"
    );
    // Negative control: the other account-bound header still goes out.
    assert_eq!(
        header_value(&headers, "chatgpt-account-id"),
        Some(Some(CHATGPT_ACCOUNT_ID.to_string()))
    );

    // A reshaped member drifts alone.
    fixture.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Chatgpt,
        UsageReply::json(chatgpt_usage_body_with_reset_credits(
            serde_json::json!({"available_count": "three"}),
        )),
    ));
    let collected = collector.collect(&login, &ctx()).await.expect("the limits still collect");
    assert_eq!(collected.windows.len(), 4, "the limits, no banked row");
    assert!(
        collected
            .windows
            .iter()
            .all(|window| window.values.scope != RESET_CREDITS_SCOPE)
    );
    assert_eq!(collected.member_drifts.len(), 1);
    match &collected.member_drifts[0] {
        CollectError::Drift { surface, detail } => {
            assert_eq!(*surface, "openai_chatgpt.wham_usage");
            assert_eq!(detail.variant, "v1");
            assert_eq!(
                detail.changed_fields[0].path().as_string(),
                "rate_limit_reset_credits.available_count"
            );
        }
        other => panic!("a drift, not {other:?}"),
    }
    assert!(!format!("{:?}", collected.member_drifts).contains("three"));
}

/// Against the fixture, `loadCodeAssist` resolves the project and the tier,
/// then one `retrieveUserQuota` POST names that project; each bucket
/// becomes an `other` window scoped `<modelId>/<tokenType>` with
/// `used_percent = (1 - remainingFraction) * 100` and `reset_at = resetTime`,
/// and `currentTier.id` (or `paidTier.id`) is the plan tier. The requests
/// carry the bearer and Gemini CLI's fixed headers only. A configured project
/// is named in `loadCodeAssist` and used when the service names none.
/// Negative control: the retired cookie `GET` of the quota path is never
/// issued (the fixture counts it).
#[tokio::test]
async fn e2e_gemini_retrieve_user_quota_collector_produces_bucket_windows() {
    let fixture = Fixture::start().await;
    let collector = GoogleCodeAssistQuotaCollector::with_base_url(&fixture.url);
    let login = gemini_account(Some(NOW_MS + 3_600_000), None);
    assert_eq!(collector.host(&login), "127.0.0.1");
    assert!(collector.supports(&login));

    let collected = collector.collect(&login, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("gemini_load_code_assist"), 1);
    assert_eq!(fixture.calls_of("gemini"), 1, "one quota call");
    // The per-host cap takes as many slots as the collector declares: the
    // declaration is the number of requests a collection really sends.
    let requests: u64 = fixture.state.usage_calls().values().sum();
    assert_eq!(
        Ok(requests),
        u64::try_from(collector.calls_per_collection(&login)),
        "calls_per_collection matches the requests sent"
    );
    assert_eq!(
        fixture.calls_of(GEMINI_QUOTA_GET_CALLS),
        0,
        "the retired GET of the quota path is never issued"
    );
    assert_eq!(
        fixture.state.usage_request_body(UsageFixture::GeminiLoadCodeAssist),
        Some(
            serde_json::json!({"metadata": {"ideType": "IDE_UNSPECIFIED",
            "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"}})
        ),
        "loadCodeAssist as Gemini CLI sends it without a configured project"
    );
    assert_eq!(
        fixture.state.usage_request_body(UsageFixture::Gemini),
        Some(serde_json::json!({"project": "fixture-project-al8"})),
        "retrieveUserQuota names the project loadCodeAssist returned"
    );

    // 2026-10-23T00:00:00Z, the fixture buckets' resetTime.
    let reset_ms = 1_792_713_600_000;
    assert_eq!(collected.windows.len(), 2, "{:?}", collected.windows);
    for (scope, remaining_fraction) in [
        ("gemini-2.5-pro/REQUESTS", 0.8),
        ("gemini-2.5-flash/REQUESTS", 0.35),
    ] {
        let window = collected
            .windows
            .iter()
            .find(|window| window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {scope} window in {:?}", collected.windows));
        assert_eq!(window.values.window_kind, WindowKind::Other);
        let used = window.values.used_percent.expect("a used percentage");
        let expected = (1.0 - remaining_fraction) * 100.0;
        assert!(
            (used - expected).abs() < 1e-9,
            "{scope}: {used} vs {expected}"
        );
        assert_eq!(window.values.reset_at_ms, Some(reset_ms), "{scope}");
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(
            window.values.limit_provider,
            LimitProvider::GoogleCodeAssist
        );
        assert_eq!(window.values.account_id, "gemini:work-g");
        assert_eq!(
            window.values.source_detail.as_deref(),
            Some("/v1internal:retrieveUserQuota")
        );
    }
    let facts = collected.facts.expect("the tier lands in the credential facts");
    assert_eq!(facts.plan_tier.as_deref(), Some("standard-tier"));
    for fixture_of in [UsageFixture::GeminiLoadCodeAssist, UsageFixture::Gemini] {
        assert_sends_only(
            &fixture.headers_of(fixture_of),
            CODE_ASSIST_CLIENT_HEADERS,
            &[],
        );
    }

    // A paid tier wins over the current one (Gemini CLI's `setupUser`), and
    // a configured project is named in loadCodeAssist and used when the
    // service names none.
    let mut setup = ah_cred_test_server::usage::gemini_load_code_assist_body();
    setup["paidTier"] = serde_json::json!({"id": "g1-pro-tier", "name": "Fixture Pro"});
    setup["cloudaicompanionProject"] = serde_json::Value::Null;
    fixture.state.set_usage_script(
        UsageScript::default().with(UsageFixture::GeminiLoadCodeAssist, UsageReply::json(setup)),
    );
    let configured = gemini_account(Some(NOW_MS + 3_600_000), Some("fixture-project-own"));
    let collected = collector.collect(&configured, &ctx()).await.expect("a 200 collects");
    assert_eq!(
        collected.facts.and_then(|facts| facts.plan_tier).as_deref(),
        Some("g1-pro-tier")
    );
    assert_eq!(
        fixture.state.usage_request_body(UsageFixture::GeminiLoadCodeAssist),
        Some(
            serde_json::json!({"cloudaicompanionProject": "fixture-project-own",
            "metadata": {"ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED",
                "pluginType": "GEMINI", "duetProject": "fixture-project-own"}})
        )
    );
    assert_eq!(
        fixture.state.usage_request_body(UsageFixture::Gemini),
        Some(serde_json::json!({"project": "fixture-project-own"}))
    );

    // Neither the service nor the login names a project: Gemini CLI refuses
    // to start; the collector makes no quota call.
    let no_project = gemini_account(Some(NOW_MS + 3_600_000), None);
    assert_eq!(
        collector.collect(&no_project, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    // Not onboarded: Gemini CLI would onboard the account; a collector never
    // does, and makes no quota call.
    fixture.state.set_usage_script(UsageScript::default().with(
        UsageFixture::GeminiLoadCodeAssist,
        UsageReply::json(serde_json::json!({"allowedTiers": [{"id": "free-tier"}]})),
    ));
    assert_eq!(
        collector.collect(&login, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    assert_eq!(fixture.calls_of("gemini_load_code_assist"), 1);
    assert_eq!(
        fixture.calls_of("gemini"),
        0,
        "no quota call without a setup"
    );
    // A Gemini API key and Antigravity are not this collector's.
    let key = AccountRef {
        limit_provider: LimitProvider::GoogleApi,
        ..gemini_account(None, None)
    };
    let agy = AccountRef {
        agent: AgentSoftware::AntiGravity,
        ..gemini_account(None, None)
    };
    assert!(!collector.supports(&key));
    assert!(!collector.supports(&agy));
    assert_eq!(fixture.calls_of(GEMINI_QUOTA_GET_CALLS), 0);
    assert_eq!(fixture.calls_of(GOOGLE_OAUTH_TOKEN_CALLS), 0);
}

/// One scripted failure of the ChatGPT and Gemini legs and the error it must
/// map to.
fn scripted_failures(surface: &'static str) -> Vec<(UsageReply, CollectError)> {
    vec![
        (
            UsageReply::unauthorized(),
            CollectError::Invalid {
                status: Some(HttpStatusClass::Unauthorized),
            },
        ),
        (UsageReply::forbidden(), CollectError::NoUsageScope),
        (
            UsageReply::throttled(120),
            CollectError::Throttled {
                retry_after: Some(Duration::from_secs(120)),
            },
        ),
        (
            UsageReply::drifted(),
            CollectError::unknown_variant(surface),
        ),
    ]
}

/// No error carries the credential or body text.
fn assert_no_leak(error: &CollectError) {
    let text = format!("{error} {error:?}");
    for secret in [CHATGPT_TOKEN, GEMINI_TOKEN, CHATGPT_ACCOUNT_ID] {
        assert!(!text.contains(secret), "no credential in an error: {text}");
    }
    assert!(
        !text.contains("Fixture") && !text.contains("usage_v2"),
        "no body text in an error: {text}"
    );
}

/// The ChatGPT and Gemini legs of the mapping test: the scripted 401, 403,
/// 429 with `Retry-After` and drifted bodies map to `Invalid`,
/// `NoUsageScope`, `Throttled` and `Drift` (for Gemini both at
/// `loadCodeAssist`, which then makes no quota call, and at
/// `retrieveUserQuota`), one call each; no error carries body text or the
/// credential. An expired access token makes no call at all.
#[tokio::test]
async fn test_api_collectors_map_401_429_and_drift_chatgpt_and_gemini() {
    let fixture = Fixture::start().await;
    let chatgpt = ChatgptWhamUsageCollector::with_base_url(&fixture.url);
    let gemini = GoogleCodeAssistQuotaCollector::with_base_url(&fixture.url);
    let chatgpt_login = chatgpt_account(Some(NOW_MS + 3_600_000));
    let gemini_login = gemini_account(Some(NOW_MS + 3_600_000), None);

    for (reply, expected) in scripted_failures("openai_chatgpt.wham_usage") {
        fixture
            .state
            .set_usage_script(UsageScript::default().with(UsageFixture::Chatgpt, reply));
        let error = chatgpt.collect(&chatgpt_login, &ctx()).await.expect_err("scripted");
        assert_eq!(error, expected);
        assert_no_leak(&error);
        assert_eq!(fixture.calls_of("chatgpt"), 1, "one call per collection");
    }

    let surface = "google_code_assist.retrieve_user_quota";
    // The quota RPC fails after a good loadCodeAssist.
    for (reply, expected) in scripted_failures(surface) {
        fixture
            .state
            .set_usage_script(UsageScript::default().with(UsageFixture::Gemini, reply));
        let error = gemini.collect(&gemini_login, &ctx()).await.expect_err("scripted");
        assert_eq!(error, expected);
        assert_no_leak(&error);
        assert_eq!(fixture.calls_of("gemini_load_code_assist"), 1);
        assert_eq!(fixture.calls_of("gemini"), 1, "one quota call");
    }
    // loadCodeAssist itself fails: the same mapping, and no quota call.
    for (reply, expected) in scripted_failures(surface) {
        fixture.state.set_usage_script(
            UsageScript::default().with(UsageFixture::GeminiLoadCodeAssist, reply),
        );
        let error = gemini.collect(&gemini_login, &ctx()).await.expect_err("scripted");
        assert_eq!(error, expected);
        assert_no_leak(&error);
        assert_eq!(fixture.calls_of("gemini_load_code_assist"), 1);
        assert_eq!(fixture.calls_of("gemini"), 0, "no quota call");
    }

    // An expired access token: no call to any endpoint.
    fixture.state.set_usage_script(UsageScript::default());
    assert_eq!(
        chatgpt.collect(&chatgpt_account(Some(NOW_MS - 1)), &ctx()).await,
        Err(CollectError::CredentialExpiredAwaitingAgentRefresh)
    );
    assert_eq!(
        gemini.collect(&gemini_account(Some(NOW_MS - 1), None), &ctx()).await,
        Err(CollectError::CredentialExpiredAwaitingAgentRefresh)
    );
    assert!(
        fixture.state.usage_calls().is_empty(),
        "no call at all: {:?}",
        fixture.state.usage_calls()
    );
}

/// Milestone AL13: a header-less reference (an account the registry reads
/// only through its Agent Harbor browser profile) is refused by every
/// provider API collector, which then sends nothing: no call reaches the
/// fixture, so no request with an empty or missing bearer is ever made. The
/// same references with their headers are served (the positive control).
#[tokio::test]
async fn test_api_collectors_refuse_a_header_less_browser_profile_reference() {
    let fixture = Fixture::start().await;
    let collectors: Vec<(Box<dyn AccountLimitCollector>, AccountRef)> = vec![
        (
            Box::new(AnthropicOauthUsageCollector::with_base_url(&fixture.url)),
            account(CredentialKindFact::RotatingToken, None),
        ),
        (
            Box::new(ChatgptWhamUsageCollector::with_base_url(&fixture.url)),
            chatgpt_account(None),
        ),
        (
            Box::new(GoogleCodeAssistQuotaCollector::with_base_url(&fixture.url)),
            gemini_account(None, Some("invented-project-al13")),
        ),
        (
            Box::new(GithubCopilotUserCollector::with_base_url(&fixture.url)),
            copilot_account(None),
        ),
        (
            Box::new(OpenRouterKeyCollector::with_base_url(&fixture.url)),
            openrouter_account(),
        ),
    ];
    for (collector, with_headers) in &collectors {
        assert!(collector.supports(with_headers), "{}", collector.id());
        let mut header_less = with_headers.clone();
        header_less.headers = AccountHeaders::default();
        header_less.browser_profile = Some("work-a-profile".to_string());
        assert!(!collector.supports(&header_less), "{}", collector.id());
        assert_eq!(
            collector.collect(&header_less, &ctx()).await,
            Err(CollectError::Unsupported),
            "{}",
            collector.id()
        );
    }
    assert!(
        fixture.state.usage_calls().is_empty(),
        "no call at all: {:?}",
        fixture.state.usage_calls()
    );
}

// ---------------------------------------------------------------------------
// github_copilot.copilot_internal_user and openrouter.key (milestone AL14)
// ---------------------------------------------------------------------------

/// Invented credentials of the Copilot and OpenRouter legs, searched for in
/// every error's text.
const COPILOT_TOKEN: &str = "gho_AL14MARKER-copilot-github-token-6a2f";
const OPENROUTER_KEY: &str = "sk-or-v1-AL14MARKER-openrouter-key-8b3c";

fn copilot_account(expires_at_ms: Option<i64>) -> AccountRef {
    AccountRef {
        account_id: "copilot:work-p".into(),
        agent: AgentSoftware::Copilot,
        account_name: "work-p".into(),
        limit_provider: LimitProvider::GithubCopilot,
        credential_kind: Some(CredentialKindFact::LongLivedIssuedToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {COPILOT_TOKEN}"),
        )]),
        access_expires_at_ms: expires_at_ms,
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    }
}

fn openrouter_account() -> AccountRef {
    AccountRef {
        account_id: "opencode:work-r".into(),
        agent: AgentSoftware::Opencode,
        account_name: "work-r".into(),
        limit_provider: LimitProvider::OpenRouter,
        credential_kind: Some(CredentialKindFact::StaticKey),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {OPENROUTER_KEY}"),
        )]),
        access_expires_at_ms: None,
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    }
}

/// Milestone AL14: against the fixture, the `premium_interactions`, `chat`
/// and `completions` snapshots map to `monthly` windows scoped by feature,
/// resetting at `quota_reset_date` 00:00 UTC; the limited one has
/// `used_percent = 100 - percent_remaining`, its entitlement as the limit and
/// the used amount, the unlimited ones are `ok` with no used share.
/// `copilot_plan` lands in the credential facts. The request carries the
/// stored GitHub token as the bearer and the fixed headers only, and the
/// token is never exchanged for a Copilot token. Another provider's account
/// is not supported.
#[tokio::test]
async fn e2e_copilot_internal_user_collector_produces_monthly_windows() {
    use ah_account_limits::api_collectors::GITHUB_COPILOT_USER_CLIENT_HEADERS;
    use ah_cred_test_server::usage::{GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS};

    let fixture = Fixture::start().await;
    let collector = GithubCopilotUserCollector::with_base_url(&fixture.url);
    let login = copilot_account(None);
    assert_eq!(collector.host(&login), "127.0.0.1");
    assert!(collector.supports(&login));
    assert_eq!(collector.calls_per_collection(&login), 1);

    let collected = collector.collect(&login, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("copilot"), 1, "one call per collection");
    // 2026-11-01T00:00:00Z, the fixture's quota_reset_date at midnight UTC.
    let reset_ms = 1_793_491_200_000;
    assert_eq!(collected.windows.len(), 3, "{:?}", collected.windows);
    let window = |scope: &str| {
        collected
            .windows
            .iter()
            .find(|window| window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {scope} window in {:?}", collected.windows))
    };
    let premium = window("premium_interactions");
    assert_eq!(premium.values.used_percent, Some(28.0), "100 - 72");
    assert_eq!(premium.values.limit_value, Some(300.0));
    assert_eq!(premium.values.used, Some(84.0), "300 - 216");
    assert_eq!(premium.values.unit.as_deref(), Some("requests"));
    assert_eq!(premium.values.status, WindowStatus::Ok);
    for scope in ["chat", "completions"] {
        let unlimited = window(scope);
        assert_eq!(unlimited.values.status, WindowStatus::Ok, "{scope}");
        assert_eq!(unlimited.values.used_percent, None, "{scope}");
        assert_eq!(unlimited.values.limit_value, None, "{scope}");
        assert_eq!(unlimited.values.label.as_deref(), Some("unlimited"));
    }
    for window in &collected.windows {
        assert_eq!(window.values.window_kind, WindowKind::Monthly);
        assert_eq!(window.values.reset_at_ms, Some(reset_ms));
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(window.values.limit_provider, LimitProvider::GithubCopilot);
        assert_eq!(window.values.account_id, "copilot:work-p");
        assert_eq!(window.values.device_id, "dev-al12-collector");
        assert_eq!(
            window.values.source_detail.as_deref(),
            Some("/copilot_internal/user")
        );
    }
    let facts = collected.facts.expect("copilot_plan lands in the credential facts");
    assert_eq!(facts.plan_tier.as_deref(), Some("individual"));
    assert_eq!(facts.source, LimitSource::ProviderApi);

    assert_sends_only(
        &fixture.headers_of(UsageFixture::Copilot),
        GITHUB_COPILOT_USER_CLIENT_HEADERS,
        &[],
    );
    for key in [GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS] {
        assert_eq!(fixture.calls_of(key), 0, "no call under {key}");
    }

    // Not a Copilot account, or no bearer: no call.
    let other = AccountRef {
        limit_provider: LimitProvider::Unknown,
        ..copilot_account(None)
    };
    assert!(!collector.supports(&other));
    assert_eq!(
        collector.collect(&other, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    assert_eq!(fixture.calls_of("copilot"), 1, "no further call");
}

/// Milestone AL14: against the fixture, `/api/v1/key` yields a `credits`
/// window (the key's monthly limit: 15 of 20 credits left, resetting on the
/// first of next month), `daily`, `weekly` and `monthly` spend windows
/// resetting at the next UTC day, Monday and month, and `daily/free_requests`
/// from `free_model_daily_requests.{used, limit, remaining}`. The request
/// carries the key as the bearer and the fixed headers only.
#[tokio::test]
async fn e2e_openrouter_key_collector_produces_credit_and_usage_windows() {
    use ah_account_limits::api_collectors::OPENROUTER_KEY_CLIENT_HEADERS;

    let fixture = Fixture::start().await;
    let collector = OpenRouterKeyCollector::with_base_url(&fixture.url);
    let key = openrouter_account();
    assert!(collector.supports(&key));
    // 2027-01-15T08:00:00Z (`NOW_MS`), a Friday.
    let collected = collector.collect(&key, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("openrouter"), 1, "one call per collection");
    assert_eq!(collected.windows.len(), 5, "{:?}", collected.windows);
    let window = |kind: WindowKind, scope: &str| {
        collected
            .windows
            .iter()
            .find(|window| window.values.window_kind == kind && window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {kind:?}/{scope} window in {:?}", collected.windows))
    };
    const DAY: i64 = 86_400_000;
    // 2027-01-16, 2027-01-18 (a Monday) and 2027-02-01, each 00:00 UTC.
    let next_day = NOW_MS.div_euclid(DAY) * DAY + DAY;
    let next_monday = 1_800_230_400_000;
    let next_month = 1_801_440_000_000;

    let credits = window(WindowKind::Credits, "");
    assert_eq!(
        credits.values.limit_value,
        Some(15.0),
        "the remaining limit"
    );
    assert_eq!(credits.values.used, Some(5.0));
    assert_eq!(credits.values.used_percent, Some(25.0));
    assert_eq!(credits.values.unit.as_deref(), Some("credits"));
    assert_eq!(credits.values.label.as_deref(), Some("limit_monthly"));
    assert_eq!(credits.values.reset_at_ms, Some(next_month));
    for (kind, spent, reset) in [
        (WindowKind::Daily, 1.5, next_day),
        (WindowKind::Weekly, 4.0, next_monday),
        (WindowKind::Monthly, 5.0, next_month),
    ] {
        let usage = window(kind, "");
        assert_eq!(usage.values.used, Some(spent), "{kind:?}");
        assert_eq!(usage.values.used_percent, None, "{kind:?}");
        assert_eq!(usage.values.reset_at_ms, Some(reset), "{kind:?}");
        assert_eq!(usage.values.unit.as_deref(), Some("credits"), "{kind:?}");
    }
    let free = window(WindowKind::Daily, "free_requests");
    assert_eq!(free.values.used, Some(12.0));
    assert_eq!(free.values.limit_value, Some(1000.0));
    let used = free.values.used_percent.expect("a used share");
    assert!((used - 1.2).abs() < 1e-9, "12 of 1000: {used}");
    assert_eq!(free.values.reset_at_ms, Some(next_day));
    for window in &collected.windows {
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(window.values.limit_provider, LimitProvider::OpenRouter);
        assert_eq!(window.values.account_id, "opencode:work-r");
        assert_eq!(window.values.source_detail.as_deref(), Some("/api/v1/key"));
    }
    // `is_free_tier` is no plan.
    assert!(collected.facts.is_none());
    assert_sends_only(
        &fixture.headers_of(UsageFixture::OpenRouter),
        OPENROUTER_KEY_CLIENT_HEADERS,
        &[],
    );

    let other = AccountRef {
        limit_provider: LimitProvider::OpenAiApi,
        ..openrouter_account()
    };
    assert!(!collector.supports(&other));
    assert_eq!(fixture.calls_of("openrouter"), 1, "no further call");
}

/// No error of the AL14 legs carries the credential or body text.
fn assert_no_al14_leak(error: &CollectError) {
    let text = format!("{error} {error:?}");
    for secret in [COPILOT_TOKEN, OPENROUTER_KEY] {
        assert!(!text.contains(secret), "no credential in an error: {text}");
    }
    assert!(
        !text.contains("Fixture") && !text.contains("usage_v2"),
        "no body text in an error: {text}"
    );
}

/// Milestone AL14, the Copilot and OpenRouter legs of the mapping test: the
/// scripted 401, 403, 429 with `Retry-After` and drifted bodies map to
/// `Invalid`, `NoUsageScope`, `Throttled` and `Drift`, one call each, and a
/// 503 with `Retry-After` is `Throttled` too; no error carries body text or
/// the credential. An expired Copilot token makes no call, and no collection
/// calls the Copilot token exchange or GitHub's token endpoint.
#[tokio::test]
async fn test_api_collectors_map_401_429_and_drift_copilot_and_openrouter() {
    use ah_cred_test_server::usage::{GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS};

    let fixture = Fixture::start().await;
    let copilot = GithubCopilotUserCollector::with_base_url(&fixture.url);
    let openrouter = OpenRouterKeyCollector::with_base_url(&fixture.url);
    let legs: [(
        &dyn AccountLimitCollector,
        AccountRef,
        UsageFixture,
        &'static str,
    ); 2] = [
        (
            &copilot,
            copilot_account(Some(NOW_MS + 3_600_000)),
            UsageFixture::Copilot,
            "github_copilot.copilot_internal_user",
        ),
        (
            &openrouter,
            openrouter_account(),
            UsageFixture::OpenRouter,
            "openrouter.key",
        ),
    ];
    for (collector, account, endpoint, surface) in &legs {
        let mut failures = scripted_failures(surface);
        failures.push((
            UsageReply {
                status: 503,
                ..UsageReply::throttled(30)
            },
            CollectError::Throttled {
                retry_after: Some(Duration::from_secs(30)),
            },
        ));
        for (reply, expected) in failures {
            fixture.state.set_usage_script(UsageScript::default().with(*endpoint, reply));
            let error = collector.collect(account, &ctx()).await.expect_err("scripted");
            assert_eq!(error, expected, "{surface}");
            assert_no_al14_leak(&error);
            assert_eq!(
                fixture.calls_of(endpoint.as_str()),
                1,
                "{surface}: one call per collection"
            );
        }
    }

    // An expired GitHub token: no call at all; the collector never mints a
    // Copilot token or refreshes the GitHub one.
    fixture.state.set_usage_script(UsageScript::default());
    assert_eq!(
        copilot.collect(&copilot_account(Some(NOW_MS - 1)), &ctx()).await,
        Err(CollectError::CredentialExpiredAwaitingAgentRefresh)
    );
    assert!(
        fixture.state.usage_calls().is_empty(),
        "no call at all: {:?}",
        fixture.state.usage_calls()
    );
    for key in [GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS] {
        assert_eq!(fixture.calls_of(key), 0, "no call under {key}");
    }
}

/// One HTTP/1.1 exchange on a loopback listener: it reads the request head,
/// answers `response` and returns the head it read. Each server below serves
/// one request; a second would wait forever, so the test bounds the wait.
async fn one_shot_server(response: String) -> (String, tokio::task::JoinHandle<Option<String>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .await
            .expect("bind a loopback listener");
    let url = format!("http://{}", listener.local_addr().expect("its address"));
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.ok()?;
        let mut head = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).await.ok()?;
            if read == 0 {
                break;
            }
            head.extend_from_slice(&buffer[..read]);
        }
        stream.write_all(response.as_bytes()).await.ok()?;
        stream.shutdown().await.ok()?;
        Some(String::from_utf8_lossy(&head).into_owned())
    });
    (url, task)
}

/// AL14 review: a redirect from the provider's origin is never followed, so
/// the GitHub token and the OpenRouter key are presented to that origin
/// alone. Each collector's origin answers `302` to a second loopback
/// listener; the collection is `Drift` (a 3xx is not a usage answer), the
/// second listener never receives a request, and the error carries neither
/// credential.
#[tokio::test]
async fn test_copilot_and_openrouter_collectors_follow_no_redirect() {
    for which in ["copilot", "openrouter"] {
        let (elsewhere, elsewhere_task) = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".to_string(),
        )
        .await;
        let (origin, origin_task) = one_shot_server(format!(
            "HTTP/1.1 302 Found\r\nlocation: {elsewhere}/collect\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n"
        ))
        .await;
        let (collected, secret) = if which == "copilot" {
            let collector = GithubCopilotUserCollector::with_base_url(&origin);
            (
                collector.collect(&copilot_account(None), &ctx()).await,
                COPILOT_TOKEN,
            )
        } else {
            let collector = OpenRouterKeyCollector::with_base_url(&origin);
            (
                collector.collect(&openrouter_account(), &ctx()).await,
                OPENROUTER_KEY,
            )
        };
        let error = collected.expect_err("a redirect is not a usage answer");
        assert!(
            matches!(error, CollectError::Drift { .. }),
            "{which}: {error:?}"
        );
        assert_no_al14_leak(&error);
        let head = origin_task
            .await
            .expect("the origin task")
            .expect("the origin served the request");
        assert!(
            head.contains(&format!("Bearer {secret}")),
            "{which}: the origin itself got the credential"
        );
        let followed = tokio::time::timeout(Duration::from_millis(500), elsewhere_task).await;
        assert!(
            followed.is_err(),
            "{which}: the redirect target was contacted: {followed:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// deepseek.balance, moonshot.balance and zai.quota_limit (milestone AL20)
// ---------------------------------------------------------------------------

/// Invented keys of the AL20 legs, searched for in every error's text.
const DEEPSEEK_KEY: &str = "sk-AL20MARKER-deepseek-key-1f7a";
const MOONSHOT_KEY: &str = "sk-AL20MARKER-moonshot-key-2e8b";
const ZAI_KEY: &str = "AL20MARKER-zai-coding-plan-key-3d9c.f1";

/// An OpenCode account holding a static key of `provider` (`auth.json`
/// `deepseek`, `moonshotai` or `zai-coding-plan`), as `account_ref_for`
/// presents it.
fn keyed_account(name: &str, provider: LimitProvider, key: &str) -> AccountRef {
    AccountRef {
        account_id: format!("opencode:{name}"),
        agent: AgentSoftware::Opencode,
        account_name: name.into(),
        limit_provider: provider,
        credential_kind: Some(CredentialKindFact::StaticKey),
        headers: AccountHeaders::new([("authorization".to_string(), format!("Bearer {key}"))]),
        access_expires_at_ms: None,
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    }
}

fn deepseek_account() -> AccountRef {
    keyed_account("work-d", LimitProvider::DeepSeek, DEEPSEEK_KEY)
}

fn moonshot_account() -> AccountRef {
    keyed_account("work-k", LimitProvider::Moonshot, MOONSHOT_KEY)
}

fn zai_account() -> AccountRef {
    keyed_account("work-z", LimitProvider::Zai, ZAI_KEY)
}

/// No AL20 collection reached an inference endpoint of the fixture, nor any
/// token endpoint: a collector reads balances and quotas only and never
/// spends model quota (AL-AREQ11).
fn assert_no_quota_spent(fixture: &Fixture) {
    assert!(
        fixture.state.inference_calls().values().all(|calls| *calls == 0),
        "no inference call: {:?}",
        fixture.state.inference_calls()
    );
    for key in [
        ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS,
        OPENAI_OAUTH_TOKEN_CALLS,
        GOOGLE_OAUTH_TOKEN_CALLS,
    ] {
        assert_eq!(fixture.calls_of(key), 0, "no call under {key}");
    }
}

/// Milestone AL20: against the fixture, DeepSeek's `/user/balance` yields
/// one `credits` window per currency, each in its own unit (`cny` and
/// `usd`, scoped by currency) with `total_balance` as the balance, and the
/// Kimi platform's `/v1/users/me/balance` yields one account-wide `credits`
/// window of `available_balance` in `usd`. Both are `ok` while funded; an
/// exhausted balance (`is_available: false`, or at or below 0) is
/// `limited`, since the provider then refuses inference. Each request
/// carries the key as the bearer and the fixed headers only, one call per
/// collection, and nothing else is called.
#[tokio::test]
async fn e2e_deepseek_and_kimi_balance_collectors_produce_credit_windows() {
    use ah_account_limits::api_collectors::{
        DEEPSEEK_BALANCE_CLIENT_HEADERS, MOONSHOT_BALANCE_CLIENT_HEADERS,
    };
    use ah_account_limits::{DeepSeekBalanceCollector, MoonshotBalanceCollector};

    let fixture = Fixture::start().await;
    let deepseek = DeepSeekBalanceCollector::with_base_url(&fixture.url);
    let moonshot = MoonshotBalanceCollector::with_base_url(&fixture.url);
    let (deepseek_key, moonshot_key) = (deepseek_account(), moonshot_account());
    assert!(deepseek.supports(&deepseek_key) && !deepseek.supports(&moonshot_key));
    assert!(moonshot.supports(&moonshot_key) && !moonshot.supports(&deepseek_key));
    assert_eq!(deepseek.host(&deepseek_key), "127.0.0.1");
    assert_eq!(deepseek.calls_per_collection(&deepseek_key), 1);
    assert_eq!(moonshot.calls_per_collection(&moonshot_key), 1);
    assert_eq!(deepseek.id().as_str(), "deepseek.balance");
    assert_eq!(moonshot.id().as_str(), "moonshot.balance");

    // DeepSeek: a CNY and a USD balance.
    let collected = deepseek.collect(&deepseek_key, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("deepseek"), 1, "one call per collection");
    assert_eq!(collected.windows.len(), 2, "{:?}", collected.windows);
    for (currency, balance) in [("cny", 110.0), ("usd", 4.5)] {
        let window = collected
            .windows
            .iter()
            .find(|window| window.values.scope == currency)
            .unwrap_or_else(|| panic!("a {currency} window in {:?}", collected.windows));
        let values = &window.values;
        assert_eq!(values.window_kind, WindowKind::Credits, "{currency}");
        assert_eq!(values.unit.as_deref(), Some(currency), "the stated unit");
        assert_eq!(values.limit_value, Some(balance), "{currency}: the balance");
        assert_eq!(values.label.as_deref(), Some("total_balance"));
        assert_eq!(values.status, WindowStatus::Ok, "{currency}");
        assert_eq!(
            values.used_percent, None,
            "{currency}: a balance has no share"
        );
        assert_eq!(values.reset_at_ms, None, "{currency}: nor a reset");
        assert_eq!(values.source, LimitSource::ProviderApi);
        assert_eq!(values.limit_provider, LimitProvider::DeepSeek);
        assert_eq!(values.account_id, "opencode:work-d");
        assert_eq!(values.device_id, "dev-al12-collector");
        assert_eq!(values.source_detail.as_deref(), Some("/user/balance"));
    }
    assert!(collected.facts.is_none(), "a balance names no plan");
    assert_eq!(collected.variant, Some("v1"));
    assert_sends_only(
        &fixture.headers_of(UsageFixture::DeepSeek),
        DEEPSEEK_BALANCE_CLIENT_HEADERS,
        &[],
    );

    // Kimi: one USD balance.
    let collected = moonshot.collect(&moonshot_key, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("moonshot"), 1, "one call per collection");
    assert_eq!(collected.windows.len(), 1, "{:?}", collected.windows);
    let values = &collected.windows[0].values;
    assert_eq!(values.window_kind, WindowKind::Credits);
    assert_eq!(values.scope, "");
    assert_eq!(values.unit.as_deref(), Some("usd"), "the stated unit");
    assert_eq!(values.limit_value, Some(49.58894), "available_balance");
    assert_eq!(values.label.as_deref(), Some("available_balance"));
    assert_eq!(values.status, WindowStatus::Ok);
    assert_eq!(values.limit_provider, LimitProvider::Moonshot);
    assert_eq!(values.account_id, "opencode:work-k");
    assert_eq!(
        values.source_detail.as_deref(),
        Some("/v1/users/me/balance")
    );
    assert!(collected.facts.is_none());
    assert_sends_only(
        &fixture.headers_of(UsageFixture::Moonshot),
        MOONSHOT_BALANCE_CLIENT_HEADERS,
        &[],
    );

    // An exhausted balance refuses inference: `limited`.
    fixture.state.set_usage_script(
        UsageScript::default()
            .with(
                UsageFixture::DeepSeek,
                UsageReply::json(serde_json::json!({"is_available": false, "balance_infos": [
                    {"currency": "USD", "total_balance": "0.00", "granted_balance": "0.00",
                     "topped_up_balance": "0.00"}]})),
            )
            .with(
                UsageFixture::Moonshot,
                UsageReply::json(
                    serde_json::json!({"code": 0, "scode": "0x0", "status": true,
                    "data": {"available_balance": -0.25, "voucher_balance": 0.0,
                             "cash_balance": -0.25}}),
                ),
            ),
    );
    let exhausted = deepseek.collect(&deepseek_key, &ctx()).await.expect("collects");
    assert_eq!(exhausted.windows.len(), 1);
    assert_eq!(exhausted.windows[0].values.status, WindowStatus::Limited);
    assert_eq!(exhausted.windows[0].values.limit_value, Some(0.0));
    let owed = moonshot.collect(&moonshot_key, &ctx()).await.expect("collects");
    assert_eq!(owed.windows[0].values.status, WindowStatus::Limited);
    assert_eq!(owed.windows[0].values.limit_value, Some(-0.25));

    // Another provider's account: no call.
    assert_eq!(
        deepseek.collect(&moonshot_key, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    assert_eq!(
        moonshot.collect(&deepseek_key, &ctx()).await,
        Err(CollectError::Unsupported)
    );
    assert_eq!(fixture.calls_of("deepseek"), 1, "no further call");
    assert_eq!(fixture.calls_of("moonshot"), 1, "no further call");

    // Review of AL20: each DeepSeek signal limits the account on its own.
    // `is_available: false` with a balance left (the documented "balance
    // sufficient for API calls" flag says no), and a spent balance while
    // the flag still says yes.
    for (what, available, total) in [
        ("is_available false, balance left", false, "3.00"),
        ("is_available true, balance spent", true, "0.00"),
    ] {
        fixture.state.set_usage_script(UsageScript::default().with(
            UsageFixture::DeepSeek,
            UsageReply::json(
                serde_json::json!({"is_available": available, "balance_infos": [
                {"currency": "CNY", "total_balance": total, "granted_balance": "0.00",
                 "topped_up_balance": total}]}),
            ),
        ));
        let read = deepseek.collect(&deepseek_key, &ctx()).await.expect("collects");
        assert_eq!(read.windows.len(), 1, "{what}");
        assert_eq!(
            read.windows[0].values.status,
            WindowStatus::Limited,
            "{what}"
        );
        assert_eq!(read.windows[0].values.reset_at_ms, None, "{what}: no reset");
    }

    assert_no_quota_spent(&fixture);
}

/// Milestone AL20: against the fixture, the Z.ai body's `limits[]` map by
/// `unit` × `number`: the five-hour `TOKENS_LIMIT` (`unit` 3, `number` 5)
/// to `rolling_5h` and the one-week one (`unit` 6, `number` 1) to `weekly`,
/// each with the used share of its counts (15 % and 25 %), the counts and
/// `nextResetTime` as the reset; the MCP `TIME_LIMIT` to `other/mcp`. The
/// plan `level` is the plan tier. The request carries the key as the bearer
/// and the fixed headers only.
#[tokio::test]
async fn e2e_zai_quota_collector_produces_5h_and_weekly_windows() {
    use ah_account_limits::ZaiQuotaLimitCollector;
    use ah_account_limits::api_collectors::ZAI_QUOTA_LIMIT_CLIENT_HEADERS;
    use ah_cred_test_server::usage::ZAI_RESETS_MS;

    let fixture = Fixture::start().await;
    let collector = ZaiQuotaLimitCollector::with_base_url(&fixture.url);
    let key = zai_account();
    assert!(collector.supports(&key));
    assert!(!collector.supports(&deepseek_account()));
    assert_eq!(collector.id().as_str(), "zai.quota_limit");
    assert_eq!(collector.calls_per_collection(&key), 1);

    let collected = collector.collect(&key, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("zai"), 1, "one call per collection");
    assert_eq!(collected.windows.len(), 3, "{:?}", collected.windows);
    let window = |kind: WindowKind, scope: &str| {
        collected
            .windows
            .iter()
            .find(|window| window.values.window_kind == kind && window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {kind:?}/{scope} window in {:?}", collected.windows))
    };
    let [five_hour_reset, weekly_reset, mcp_reset] = ZAI_RESETS_MS;
    for (kind, used_percent, used, limit, reset, seconds) in [
        (
            WindowKind::Rolling5h,
            15.0,
            120.0,
            800.0,
            five_hour_reset,
            18_000,
        ),
        (
            WindowKind::Weekly,
            25.0,
            1_000.0,
            4_000.0,
            weekly_reset,
            604_800,
        ),
    ] {
        let values = &window(kind, "").values;
        assert_eq!(values.used_percent, Some(used_percent), "{kind:?}");
        assert_eq!(values.used, Some(used), "{kind:?}");
        assert_eq!(values.limit_value, Some(limit), "{kind:?}");
        assert_eq!(values.unit.as_deref(), Some("tokens"), "{kind:?}");
        assert_eq!(values.status, WindowStatus::Ok, "{kind:?}");
        assert_eq!(values.reset_at_ms, Some(reset), "{kind:?}");
        assert_eq!(values.window_seconds, Some(seconds), "{kind:?}");
        assert_eq!(values.label.as_deref(), Some("tokens_limit"));
    }
    let mcp = &window(WindowKind::Other, "mcp").values;
    assert_eq!(mcp.used, Some(42.0));
    assert_eq!(mcp.limit_value, Some(1_000.0));
    assert_eq!(mcp.unit.as_deref(), Some("requests"));
    assert_eq!(mcp.reset_at_ms, Some(mcp_reset));
    assert_eq!(mcp.window_seconds, None, "the MCP marker is no period");
    for window in &collected.windows {
        assert_eq!(window.values.source, LimitSource::ProviderApi);
        assert_eq!(window.values.limit_provider, LimitProvider::Zai);
        assert_eq!(window.values.account_id, "opencode:work-z");
        assert_eq!(
            window.values.source_detail.as_deref(),
            Some("/api/monitor/usage/quota/limit")
        );
    }
    let facts = collected.facts.expect("the plan lands in the credential facts");
    assert_eq!(facts.plan_tier.as_deref(), Some("pro"));
    assert_eq!(facts.signed_in, SignedInState::SignedIn);
    assert_eq!(collected.variant, Some("v1"));
    assert_sends_only(
        &fixture.headers_of(UsageFixture::Zai),
        ZAI_QUOTA_LIMIT_CLIENT_HEADERS,
        &[],
    );

    // An exhausted five-hour window is `limited`, with its reset; the weekly
    // reset days ahead is kept too. The share comes from `percentage` when
    // the body gives no counts.
    fixture.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Zai,
        UsageReply::json(
            serde_json::json!({"code": 200, "success": true, "data": {"limits": [
                {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 100,
                 "nextResetTime": NOW_MS + 3 * 3_600_000},
                {"type": "TOKENS_LIMIT", "unit": 1, "number": 7, "percentage": 81,
                 "nextResetTime": weekly_reset},
                {"type": "FUTURE_LIMIT", "unit": 2, "number": 0}
            ]}}),
        ),
    ));
    let exhausted = collector.collect(&key, &ctx()).await.expect("collects");
    assert_eq!(exhausted.windows.len(), 2, "an unknown type is skipped");
    let five_hour = exhausted
        .windows
        .iter()
        .find(|window| window.values.window_kind == WindowKind::Rolling5h)
        .expect("the five-hour window");
    assert_eq!(five_hour.values.status, WindowStatus::Limited);
    assert_eq!(five_hour.values.used_percent, Some(100.0));
    assert_eq!(five_hour.values.reset_at_ms, Some(NOW_MS + 3 * 3_600_000));
    let weekly = exhausted
        .windows
        .iter()
        .find(|window| window.values.window_kind == WindowKind::Weekly)
        .expect("seven days are a week");
    assert_eq!(weekly.values.status, WindowStatus::Warning);
    assert_eq!(weekly.values.reset_at_ms, Some(weekly_reset));
    assert!(exhausted.facts.is_none(), "this body names no plan");

    assert_eq!(
        fixture.calls_of("zai"),
        1,
        "one call since the script reset the count"
    );
    assert_no_quota_spent(&fixture);
}

/// Review of milestone AL20: a Z.ai reset further ahead of the observing
/// clock than its window's length (and a minute of skew) cannot be that
/// window's (a clock or zone error, or another layout), so the whole answer
/// is drift of `data.limits[].nextResetTime` and records nothing. Dropping
/// only the reset (CodexBar's choice) would hide the mismatch; keeping it
/// would hold a spent window for far longer than the window lasts. A reset
/// within the bound is kept (control).
#[tokio::test]
async fn test_zai_reset_beyond_its_window_is_drift() {
    use ah_account_limits::ZaiQuotaLimitCollector;

    const HOUR_MS: i64 = 3_600_000;
    let fixture = Fixture::start().await;
    let collector = ZaiQuotaLimitCollector::with_base_url(&fixture.url);
    let key = zai_account();
    let body = |unit: i64, number: i64, reset: i64| {
        serde_json::json!({"code": 200, "success": true, "data": {"limits": [
            {"type": "TOKENS_LIMIT", "unit": unit, "number": number, "percentage": 100,
             "nextResetTime": reset}
        ]}})
    };
    for (what, unit, number, reset, kept) in [
        ("five hours, 8 h ahead", 3, 5, NOW_MS + 8 * HOUR_MS, false),
        (
            "five hours, 5 h 2 min ahead",
            3,
            5,
            NOW_MS + 5 * HOUR_MS + 120_000,
            false,
        ),
        ("five hours, 5 h ahead", 3, 5, NOW_MS + 5 * HOUR_MS, true),
        (
            "a week, 9 days ahead",
            6,
            1,
            NOW_MS + 9 * 24 * HOUR_MS,
            false,
        ),
        (
            "a week, 6 days ahead",
            6,
            1,
            NOW_MS + 6 * 24 * HOUR_MS,
            true,
        ),
        ("a day, 2 days ahead", 1, 1, NOW_MS + 48 * HOUR_MS, false),
        ("a year ahead", 3, 5, NOW_MS + 365 * 24 * HOUR_MS, false),
    ] {
        fixture.state.set_usage_script(UsageScript::default().with(
            UsageFixture::Zai,
            UsageReply::json(body(unit, number, reset)),
        ));
        let collected = collector.collect(&key, &ctx()).await;
        if kept {
            let collected = collected.unwrap_or_else(|error| panic!("{what}: {error:?}"));
            assert_eq!(collected.windows.len(), 1, "{what}");
            assert_eq!(
                collected.windows[0].values.reset_at_ms,
                Some(reset),
                "{what}"
            );
            continue;
        }
        match collected {
            Err(CollectError::Drift { surface, detail }) => {
                assert_eq!(surface, "zai.quota_limit", "{what}");
                assert_eq!(
                    detail.error_class,
                    ah_breakage_report::ErrorClass::ValueOutOfRange,
                    "{what}"
                );
                let paths: Vec<String> =
                    detail.changed_fields.iter().map(|field| field.path().to_string()).collect();
                assert_eq!(paths, vec!["data.limits[].nextResetTime"], "{what}");
            }
            other => panic!("{what}: drift, nothing recorded: {other:?}"),
        }
    }
    assert_no_quota_spent(&fixture);
}

/// Review of milestone AL20: a Z.ai answer that names no plan window (no
/// entry at all, only limit types the parser does not know, or the MCP
/// quota alone) is drift of `data.limits[]` and records nothing, so a
/// renamed limit type is reported instead of reading as an account with no
/// windows. A body with one known plan entry beside an unknown type still
/// collects (control).
#[tokio::test]
async fn test_zai_body_without_a_plan_window_is_drift() {
    use ah_account_limits::ZaiQuotaLimitCollector;

    let fixture = Fixture::start().await;
    let collector = ZaiQuotaLimitCollector::with_base_url(&fixture.url);
    let key = zai_account();
    let plan = serde_json::json!({"type": "TOKENS_LIMIT", "unit": 3, "number": 5,
                                  "percentage": 10, "nextResetTime": NOW_MS + 3_600_000});
    let renamed = serde_json::json!({"type": "PROMPTS_LIMIT", "unit": 3, "number": 5,
                                     "percentage": 10, "nextResetTime": NOW_MS + 3_600_000});
    let mcp = serde_json::json!({"type": "TIME_LIMIT", "unit": 5, "number": 1, "percentage": 4});
    for (what, limits, collects) in [
        ("no entry", serde_json::json!([]), false),
        (
            "a renamed type only",
            serde_json::json!([renamed.clone()]),
            false,
        ),
        (
            "the MCP quota alone",
            serde_json::json!([mcp.clone()]),
            false,
        ),
        (
            "a renamed type and the MCP quota",
            serde_json::json!([renamed.clone(), mcp.clone()]),
            false,
        ),
        (
            "a plan entry beside a renamed type",
            serde_json::json!([renamed, plan, mcp]),
            true,
        ),
    ] {
        fixture.state.set_usage_script(UsageScript::default().with(
            UsageFixture::Zai,
            UsageReply::json(
                serde_json::json!({"code": 200, "success": true, "data": {"limits": limits}}),
            ),
        ));
        let collected = collector.collect(&key, &ctx()).await;
        if collects {
            let collected = collected.unwrap_or_else(|error| panic!("{what}: {error:?}"));
            assert_eq!(collected.windows.len(), 2, "{what}");
            continue;
        }
        match collected {
            Err(CollectError::Drift { surface, detail }) => {
                assert_eq!(surface, "zai.quota_limit", "{what}");
                assert_eq!(
                    detail.error_class,
                    ah_breakage_report::ErrorClass::MissingField,
                    "{what}"
                );
                let paths: Vec<String> =
                    detail.changed_fields.iter().map(|field| field.path().to_string()).collect();
                assert_eq!(paths, vec!["data.limits[]"], "{what}");
            }
            other => panic!("{what}: drift, nothing recorded: {other:?}"),
        }
    }
    assert_no_quota_spent(&fixture);
}

/// No error of the AL20 legs carries a key or body text.
fn assert_no_al20_leak(error: &CollectError) {
    let text = format!("{error} {error:?}");
    assert!(
        !text.contains("AL20MARKER"),
        "no credential in an error: {text}"
    );
    assert!(
        !text.contains("Fixture") && !text.contains("usage_v2"),
        "no body text in an error: {text}"
    );
}

/// Milestone AL20, the DeepSeek, Kimi and Z.ai legs of the mapping test:
/// the scripted 401, 403, 429 and 503 with `Retry-After`, and drifted
/// bodies map to `Invalid`, `NoUsageScope`, `Throttled`, `Throttled` and
/// `Drift` (an unknown shape is drift, nothing recorded), one call each; an
/// error envelope answered with HTTP 200 (Kimi's non-zero `code`, Z.ai's
/// `success: false`) is drift too. No error carries the key or body text,
/// and a header-less reference makes no call.
#[tokio::test]
async fn test_api_collectors_map_401_429_and_drift_deepseek_kimi_and_zai() {
    use ah_account_limits::{
        DeepSeekBalanceCollector, MoonshotBalanceCollector, ZaiQuotaLimitCollector,
    };

    let fixture = Fixture::start().await;
    let deepseek = DeepSeekBalanceCollector::with_base_url(&fixture.url);
    let moonshot = MoonshotBalanceCollector::with_base_url(&fixture.url);
    let zai = ZaiQuotaLimitCollector::with_base_url(&fixture.url);
    let legs: [(
        &dyn AccountLimitCollector,
        AccountRef,
        UsageFixture,
        &'static str,
        serde_json::Value,
    ); 3] = [
        (
            &deepseek,
            deepseek_account(),
            UsageFixture::DeepSeek,
            "deepseek.balance",
            serde_json::json!({"balance_infos": [{"currency": "CNY", "total_balance": "many"}]}),
        ),
        (
            &moonshot,
            moonshot_account(),
            UsageFixture::Moonshot,
            "moonshot.balance",
            serde_json::json!({"code": 401, "data": {"available_balance": 0},
                               "scode": "0x5", "status": false}),
        ),
        (
            &zai,
            zai_account(),
            UsageFixture::Zai,
            "zai.quota_limit",
            serde_json::json!({"code": 1001, "msg": "Fixture token expired", "success": false,
                               "data": {"limits": []}}),
        ),
    ];
    for (collector, account, endpoint, surface, envelope) in &legs {
        let mut failures = scripted_failures(surface);
        failures.push((
            UsageReply {
                status: 503,
                ..UsageReply::throttled(30)
            },
            CollectError::Throttled {
                retry_after: Some(Duration::from_secs(30)),
            },
        ));
        for (reply, expected) in failures {
            fixture.state.set_usage_script(UsageScript::default().with(*endpoint, reply));
            let error = collector.collect(account, &ctx()).await.expect_err("scripted");
            assert_eq!(error, expected, "{surface}");
            assert_no_al20_leak(&error);
            assert_eq!(
                fixture.calls_of(endpoint.as_str()),
                1,
                "{surface}: one call per collection"
            );
        }
        // An error envelope with HTTP 200 is a recognised body that does not
        // parse: drift of the `v1` variant, no window.
        fixture.state.set_usage_script(
            UsageScript::default().with(*endpoint, UsageReply::json(envelope.clone())),
        );
        let error = collector.collect(account, &ctx()).await.expect_err("an error envelope");
        assert!(
            matches!(&error, CollectError::Drift { surface: drifted, .. } if drifted == surface),
            "{surface}: {error:?}"
        );
        assert_no_al20_leak(&error);

        // A header-less reference is refused with no call.
        fixture.state.set_usage_script(UsageScript::default());
        let mut header_less = account.clone();
        header_less.headers = AccountHeaders::default();
        assert!(!collector.supports(&header_less), "{surface}");
        assert_eq!(
            collector.collect(&header_less, &ctx()).await,
            Err(CollectError::Unsupported),
            "{surface}"
        );
        assert!(
            fixture.state.usage_calls().is_empty(),
            "{surface}: no call at all: {:?}",
            fixture.state.usage_calls()
        );
    }
    assert_no_quota_spent(&fixture);
}

/// Milestone AL20: like Copilot's and OpenRouter's, the DeepSeek, Kimi and
/// Z.ai collectors follow no redirect, so a key is presented to the
/// provider's origin alone: the origin answers `302` to a second loopback
/// listener, the collection is `Drift`, and the second listener is never
/// contacted.
#[tokio::test]
async fn test_deepseek_kimi_and_zai_collectors_follow_no_redirect() {
    use ah_account_limits::{
        DeepSeekBalanceCollector, MoonshotBalanceCollector, ZaiQuotaLimitCollector,
    };

    for which in ["deepseek", "moonshot", "zai"] {
        let (elsewhere, elsewhere_task) = one_shot_server(
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".to_string(),
        )
        .await;
        let (origin, origin_task) = one_shot_server(format!(
            "HTTP/1.1 302 Found\r\nlocation: {elsewhere}/collect\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n"
        ))
        .await;
        let (collected, secret) = match which {
            "deepseek" => (
                DeepSeekBalanceCollector::with_base_url(&origin)
                    .collect(&deepseek_account(), &ctx())
                    .await,
                DEEPSEEK_KEY,
            ),
            "moonshot" => (
                MoonshotBalanceCollector::with_base_url(&origin)
                    .collect(&moonshot_account(), &ctx())
                    .await,
                MOONSHOT_KEY,
            ),
            _ => (
                ZaiQuotaLimitCollector::with_base_url(&origin)
                    .collect(&zai_account(), &ctx())
                    .await,
                ZAI_KEY,
            ),
        };
        let error = collected.expect_err("a redirect is not a usage answer");
        assert!(
            matches!(error, CollectError::Drift { .. }),
            "{which}: {error:?}"
        );
        assert_no_al20_leak(&error);
        let head = origin_task
            .await
            .expect("the origin task")
            .expect("the origin served the request");
        assert!(
            head.contains(&format!("Bearer {secret}")),
            "{which}: the origin itself got the key"
        );
        let followed = tokio::time::timeout(Duration::from_millis(500), elsewhere_task).await;
        assert!(
            followed.is_err(),
            "{which}: the redirect target was contacted: {followed:?}"
        );
    }
}

const MINIMAX_KEY: &str = "AL29MARKER-minimax-token-plan-key-4e0d";

fn minimax_account() -> AccountRef {
    keyed_account("work-m", LimitProvider::Minimax, MINIMAX_KEY)
}

/// No error of the AL29 leg carries the key or body text.
fn assert_no_al29_leak(error: &CollectError) {
    let text = format!("{error} {error:?}");
    assert!(
        !text.contains("AL29MARKER"),
        "no credential in an error: {text}"
    );
    assert!(
        !text.contains("MiniMax-M2") && !text.contains("login fail"),
        "no body text in an error: {text}"
    );
}

/// Milestone AL29: the `minimax.remains` collector reads one window per
/// metered model, scoped by the model's name: the five-hour text model is
/// `rolling_5h`, the daily speech model `daily`, and the unmetered image
/// model (total 0) is skipped. Each window states its total in `requests`
/// and its reset (the interval's `end_time`), and an **unknown** used share
/// and status: the meaning of `current_interval_usage_count` is unconfirmed,
/// so neither reading is stored (AL-AREQ9). The key is the bearer, only the
/// fixed headers are sent (no group id), one call per collection.
#[tokio::test]
async fn e2e_minimax_remains_collector_states_totals_and_resets_not_a_guessed_share() {
    use ah_account_limits::MinimaxRemainsCollector;
    use ah_account_limits::api_collectors::MINIMAX_REMAINS_CLIENT_HEADERS;
    use ah_cred_test_server::usage::MINIMAX_INTERVALS_MS;

    let fixture = Fixture::start().await;
    let minimax = MinimaxRemainsCollector::with_base_url(&fixture.url);
    let account = minimax_account();
    assert!(minimax.supports(&account));
    assert!(!minimax.supports(&moonshot_account()));
    assert_eq!(minimax.id().as_str(), "minimax.remains");
    assert_eq!(minimax.calls_per_collection(&account), 1);

    let collected = minimax.collect(&account, &ctx()).await.expect("a 200 collects");
    assert_eq!(fixture.calls_of("minimax"), 1, "one call per collection");
    assert_eq!(collected.windows.len(), 2, "{:?}", collected.windows);
    let [(_, text_end), (_, speech_end)] = MINIMAX_INTERVALS_MS;
    for (scope, kind, total, reset, seconds) in [
        (
            "minimax-m2",
            WindowKind::Rolling5h,
            1500.0,
            text_end,
            18_000,
        ),
        (
            "speech-2.6-hd",
            WindowKind::Daily,
            200.0,
            speech_end,
            86_400,
        ),
    ] {
        let window = collected
            .windows
            .iter()
            .find(|window| window.values.scope == scope)
            .unwrap_or_else(|| panic!("a {scope} window in {:?}", collected.windows));
        let values = &window.values;
        assert_eq!(values.window_kind, kind, "{scope}");
        assert_eq!(values.limit_value, Some(total), "{scope}: the total");
        assert_eq!(values.unit.as_deref(), Some("requests"), "{scope}");
        assert_eq!(values.reset_at_ms, Some(reset), "{scope}: end_time");
        assert_eq!(values.window_seconds, Some(seconds), "{scope}");
        assert_eq!(values.used_percent, None, "{scope}: no guessed share");
        assert_eq!(values.used, None, "{scope}: no guessed count");
        assert_eq!(values.status, WindowStatus::Unknown, "{scope}");
        assert_eq!(values.limit_provider, LimitProvider::Minimax);
        assert_eq!(values.source, LimitSource::ProviderApi);
        assert_eq!(
            values.source_detail.as_deref(),
            Some("/v1/api/openplatform/coding_plan/remains")
        );
    }
    assert_eq!(collected.variant, Some("v1"));
    assert_sends_only(
        &fixture.headers_of(UsageFixture::Minimax),
        MINIMAX_REMAINS_CLIENT_HEADERS,
        &[],
    );
    assert_no_quota_spent(&fixture);
}

/// Milestone AL29: the MiniMax leg of the mapping test. The scripted 401,
/// 403, 429 and drifted bodies map as for the AL20 collectors; an error
/// envelope answered with HTTP 200 (a non-zero `base_resp.status_code`) and
/// a usage count above the total (impossible under either reading of the
/// member) are drift. No error carries the key or body text.
#[tokio::test]
async fn test_minimax_remains_collector_maps_failures_and_drift() {
    use ah_account_limits::MinimaxRemainsCollector;

    let fixture = Fixture::start().await;
    let minimax = MinimaxRemainsCollector::with_base_url(&fixture.url);
    let account = minimax_account();
    let endpoint = UsageFixture::Minimax;
    for (reply, expected) in scripted_failures("minimax.remains") {
        fixture.state.set_usage_script(UsageScript::default().with(endpoint, reply));
        let error = minimax.collect(&account, &ctx()).await.expect_err("scripted");
        assert_eq!(error, expected);
        assert_no_al29_leak(&error);
        assert_eq!(fixture.calls_of("minimax"), 1, "one call per collection");
    }
    for body in [
        serde_json::json!({"model_remains": [],
                           "base_resp": {"status_code": 1004, "status_msg": "login fail"}}),
        serde_json::json!({"model_remains": [
            {"model_name": "MiniMax-M2", "start_time": 1_799_989_200_000_i64,
             "end_time": 1_800_007_200_000_i64, "current_interval_total_count": 100,
             "current_interval_usage_count": 101}]}),
        serde_json::json!({"model_remains": [
            {"model_name": "MiniMax-M2", "start_time": 1_800_007_200_000_i64,
             "end_time": 1_799_989_200_000_i64, "current_interval_total_count": 100,
             "current_interval_usage_count": 1}]}),
        serde_json::json!({"model_remains": []}),
    ] {
        fixture.state.set_usage_script(
            UsageScript::default().with(endpoint, UsageReply::json(body.clone())),
        );
        let error = minimax.collect(&account, &ctx()).await.expect_err("drift");
        assert!(
            matches!(&error, CollectError::Drift { surface, .. } if *surface == "minimax.remains"),
            "{body}: {error:?}"
        );
        assert_no_al29_leak(&error);
    }
    assert_no_quota_spent(&fixture);
}

// ---------------------------------------------------------------------------
// kimi_code.key_check (milestone AL32)
// ---------------------------------------------------------------------------

/// The Kimi Code membership's key, as the fixture is scripted for it.
const KIMI_CODE_KEY: &str = "AL32MARKER-kimi-code-membership-7c1d";

fn kimi_code_account() -> AccountRef {
    AccountRef {
        account_id: "opencode:kimi".into(),
        agent: AgentSoftware::Opencode,
        account_name: "kimi".into(),
        limit_provider: LimitProvider::KimiCode,
        credential_kind: Some(CredentialKindFact::StaticKey),
        // The membership's own documentation presents the key as
        // `ANTHROPIC_API_KEY`, which an Anthropic client sends as `x-api-key`.
        headers: AccountHeaders::new([("x-api-key".to_string(), KIMI_CODE_KEY.to_string())]),
        access_expires_at_ms: None,
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    }
}

/// Milestone AL32: the `kimi_code.key_check` collector is the Kimi Code
/// membership's only usage source. It makes **one minimal Messages request**
/// to the membership's own base URL — not to the Kimi API Platform's balance
/// endpoint, which refuses a membership key — and reads the answer's own
/// rate-limit headers, which is the only usage a plan with no usage endpoint
/// can state.
///
/// It serves a `kimi-code` account only, and at [`CollectorRank::QuotaProbe`],
/// so the scheduler runs it only within `[credentials.account-limits.probe]`'s
/// bounds; it is the second collector that spends model quota, and it spends
/// one token.
#[tokio::test]
async fn e2e_kimi_code_key_check_reads_the_membership_answers_limit_headers() {
    use ah_account_limits::key_check::{KIMI_CODE_KEY_CHECK, KIMI_CODE_MODEL};
    use ah_account_limits::{CollectorRank, KimiCodeKeyCheckCollector};
    use ah_cred_test_server::inference::{InferenceReply, InferenceScript};

    let fixture = Fixture::start().await;
    let collector = KimiCodeKeyCheckCollector::with_base_url(&fixture.url);
    let account = kimi_code_account();

    assert_eq!(collector.id(), KIMI_CODE_KEY_CHECK);
    assert_eq!(collector.rank(), CollectorRank::QuotaProbe);
    assert!(collector.supports(&account));
    // Never another provider's account: the platform's key is not this one's.
    assert!(!collector.supports(&moonshot_account()));
    assert!(!collector.supports(&minimax_account()));
    assert!(!collector.supports(&zai_account()));

    // The gateway answers with the Anthropic unified family, the shape an
    // Anthropic-compatible gateway would send.
    fixture.state.set_inference_script(InferenceScript {
        by_credential: [(
            KIMI_CODE_KEY.to_string(),
            InferenceReply::ok(vec![
                (
                    "anthropic-ratelimit-unified-status".to_string(),
                    "allowed".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-remaining".to_string(),
                    "80".to_string(),
                ),
                (
                    "anthropic-ratelimit-unified-5h-limit".to_string(),
                    "100".to_string(),
                ),
            ])
            .for_account("kimi-code"),
        )]
        .into_iter()
        .collect(),
        default_reply: None,
    });

    let read = collector.collect(&account, &ctx()).await.expect("accepted");
    assert!(
        !read.windows.is_empty(),
        "the answer's own rate-limit headers are the membership's usage"
    );
    assert!(
        read.windows
            .iter()
            .all(|window| window.values.limit_provider == LimitProvider::KimiCode),
        "every window is the membership's"
    );
    assert_eq!(read.variant, None, "no usage body is parsed");

    // One request, to the Messages API, with the plan's own model and one
    // token. The balance endpoint of the other Kimi product is never called.
    let requests = fixture.state.messages_requests();
    assert_eq!(requests.len(), 1, "one check per collection");
    assert_eq!(requests[0].model.as_deref(), Some(KIMI_CODE_MODEL));
    assert_eq!(requests[0].max_tokens, Some(1));
    assert_eq!(fixture.calls_of("moonshot"), 0);
    assert_eq!(
        fixture.state.inference_calls().get("kimi-code").copied(),
        Some(1),
        "the scripted key was the one presented"
    );

    // A gateway that sends no rate-limit header family is not a failure: the
    // key is good and the plan's quota stays unknown.
    fixture.state.set_inference_script(InferenceScript {
        by_credential: Default::default(),
        default_reply: Some(InferenceReply::ok(Vec::new())),
    });
    let bare = collector.collect(&account, &ctx()).await.expect("still accepted");
    assert!(bare.windows.is_empty());

    // A refused key is the one verdict against the credential.
    fixture.state.set_inference_script(InferenceScript {
        by_credential: Default::default(),
        default_reply: Some(InferenceReply {
            status: 401,
            headers: Vec::new(),
            account: None,
            body: None,
        }),
    });
    let refused = collector.collect(&account, &ctx()).await.expect_err("refused");
    assert!(
        matches!(refused, CollectError::Invalid { .. }),
        "{refused:?}"
    );
    let text = format!("{refused} {refused:?}");
    assert!(
        !text.contains("AL32MARKER"),
        "no credential in an error: {text}"
    );
}
