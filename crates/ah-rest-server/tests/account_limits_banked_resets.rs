// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Banked rate-limit resets through the refresh scheduler and the REST view
//! (`specs/Account-Limits-Dashboard.md` § "Banked resets"; milestone AL27
//! "AL-RESET-CREDITS" of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The test drives the real `AccountLimitsScheduler` over the real store and
//! a real SQLite daemon database in a temporary directory, with an injected
//! clock, and the production ChatGPT usage collector
//! (`openai_chatgpt.wham_usage`). The list is read back through the REST
//! handler's own reader (`read_account_limits_list`), which the routes and
//! the CLI's offline reading share.
//!
//! # Mocks
//!
//! * `ah-cred-test-server` replaces `chatgpt.com`: its usage fixture answers
//!   `/backend-api/wham/usage` with scripted invented bodies and records the
//!   request's header names. Tests must never call a real provider (no real
//!   accounts in CI, external determinism, and a provider-side opt-in sent
//!   by mistake would change a real account's state).
//! * `RecordingOutbox` stands in for the daemon's BI5b outbox behind an open
//!   consent gate, as in `account_limits_fallback_chain.rs`: the gate and the
//!   outbox are exercised for real in `account_limits_breakage.rs` (AL22);
//!   here the subject is which event a member's drift produces, and each is
//!   checked by the contract's own parser (`from_json_bytes`).
//!
//! Account names, account ids and tokens are invented.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::api_collectors::CODEX_LUNA_RESERVE_HEADER;
use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, ChatgptWhamUsageCollector, CollectorOutcome,
    LimitProvider, RESET_CREDITS_SCOPE, WindowKind, model::CredentialKindFact,
};
use ah_breakage_report::BreakageEvent;
use ah_breakage_report::client::SubsystemFilter;
use ah_config_types::account_limits::AccountLimitsSettings;
use ah_cred_test_server::usage::{
    UsageFixture, UsageReply, UsageScript, chatgpt_usage_body_with_reset_credits,
};
use ah_credentials::AgentSoftware;
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database};
use ah_rest_api_contract::AccountLimitsQuery;
use ah_rest_server::account_limits::breakage::BreakageOutbox;
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, AccountSource, DatabaseSessionActivity, FixedJitter, ManualClock,
    ScheduledAccount, SchedulerDeps,
};
use ah_rest_server::account_limits::settings::SettingsSource;
use async_trait::async_trait;
use serde_json::json;

/// 2026-10-14: before every reset the fixture body names.
const NOW: i64 = 1_792_000_000_000;
const HOUR: i64 = 3_600_000;
const DEVICE: &str = "dev-al27-banked-resets";
const ACCOUNT: &str = "codex:work-b";
const TOKEN: &str = "eyJAL27MARKER-chatgpt-access-7a1e";

struct FixedAccounts(Vec<ScheduledAccount>);

#[async_trait]
impl AccountSource for FixedAccounts {
    async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>> {
        Ok(self.0.clone())
    }
}

/// A Codex ChatGPT login with its workspace id: the usage API serves it.
fn codex_account() -> ScheduledAccount {
    ScheduledAccount {
        account: AccountRef {
            account_id: ACCOUNT.to_string(),
            agent: AgentSoftware::Codex,
            account_name: "work-b".to_string(),
            limit_provider: LimitProvider::OpenAiChatgpt,
            credential_kind: Some(CredentialKindFact::RotatingToken),
            headers: AccountHeaders::new([
                ("authorization".to_string(), format!("Bearer {TOKEN}")),
                (
                    "chatgpt-account-id".to_string(),
                    "acct-fixture-al27-0001".to_string(),
                ),
            ]),
            access_expires_at_ms: Some(NOW + 24 * HOUR),
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: None,
        },
        credential_generation: 1,
        credential_changed_at_ms: None,
        credential_unusable: None,
    }
}

/// The daemon outbox behind an open gate (module docs, "Mocks").
#[derive(Default)]
struct RecordingOutbox(Mutex<Vec<BreakageEvent>>);

impl BreakageOutbox for RecordingOutbox {
    fn reporting(&self) -> Option<SubsystemFilter> {
        Some(SubsystemFilter::All)
    }
    fn record(&self, event: &BreakageEvent, _subsystems: &SubsystemFilter) {
        self.0.lock().unwrap().push(event.clone());
    }
}

/// AL27 through the scheduler: a stale turn's one usage call records the
/// banked-reset row beside the limits, and the REST view serves it as
/// `reset_credits` (count, as-of time, freshness, source). The call carries
/// no Luna Reserve opt-in. A later answer whose `rate_limit_reset_credits`
/// has an unknown shape still serves the account (outcome `ok`, the limits
/// recorded, the stored count untouched) and hands exactly one drift of that
/// member to the breakage reporting, naming the member and never its value
/// or the account. Negative control: the well-formed answer reports nothing.
#[tokio::test]
async fn test_al27_the_scheduler_records_banked_resets_and_reports_a_reshaped_member_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
            .await
            .expect("create and migrate the daemon database"),
    );
    let state = ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, server) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    let script = |reset_credits: serde_json::Value, primary_used: f64| {
        let mut body = chatgpt_usage_body_with_reset_credits(reset_credits);
        body["rate_limit"]["primary_window"]["used_percent"] = json!(primary_used);
        state.set_usage_script(
            UsageScript::default().with(UsageFixture::Chatgpt, UsageReply::json(body)),
        );
    };
    script(json!({"available_count": 3}), 23.0);

    let clock = Arc::new(ManualClock::new(NOW));
    let settings: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let collector: Arc<dyn AccountLimitCollector> = Arc::new(
        ChatgptWhamUsageCollector::with_base_url(&format!("http://{address}")),
    );
    let outbox = Arc::new(RecordingOutbox::default());
    let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
        database: database.clone(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: DEVICE.into(),
        settings,
        accounts: Arc::new(FixedAccounts(vec![codex_account()])),
        sessions: Arc::new(DatabaseSessionActivity::new(
            database.clone(),
            DEFAULT_TENANT_ID,
        )),
        collectors: vec![collector],
        clock: clock.clone(),
        jitter: Arc::new(FixedJitter(0.0)),
    })
    .with_breakage(outbox.clone());

    // A never-read account is stale: its turn reads it once.
    let report = scheduler.tick().await;
    assert_eq!(report.stale_calls, 1, "{report:?}");
    let breakage = scheduler.breakage().expect("installed");
    breakage.idle().await;
    assert!(
        outbox.0.lock().unwrap().is_empty(),
        "a well-formed answer reports nothing"
    );
    let headers = state.usage_request_headers(UsageFixture::Chatgpt).expect("one call");
    assert!(
        headers.iter().all(|header| header.name != CODEX_LUNA_RESERVE_HEADER),
        "{headers:?}"
    );
    let store = AccountLimitStore::new(database.pool());
    let banked_count = || async {
        store
            .latest_windows(DEFAULT_TENANT_ID, Some(ACCOUNT))
            .await
            .expect("read the windows")
            .into_iter()
            .find(|row| {
                row.values.window_kind == WindowKind::Credits
                    && row.values.scope == RESET_CREDITS_SCOPE
            })
            .and_then(|row| row.values.limit_value)
    };
    assert_eq!(banked_count().await, Some(3.0));

    // The REST view serves the count with its as-of time.
    let list = ah_rest_server::handlers::account_limits::read_account_limits_list(
        database.pool(),
        None,
        DEFAULT_TENANT_ID,
        &AccountLimitsQuery::default(),
        clock_now(&clock),
    )
    .await
    .expect("the list");
    let account = list
        .accounts
        .iter()
        .find(|account| account.account_id == ACCOUNT)
        .expect("the account");
    let served = account.reset_credits.as_ref().expect("reset_credits is served");
    assert_eq!(served.available_count, 3);
    assert_eq!(served.observed_at_ms, NOW);
    assert_eq!(served.freshness, "fresh");
    assert_eq!(served.source, "provider_api");
    assert_eq!(served.device_id, DEVICE);
    assert_eq!(
        served.next_available_at_ms, None,
        "Codex states no next availability"
    );
    assert!(
        served.confirmed,
        "the Codex mapping is confirmed by its client source"
    );

    // Stale again; this time the member is reshaped and the limits moved.
    clock.advance(Duration::from_millis(
        u64::try_from(6 * HOUR).expect("forward"),
    ));
    script(json!({"available_count": "three"}), 61.0);
    let report = scheduler.tick().await;
    assert_eq!(report.stale_calls, 1, "{report:?}");
    breakage.idle().await;
    let row = store
        .collector_state(DEFAULT_TENANT_ID, ACCOUNT, "openai_chatgpt.wham_usage")
        .await
        .expect("read the state")
        .expect("a state row");
    assert_eq!(
        row.last_outcome,
        Some(CollectorOutcome::Ok),
        "the account was served"
    );
    assert_eq!(row.backoff_until_ms, None, "no drift backoff for a member");
    let primary = store
        .latest_windows(DEFAULT_TENANT_ID, Some(ACCOUNT))
        .await
        .expect("read the windows")
        .into_iter()
        .find(|row| row.values.window_kind == WindowKind::Rolling5h && row.values.scope.is_empty())
        .expect("the primary window");
    assert_eq!(
        primary.values.used_percent,
        Some(61.0),
        "the limits are recorded"
    );
    assert_eq!(
        banked_count().await,
        Some(3.0),
        "the stored count is untouched"
    );
    let events = outbox.0.lock().unwrap().clone();
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.collection_path(), "provider_api");
    assert_eq!(event.surface(), "openai_chatgpt.wham_usage");
    assert_eq!(event.variant(), "v1");
    assert_eq!(event.error_class().as_str(), "type_mismatch");
    let bytes = event.to_json_bytes().expect("the wire form");
    BreakageEvent::from_json_bytes(&bytes).expect("the contract's parser accepts it");
    let text = String::from_utf8(bytes).expect("utf-8");
    assert!(
        text.contains("rate_limit_reset_credits.available_count"),
        "{text}"
    );
    for forbidden in ["three", "AL27MARKER", "work-b", "acct-fixture"] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }
    server.abort();
}

fn clock_now(clock: &ManualClock) -> i64 {
    use ah_rest_server::account_limits::scheduler::SchedulerClock as _;
    clock.now_ms()
}
