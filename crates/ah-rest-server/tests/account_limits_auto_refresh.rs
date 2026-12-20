// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The staleness trigger and the setup-token probe
//! (`specs/Account-Limits-Dashboard.md` § "Staleness-triggered refresh and
//! the setup-token probe"; milestone AL25 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every test drives the real `AccountLimitsScheduler` over the real store
//! and a real SQLite daemon database in a temporary directory, with an
//! injected clock, so staleness, `probe.min-interval`, `probe.stale-after`
//! and the rolling day are exercised without waiting.
//!
//! # Mocks
//!
//! * `ah-cred-test-server` replaces `api.anthropic.com` and Code Assist
//!   (`cloudcode-pa.googleapis.com`): its usage fixture serves
//!   `/api/oauth/usage` to the production `anthropic.oauth_usage` collector
//!   and `loadCodeAssist` / `retrieveUserQuota` to the production
//!   `google_code_assist.retrieve_user_quota`, and its inference fixture
//!   serves `/v1/messages` to the production `anthropic.unified_probe`,
//!   answering with scripted `anthropic-ratelimit-unified-*` headers and
//!   recording each request's shape. Tests must never call a real
//!   provider, and least of all with a request that spends an operator's
//!   quota (no real accounts in CI, external determinism, blast radius).
//! * The in-flight test's `GatedCollector` holds its call open until the
//!   test releases it, which no fixture server can do deterministically; it
//!   stands in for a provider usage API only there.
//! * The account source lists invented `AccountRef`s (`FixedAccounts`), so
//!   each test chooses the credential kind and health it needs; the
//!   registry path that builds them is covered by the AL10 tests.
//!
//! Account names and tokens are invented (`setup-a`, marker strings).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    AnthropicUnifiedProbeCollector, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorOutcome, CollectorRank, GoogleCodeAssistQuotaCollector, LimitProvider, LimitSource,
    model::CredentialKindFact,
};
use ah_config_types::account_limits::{AccountLimitsSettings, DeviceClass, ProbeSettings};
use ah_cred_test_server::inference::{
    InferenceReply, InferenceScript, UnifiedWindow, unified_headers,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::AgentSoftware;
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database};
use ah_rest_server::account_limits::manual::{ManualRefresh, RefreshEvent};
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, AccountSource, CREDENTIAL_UNHEALTHY, DatabaseSessionActivity,
    FixedJitter, ManualClock, ManualRefreshOutcome, RefreshActivity, RefreshRefusal,
    RefreshTrigger, ScheduledAccount, SchedulerDeps,
};
use ah_rest_server::account_limits::settings::SettingsSource;
use async_trait::async_trait;

/// 2025-10-20: before every reset the usage fixture's body names.
const NOW: i64 = 1_761_000_000_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DEVICE: &str = "dev-al25-auto-refresh";

const OAUTH_TOKEN: &str = "sk-ant-oat01-AL25MARKER-oauth-login-7b20";
/// The invented access token of the Gemini CLI login.
const GEMINI_TOKEN: &str = "ya29.AL25MARKER-gemini-login-3c91";

/// The invented setup token of `setup-<name>`.
fn setup_token(name: &str) -> String {
    format!("sk-ant-oat01-AL25MARKER-setup-{name}-0c4d")
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

struct FixedAccounts(Vec<ScheduledAccount>);

#[async_trait]
impl AccountSource for FixedAccounts {
    async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>> {
        Ok(self.0.clone())
    }
}

fn scheduled(account: AccountRef) -> ScheduledAccount {
    ScheduledAccount {
        account,
        credential_generation: 1,
        credential_changed_at_ms: None,
        credential_unusable: None,
    }
}

/// A Claude Code OAuth login: the free usage API serves it.
fn oauth_account(name: &str) -> ScheduledAccount {
    scheduled(AccountRef {
        account_id: format!("claude:{name}"),
        agent: AgentSoftware::Claude,
        account_name: name.to_string(),
        limit_provider: LimitProvider::Anthropic,
        credential_kind: Some(CredentialKindFact::RotatingToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {OAUTH_TOKEN}"),
        )]),
        access_expires_at_ms: Some(NOW + 365 * 24 * HOUR),
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    })
}

/// A Gemini CLI login: Code Assist's free quota API serves it.
fn gemini_account(name: &str) -> ScheduledAccount {
    scheduled(AccountRef {
        account_id: format!("gemini:{name}"),
        agent: AgentSoftware::Gemini,
        account_name: name.to_string(),
        limit_provider: LimitProvider::GoogleCodeAssist,
        credential_kind: Some(CredentialKindFact::RotatingToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {GEMINI_TOKEN}"),
        )]),
        access_expires_at_ms: Some(NOW + 365 * 24 * HOUR),
        oauth_scopes: None,
        google_cloud_project: None,
        browser_profile: None,
    })
}

/// A Claude setup-token account: only the probe serves it.
fn setup_account(name: &str) -> ScheduledAccount {
    scheduled(AccountRef {
        account_id: format!("claude:{name}"),
        agent: AgentSoftware::Claude,
        account_name: name.to_string(),
        limit_provider: LimitProvider::Anthropic,
        credential_kind: Some(CredentialKindFact::LongLivedIssuedToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {}", setup_token(name)),
        )]),
        access_expires_at_ms: None,
        oauth_scopes: Some(vec!["user:inference".into()]),
        google_cloud_project: None,
        browser_profile: None,
    })
}

/// Settings a test can change between ticks.
#[derive(Clone)]
struct Settings(Arc<Mutex<AccountLimitsSettings>>);

impl Settings {
    fn new(settings: AccountLimitsSettings) -> Self {
        Self(Arc::new(Mutex::new(settings)))
    }

    fn update(&self, change: impl FnOnce(&mut AccountLimitsSettings)) {
        change(&mut self.0.lock().unwrap());
    }

    fn source(&self) -> Arc<dyn SettingsSource> {
        let settings = self.0.clone();
        Arc::new(move || Ok(settings.lock().unwrap().clone()))
    }
}

/// Defaults (refresh off, the trigger on) with the probe of a device of
/// `class`.
fn settings_of(class: DeviceClass) -> AccountLimitsSettings {
    AccountLimitsSettings {
        probe: ProbeSettings::for_class(class),
        ..AccountLimitsSettings::default()
    }
}

/// A fixture provider, a daemon database, a clock.
struct Harness {
    _dir: tempfile::TempDir,
    database: Arc<Database>,
    clock: Arc<ManualClock>,
    provider: AppState,
    url: String,
    _task: tokio::task::JoinHandle<()>,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("create and migrate the daemon database"),
        );
        let provider = AppState::new(ServerConfig::default());
        let (address, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            provider.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self {
            _dir: dir,
            database,
            clock: Arc::new(ManualClock::new(NOW)),
            provider,
            url: format!("http://{address}"),
            _task: task,
        }
    }

    /// Script the Messages API: each listed setup account answers 200 with a
    /// 5-hour window at `used` (0-1) and a weekly one, resetting after the
    /// clock's now; calls are counted under the account's name.
    fn script_probe(&self, accounts: &[&str], used: f64) {
        let now_secs = self.clock_ms() / 1000;
        let mut script = InferenceScript::default();
        for name in accounts {
            script.by_credential.insert(
                setup_token(name),
                InferenceReply::ok(unified_headers(&[
                    UnifiedWindow {
                        label: "5h",
                        utilization: used,
                        reset_unix_secs: now_secs + 3 * 3600,
                        status: "allowed",
                    },
                    UnifiedWindow {
                        label: "7d",
                        utilization: 0.2,
                        reset_unix_secs: now_secs + 4 * 24 * 3600,
                        status: "allowed",
                    },
                ]))
                .for_account(name),
            );
        }
        self.provider.set_inference_script(script);
    }

    fn clock_ms(&self) -> i64 {
        use ah_rest_server::account_limits::scheduler::SchedulerClock as _;
        self.clock.now_ms()
    }

    fn advance(&self, by: i64) {
        self.clock.advance(Duration::from_millis(u64::try_from(by).expect("forward")));
    }

    /// The probes each account sent, by account.
    fn probes_of(&self, name: &str) -> usize {
        self.provider
            .messages_requests()
            .iter()
            .filter(|request| request.account == name)
            .count()
    }

    /// Record a fresh `proxy_header` reading of `account_id` at the clock's
    /// now, as the proxy records an account's own traffic.
    async fn record_proxy_reading(&self, account_id: &str) {
        let now = self.clock_ms();
        let observed = ah_account_limits::ObservedAccount {
            account_id: account_id.to_string(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
        };
        let headers = unified_headers(&[UnifiedWindow {
            label: "5h",
            utilization: 0.4,
            reset_unix_secs: now / 1000 + 3 * 3600,
            status: "allowed",
        }]);
        let store = AccountLimitStore::new(self.database.pool());
        for window in ah_account_limits::parse_limit_headers(LimitProvider::Anthropic, headers, now)
        {
            store
                .record_observation(
                    DEFAULT_TENANT_ID,
                    &window.into_observation(&observed, DEVICE, now),
                    None,
                    now,
                )
                .await
                .expect("record the proxy reading");
        }
    }

    fn usage_calls(&self) -> u64 {
        self.provider.usage_calls().get("anthropic").copied().unwrap_or(0)
    }

    fn scheduler(
        &self,
        settings: Arc<dyn SettingsSource>,
        accounts: Vec<ScheduledAccount>,
        collectors: Vec<Arc<dyn AccountLimitCollector>>,
    ) -> AccountLimitsScheduler {
        AccountLimitsScheduler::new(SchedulerDeps {
            database: self.database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.into(),
            settings,
            accounts: Arc::new(FixedAccounts(accounts)),
            sessions: Arc::new(DatabaseSessionActivity::new(
                self.database.clone(),
                DEFAULT_TENANT_ID,
            )),
            collectors,
            clock: self.clock.clone(),
            jitter: Arc::new(FixedJitter(0.0)),
        })
    }

    /// The production collectors against the fixture provider.
    fn collectors(&self) -> Vec<Arc<dyn AccountLimitCollector>> {
        vec![
            Arc::new(AnthropicOauthUsageCollector::with_base_url(&self.url)),
            Arc::new(AnthropicUnifiedProbeCollector::with_base_url(&self.url)),
        ]
    }

    async fn windows_of(&self, account_id: &str) -> Vec<(String, LimitSource, i64)> {
        AccountLimitStore::new(self.database.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
            .await
            .expect("read the windows")
            .into_iter()
            .map(|row| {
                (
                    row.values.window_kind.as_str().to_string(),
                    row.values.source,
                    row.values.observed_at_ms,
                )
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// With `refresh-enabled` off (the default), a never-read OAuth account is
/// refreshed on the first tick through the free usage API, a fresh one is
/// not called again, and a reading that turned stale is refreshed once
/// more; a setup-token account is not probed on a production device. With
/// `auto-refresh` off nothing is called (negative control).
#[tokio::test]
async fn test_stale_readings_trigger_a_quota_free_refresh_without_refresh_enabled() {
    let harness = Harness::new().await;
    harness.script_probe(&["setup-a"], 0.3);
    let settings = Settings::new(settings_of(DeviceClass::Production));
    let scheduler = harness.scheduler(
        settings.source(),
        vec![oauth_account("oauth-a"), setup_account("setup-a")],
        harness.collectors(),
    );

    let report = scheduler.tick().await;
    assert!(!report.enabled, "the adaptive schedule stays off");
    assert_eq!(report.calls, 0, "no scheduled call");
    assert_eq!(report.stale_calls, 1, "{report:?}");
    assert_eq!(harness.usage_calls(), 1, "the never-read OAuth account");
    assert_eq!(
        harness.probes_of("setup-a"),
        0,
        "no unattended probe in production"
    );
    let read = harness.windows_of("claude:oauth-a").await;
    assert!(
        read.iter()
            .all(|(_, source, at)| *source == LimitSource::ProviderApi && *at == NOW),
        "{read:?}"
    );
    let state = AccountLimitStore::new(harness.database.pool())
        .collector_state(DEFAULT_TENANT_ID, "claude:oauth-a", "anthropic.oauth_usage")
        .await
        .expect("state")
        .expect("a row");
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));

    // Fresh: nothing, now and ten minutes later.
    assert_eq!(scheduler.tick().await.stale_calls, 0);
    harness.advance(10 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 0, "still fresh");
    assert_eq!(harness.usage_calls(), 1);

    // Forty minutes in, the proxy records the account's own traffic: the
    // API's last try is older than `auto-refresh-after`, but the account
    // reads fresh, so nothing is called.
    harness.advance(30 * MINUTE);
    harness.record_proxy_reading("claude:oauth-a").await;
    assert_eq!(
        scheduler.tick().await.stale_calls,
        0,
        "a fresh passive reading"
    );
    assert_eq!(harness.usage_calls(), 1);

    // Past every reading's freshness budget (twice the 30-minute interval):
    // the "(stale)" a surface shows triggers one more call.
    harness.advance(61 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 1);
    assert_eq!(harness.usage_calls(), 2);
    assert_eq!(scheduler.tick().await.stale_calls, 0, "fresh again");

    // Negative control: the trigger off, the account stale for hours.
    settings.update(|settings| settings.auto_refresh = false);
    harness.advance(5 * HOUR);
    for _ in 0..3 {
        assert_eq!(scheduler.tick().await.stale_calls, 0);
    }
    assert_eq!(harness.usage_calls(), 2, "no call with auto-refresh off");
    assert_eq!(harness.probes_of("setup-a"), 0);
}

/// The Gemini leg of
/// `test_stale_readings_trigger_a_quota_free_refresh_without_refresh_enabled`:
/// with `refresh-enabled` off, a never-read Gemini CLI login is refreshed on
/// the first tick through Code Assist's free `retrieveUserQuota` (after
/// `loadCodeAssist` names its project), a fresh one is not called again, a
/// reading that turned stale is refreshed once more, and with `auto-refresh`
/// off nothing is called (negative control).
#[tokio::test]
async fn test_stale_gemini_readings_trigger_a_quota_free_refresh_without_refresh_enabled() {
    let harness = Harness::new().await;
    let settings = Settings::new(settings_of(DeviceClass::Production));
    let scheduler = harness.scheduler(
        settings.source(),
        vec![gemini_account("gemini-a")],
        vec![Arc::new(GoogleCodeAssistQuotaCollector::with_base_url(
            &harness.url,
        ))],
    );
    let quota_calls = || harness.provider.usage_calls().get("gemini").copied().unwrap_or(0);

    let report = scheduler.tick().await;
    assert!(!report.enabled, "the adaptive schedule stays off");
    assert_eq!(report.calls, 0, "no scheduled call");
    assert_eq!(report.stale_calls, 1, "{report:?}");
    assert_eq!(quota_calls(), 1, "the never-read Gemini account");
    let read = harness.windows_of("gemini:gemini-a").await;
    assert!(!read.is_empty(), "the quota buckets are stored");
    assert!(
        read.iter()
            .all(|(_, source, at)| *source == LimitSource::ProviderApi && *at == NOW),
        "{read:?}"
    );
    let state = AccountLimitStore::new(harness.database.pool())
        .collector_state(
            DEFAULT_TENANT_ID,
            "gemini:gemini-a",
            "google_code_assist.retrieve_user_quota",
        )
        .await
        .expect("state")
        .expect("a row");
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));

    // Fresh: nothing, now and ten minutes later.
    assert_eq!(scheduler.tick().await.stale_calls, 0);
    harness.advance(10 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 0, "still fresh");
    assert_eq!(quota_calls(), 1);

    // Past the reading's freshness budget: one more call.
    harness.advance(61 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 1);
    assert_eq!(quota_calls(), 2);
    assert_eq!(scheduler.tick().await.stale_calls, 0, "fresh again");

    // Negative control: the trigger off, the account stale for hours.
    settings.update(|settings| settings.auto_refresh = false);
    harness.advance(5 * HOUR);
    for _ in 0..3 {
        assert_eq!(scheduler.tick().await.stale_calls, 0);
    }
    assert_eq!(quota_calls(), 2, "no call with auto-refresh off");
}

/// A path that cannot serve the account is not called again every tick:
/// after the usage API answers 403 (`no_usage_scope`, which neither stops nor
/// backs off the collector), the stale account is tried again only once
/// `auto-refresh-after` has passed.
#[tokio::test]
async fn test_a_failing_quota_free_path_is_not_retried_every_tick() {
    let harness = Harness::new().await;
    harness
        .provider
        .set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
            ah_cred_test_server::usage::UsageFixture::Anthropic,
            ah_cred_test_server::usage::UsageReply::forbidden(),
        ));
    let settings = Settings::new(settings_of(DeviceClass::Production));
    let scheduler = harness.scheduler(
        settings.source(),
        vec![oauth_account("oauth-a")],
        harness.collectors(),
    );
    assert_eq!(scheduler.tick().await.stale_calls, 1);
    for _ in 0..5 {
        harness.advance(MINUTE);
        assert_eq!(scheduler.tick().await.stale_calls, 0);
    }
    assert_eq!(harness.usage_calls(), 1, "one try per auto-refresh-after");
    harness.advance(15 * MINUTE);
    assert_eq!(
        scheduler.tick().await.stale_calls,
        1,
        "tried again after 15 minutes"
    );
    assert_eq!(harness.usage_calls(), 2);
}

/// On a development device a stale setup-token account is probed through
/// the Messages API: one request of one output token, whose unified headers
/// are recorded as `proxy_header` windows. The bounds hold: no probe while
/// fresh or within `probe.stale-after`; at most `probe.max-per-day`
/// unattended probes per rolling day across accounts; never for an excluded
/// account or one whose credential the registry reports unhealthy; never
/// again after a 401 until the credential changes; none with
/// `probe.enabled` off (negative control).
#[tokio::test]
async fn test_setup_token_probe_is_gated_throttled_and_bounded() {
    let harness = Harness::new().await;
    harness.script_probe(&["setup-a", "setup-b", "setup-c", "setup-d"], 0.42);
    let settings = Settings::new(settings_of(DeviceClass::Development));
    settings.update(|settings| {
        settings.probe.max_per_day = 2;
        settings.probe.exclude_accounts = vec!["setup-c".into()];
    });
    let mut unhealthy = setup_account("setup-b");
    unhealthy.credential_unusable = Some(CREDENTIAL_UNHEALTHY);
    let scheduler = harness.scheduler(
        settings.source(),
        vec![
            setup_account("setup-a"),
            unhealthy,
            setup_account("setup-c"),
            setup_account("setup-d"),
        ],
        harness.collectors(),
    );

    let report = scheduler.tick().await;
    assert_eq!(report.probes, 2, "{report:?}");
    assert_eq!(harness.probes_of("setup-a"), 1);
    assert_eq!(harness.probes_of("setup-d"), 1);
    assert_eq!(
        harness.probes_of("setup-b"),
        0,
        "an unhealthy credential is never probed"
    );
    assert_eq!(
        harness.probes_of("setup-c"),
        0,
        "an excluded account is never probed"
    );
    for request in harness.provider.messages_requests() {
        assert_eq!(request.max_tokens, Some(1), "{request:?}");
        assert_eq!(request.messages, Some(1), "{request:?}");
    }
    let mut read = harness.windows_of("claude:setup-a").await;
    read.sort();
    assert_eq!(
        read,
        vec![
            ("rolling_5h".to_string(), LimitSource::ProxyHeader, NOW),
            ("weekly".to_string(), LimitSource::ProxyHeader, NOW),
        ]
    );
    assert_eq!(scheduler.probe_runs_today(NOW), 2);

    // Fresh: nothing.
    assert_eq!(scheduler.tick().await.probes, 0);
    harness.advance(40 * MINUTE);
    assert_eq!(scheduler.tick().await.probes, 0, "fresh");

    // Stale (past the 4-hour budget of an idle account) but within a
    // `stale-after` of 6 hours: nothing.
    // (The daily bound is lifted for this step, so it is the threshold that
    // holds the probe back.)
    settings.update(|settings| {
        settings.probe.stale_after = Duration::from_secs(6 * 3600);
        settings.probe.max_per_day = 48;
    });
    harness.advance(4 * HOUR + 20 * MINUTE);
    assert_eq!(scheduler.tick().await.probes, 0, "within stale-after");
    settings.update(|settings| settings.probe.max_per_day = 2);

    // Past stale-after too, but the day's two probes are spent.
    harness.advance(HOUR + 30 * MINUTE);
    assert_eq!(scheduler.tick().await.probes, 0, "max-per-day holds");
    assert_eq!(harness.provider.messages_requests().len(), 2);

    // A day after the first probes, two more.
    harness.advance(22 * HOUR);
    assert_eq!(scheduler.tick().await.probes, 2);
    assert_eq!(harness.probes_of("setup-a"), 2);
    assert_eq!(harness.probes_of("setup-d"), 2);

    // A 401 stops the probe for the account; the other is still probed.
    let mut script = InferenceScript::default();
    script.by_credential.insert(
        setup_token("setup-a"),
        InferenceReply {
            status: 401,
            headers: Vec::new(),
            account: Some("setup-a".into()),
            body: None,
        },
    );
    harness.provider.set_inference_script(script);
    settings.update(|settings| settings.probe.max_per_day = 48);
    harness.advance(25 * HOUR);
    scheduler.tick().await;
    assert_eq!(harness.probes_of("setup-a"), 1, "the refused probe");
    let state = AccountLimitStore::new(harness.database.pool())
        .collector_state(
            DEFAULT_TENANT_ID,
            "claude:setup-a",
            "anthropic.unified_probe",
        )
        .await
        .expect("state")
        .expect("a row");
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Invalid));
    harness.advance(25 * HOUR);
    scheduler.tick().await;
    assert_eq!(
        harness.probes_of("setup-a"),
        1,
        "stopped until the credential changes"
    );

    // The staleness trigger off: the adaptive schedule alone never probes
    // (the probe is not one of its collectors).
    settings.update(|settings| {
        settings.auto_refresh = false;
        settings.refresh_enabled = true;
    });
    harness.advance(25 * HOUR);
    assert_eq!(
        scheduler.tick().await.probes,
        0,
        "no probe without auto-refresh"
    );
    settings.update(|settings| {
        settings.auto_refresh = true;
        settings.refresh_enabled = false;
    });

    // Negative control: probes off; every account stale for days.
    harness.script_probe(&["setup-d"], 0.5);
    settings.update(|settings| settings.probe.enabled = false);
    for _ in 0..3 {
        harness.advance(25 * HOUR);
        assert_eq!(scheduler.tick().await.probes, 0);
    }
    assert!(
        harness.provider.messages_requests().is_empty(),
        "no probe with enabled off"
    );
}

/// An explicit refresh (`ah credentials status --refresh`, the refresh
/// POSTs) probes a setup-token account even where unattended probes are
/// off, but once per `probe.min-interval`: within it the refresh is refused
/// with `backoff` and the detail `probe_min_interval`, with no request. An
/// excluded account is refused `no_collector` (`probe_excluded`), an
/// unhealthy one `credential_unavailable` (`credential_unhealthy`). An
/// OAuth account's refresh reads the free usage API and never probes.
#[tokio::test]
async fn test_manual_refresh_probes_a_setup_token_account_within_its_bounds() {
    let harness = Harness::new().await;
    harness.script_probe(&["setup-a"], 0.25);
    let settings = Settings::new(AccountLimitsSettings {
        auto_refresh: false,
        ..settings_of(DeviceClass::Production)
    });
    settings.update(|settings| settings.probe.exclude_accounts = vec!["claude:setup-x".into()]);
    let mut unhealthy = setup_account("setup-u");
    unhealthy.credential_unusable = Some(CREDENTIAL_UNHEALTHY);
    let scheduler = harness.scheduler(
        settings.source(),
        vec![
            setup_account("setup-a"),
            setup_account("setup-x"),
            unhealthy,
            oauth_account("oauth-a"),
        ],
        harness.collectors(),
    );
    assert!(
        !settings.0.lock().unwrap().probe.enabled,
        "unattended probes are off"
    );

    assert_eq!(
        scheduler.refresh_account("claude:setup-a").await,
        ManualRefreshOutcome::Called {
            collector: "anthropic.unified_probe",
            outcome: CollectorOutcome::Ok,
            windows: 2,
        }
    );
    assert_eq!(harness.probes_of("setup-a"), 1);
    assert_eq!(
        scheduler.probe_runs_today(NOW),
        1,
        "counted in the day's total"
    );

    harness.advance(30 * MINUTE);
    let refused = scheduler.refresh_account("claude:setup-a").await;
    assert_eq!(
        refused,
        ManualRefreshOutcome::Refused(RefreshRefusal::ProbeThrottled {
            until_ms: NOW + HOUR
        })
    );
    let ManualRefreshOutcome::Refused(refusal) = refused else {
        unreachable!()
    };
    assert_eq!(refusal.code(), "backoff");
    assert_eq!(refusal.detail(), Some("probe_min_interval"));
    assert_eq!(refusal.until_ms(), Some(NOW + HOUR));
    assert_eq!(
        harness.probes_of("setup-a"),
        1,
        "no request within the interval"
    );

    harness.advance(30 * MINUTE);
    assert!(matches!(
        scheduler.refresh_account("claude:setup-a").await,
        ManualRefreshOutcome::Called { .. }
    ));
    assert_eq!(
        harness.probes_of("setup-a"),
        2,
        "allowed again after the interval"
    );

    let excluded = scheduler.refresh_account("claude:setup-x").await;
    assert_eq!(
        excluded,
        ManualRefreshOutcome::Refused(RefreshRefusal::ProbeExcluded)
    );
    let ManualRefreshOutcome::Refused(refusal) = excluded else {
        unreachable!()
    };
    assert_eq!(
        (refusal.code(), refusal.detail()),
        ("no_collector", Some("probe_excluded"))
    );
    let unhealthy = scheduler.refresh_account("claude:setup-u").await;
    assert_eq!(
        unhealthy,
        ManualRefreshOutcome::Refused(RefreshRefusal::CredentialUnavailable {
            reason: CREDENTIAL_UNHEALTHY
        })
    );

    assert_eq!(
        scheduler.refresh_account("claude:oauth-a").await,
        ManualRefreshOutcome::Called {
            collector: "anthropic.oauth_usage",
            outcome: CollectorOutcome::Ok,
            // Five windows; the 5-hour-limit marker the body also carries
            // (AL48) is recorded but is no window, so it is not counted.
            windows: 5,
        }
    );
    assert_eq!(
        harness.provider.messages_requests().len(),
        2,
        "only setup-a's probes"
    );
}

/// Holds its call open until released.
struct GatedCollector {
    gate: tokio::sync::Semaphore,
    entered: tokio::sync::Notify,
}

#[async_trait]
impl AccountLimitCollector for GatedCollector {
    fn id(&self) -> CollectorId {
        CollectorId("fixture.gated")
    }
    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }
    fn supports(&self, _account: &AccountRef) -> bool {
        true
    }
    fn host(&self, _account: &AccountRef) -> String {
        "gated.example.com".into()
    }
    async fn collect(
        &self,
        _account: &AccountRef,
        _ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        self.entered.notify_one();
        let _permit = self.gate.acquire().await.map_err(|_| CollectError::transport("closed"))?;
        Err(CollectError::transport("fixture"))
    }
}

/// While a stale reading's refresh runs, the scheduler lists it in flight
/// (the account, the collector, the trigger `stale`), `ManualRefresh`
/// serves it as the account's `refreshing`, and the SSE feed carries
/// `refresh_started` and `refresh_finished` with `trigger: stale`; once it
/// ends, nothing is in flight.
#[tokio::test]
async fn test_in_flight_refreshes_are_marked_while_they_run() {
    let harness = Harness::new().await;
    let collector = Arc::new(GatedCollector {
        gate: tokio::sync::Semaphore::new(0),
        entered: tokio::sync::Notify::new(),
    });
    let settings = Settings::new(settings_of(DeviceClass::Production));
    let scheduler = Arc::new(harness.scheduler(
        settings.source(),
        vec![oauth_account("oauth-a")],
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    let mut events = manual.subscribe().expect("the event stream");
    manual.install(scheduler.clone());
    let mut activity = scheduler.subscribe_activity();

    let tick = tokio::spawn({
        let scheduler = scheduler.clone();
        async move { scheduler.tick().await }
    });
    tokio::time::timeout(Duration::from_secs(30), collector.entered.notified())
        .await
        .expect("the refresh runs");

    let running = scheduler.in_flight();
    assert_eq!(running.len(), 1, "{running:?}");
    assert_eq!(running[0].account_id, "claude:oauth-a");
    assert_eq!(running[0].collector, "fixture.gated");
    assert_eq!(running[0].trigger, RefreshTrigger::Stale);
    assert_eq!(running[0].started_at_ms, NOW);
    let refreshing = manual.refreshing();
    let marked = refreshing.get("claude:oauth-a").expect("served as refreshing");
    assert_eq!(marked.trigger, "stale");
    assert_eq!(marked.collector.as_deref(), Some("fixture.gated"));
    assert_eq!(marked.started_at_ms, NOW);

    collector.gate.add_permits(1);
    let report = tokio::time::timeout(Duration::from_secs(30), tick)
        .await
        .expect("the tick ends")
        .expect("no panic");
    assert_eq!(report.stale_calls, 1);
    assert!(
        scheduler.in_flight().is_empty(),
        "nothing in flight after it ends"
    );
    assert!(manual.refreshing().is_empty());

    match activity.recv().await.expect("started") {
        RefreshActivity::Started { refresh, .. } => {
            assert_eq!(refresh.trigger, RefreshTrigger::Stale)
        }
        other => panic!("{other:?}"),
    }
    match activity.recv().await.expect("finished") {
        RefreshActivity::Finished { outcome, .. } => assert_eq!(outcome, "error"),
        other => panic!("{other:?}"),
    }
    let mut seen = Vec::new();
    while seen.len() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv())
            .await
            .expect("an SSE event")
            .expect("received");
        seen.push(event);
    }
    match (&seen[0], &seen[1]) {
        (RefreshEvent::Started(started), RefreshEvent::Finished(finished)) => {
            assert_eq!(started.trigger.as_deref(), Some("stale"));
            assert_eq!(started.account_id, "claude:oauth-a");
            assert!(started.refresh_id.starts_with("unattended-"), "{started:?}");
            assert_eq!(finished.refresh_id, started.refresh_id);
            assert_eq!(finished.trigger.as_deref(), Some("stale"));
            assert_eq!(finished.outcome, "error");
            assert_eq!(finished.collector.as_deref(), Some("fixture.gated"));
        }
        other => panic!("{other:?}"),
    }
}

/// An operator's refresh is timed by the scheduler's clock, as the
/// unattended runs are: its `refresh_started` and `refresh_finished` and
/// the `refreshing` mark served while it waits carry the injected clock's
/// time, never the wall clock's, so a surface that compares the two (the
/// earliest start per account) never mixes clocks.
#[tokio::test]
async fn test_a_manual_refresh_is_timed_by_the_scheduler_clock() {
    let harness = Harness::new().await;
    // A clock far from the wall clock, so a wall-clock time cannot pass.
    harness.advance(10 * 365 * 24 * HOUR);
    let at = harness.clock_ms();
    let collector = Arc::new(GatedCollector {
        gate: tokio::sync::Semaphore::new(0),
        entered: tokio::sync::Notify::new(),
    });
    let mut settings = settings_of(DeviceClass::Production);
    settings.auto_refresh = false;
    let scheduler = Arc::new(harness.scheduler(
        Settings::new(settings).source(),
        vec![oauth_account("oauth-a")],
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    let mut events = manual.subscribe().expect("the event stream");
    manual.install(scheduler.clone());

    manual
        .refresh_account("claude:oauth-a", Default::default())
        .await
        .expect("the refresh is accepted");
    let marked = manual.refreshing();
    assert_eq!(
        marked.get("claude:oauth-a").map(|mark| mark.started_at_ms),
        Some(at),
        "the accepted refresh is marked at the scheduler's now: {marked:?}"
    );
    tokio::time::timeout(Duration::from_secs(30), collector.entered.notified())
        .await
        .expect("the refresh runs");
    assert_eq!(
        manual.refreshing().get("claude:oauth-a").map(|mark| mark.started_at_ms),
        Some(at)
    );
    collector.gate.add_permits(1);
    let mut seen = Vec::new();
    while seen.len() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv())
            .await
            .expect("an SSE event")
            .expect("received");
        seen.push(event);
    }
    match (&seen[0], &seen[1]) {
        (RefreshEvent::Started(started), RefreshEvent::Finished(finished)) => {
            assert_eq!(started.now_ms, at, "{started:?}");
            assert_eq!(finished.now_ms, at, "{finished:?}");
            assert_eq!(
                started.trigger, None,
                "an operator's refresh names no trigger"
            );
        }
        other => panic!("{other:?}"),
    }
}
