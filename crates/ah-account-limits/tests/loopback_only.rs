// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY` confines every collector a daemon builds
//! to loopback, in a build without `test-support` too
//! (`specs/Account-Limits-Dashboard.md` § Tests and fixtures).
//!
//! The `test-support` gate is compiled in, and a test daemon runs whatever
//! `ah` is at the shared `target/debug/ah`; a plain `cargo build -p ah-cli`
//! puts a build there whose collectors call the real provider origins. The
//! environment variable every test daemon harness sets is the guard that
//! holds whichever build runs. This package's own tests build it without
//! `test-support` (no dev-dependency enables it), so they exercise exactly the
//! production base URLs the guard must replace.
//!
//! # Mocks
//!
//! None, and no network: the collectors are the production ones, built by
//! their `for_daemon` constructors; the test reads the host each would call
//! (the scheduler's per-host key) and makes one collection, which must fail
//! to connect on loopback. The account and its token are invented.
//!
//! nextest runs each test in a process of its own, so setting the variable
//! here affects no other test.

use ah_account_limits::api_collectors::loopback_base_url_override;
use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    AnthropicUnifiedProbeCollector, ChatgptWhamUsageCollector, CollectContext, CollectError,
    DeepSeekBalanceCollector, GithubCopilotUserCollector, GoogleCodeAssistQuotaCollector,
    KimiCodeKeyCheckCollector, LimitProvider, MinimaxRemainsCollector, MoonshotBalanceCollector,
    OpenRouterKeyCollector, ZaiQuotaLimitCollector, model::CredentialKindFact,
};
use ah_domain_types::AgentSoftware;

const NOW_MS: i64 = 1_800_000_000_000;

/// `ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV`, spelled out: the
/// harnesses and operators set it by this name.
const LOOPBACK_ONLY_ENV: &str = "AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY";

fn account() -> AccountRef {
    AccountRef {
        account_id: "claude:work-a".into(),
        agent: AgentSoftware::Claude,
        account_name: "work-a".into(),
        limit_provider: LimitProvider::Anthropic,
        credential_kind: Some(CredentialKindFact::RotatingToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            "Bearer loopback-only-invented-token-not-a-secret".to_string(),
        )]),
        access_expires_at_ms: Some(NOW_MS + 3_600_000),
        oauth_scopes: Some(vec!["user:profile".to_string()]),
        google_cloud_project: None,
        browser_profile: None,
    }
}

/// Every collector the daemon builds (`ah_cli::daemon::account_limits_scheduler`),
/// built after the environment is set.
fn daemon_collectors() -> Vec<Box<dyn AccountLimitCollector>> {
    vec![
        Box::new(AnthropicOauthUsageCollector::for_daemon()),
        Box::new(ChatgptWhamUsageCollector::for_daemon()),
        Box::new(GoogleCodeAssistQuotaCollector::for_daemon()),
        Box::new(GithubCopilotUserCollector::for_daemon()),
        Box::new(OpenRouterKeyCollector::for_daemon()),
        Box::new(DeepSeekBalanceCollector::for_daemon()),
        Box::new(MoonshotBalanceCollector::for_daemon()),
        Box::new(ZaiQuotaLimitCollector::for_daemon()),
        Box::new(MinimaxRemainsCollector::for_daemon()),
        Box::new(AnthropicUnifiedProbeCollector::for_daemon()),
        Box::new(KimiCodeKeyCheckCollector::for_daemon()),
    ]
}

/// With the variable set, every daemon collector's host is loopback, and the
/// Anthropic usage collector's call fails to connect there: an invented
/// credential cannot leave the host, whether or not the build has
/// `test-support`.
#[tokio::test]
async fn loopback_only_confines_every_daemon_collector_to_loopback() {
    // nextest runs this test in a process of its own, and nothing else in it
    // reads the environment concurrently.
    std::env::set_var(LOOPBACK_ONLY_ENV, "1");
    let account = account();
    for collector in daemon_collectors() {
        let host = collector.host(&account);
        assert!(
            loopback_base_url_override(&format!("http://{host}")).is_some(),
            "{} would call {host}",
            collector.id().0
        );
    }
    let outcome = AnthropicOauthUsageCollector::for_daemon()
        .collect(
            &account,
            &CollectContext {
                device_id: "dev-loopback-only".into(),
                now_ms: NOW_MS,
            },
        )
        .await;
    assert!(
        matches!(outcome, Err(CollectError::Transport { .. })),
        "the call must fail to connect on loopback: {outcome:?}"
    );
}
