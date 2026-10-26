// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fallback chain of an active refresh, its record, and the breakage
//! reports of a fallback taken (`specs/Account-Limits-Dashboard.md` § "The
//! fallback chain of an active refresh"; milestone AL26
//! "AL-FALLBACK-TELEMETRY" of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every test drives the real `AccountLimitsScheduler` over the real store
//! and a real SQLite daemon database in a temporary directory, with an
//! injected clock. The primary path is the production Anthropic usage
//! collector (`anthropic.oauth_usage`) and, for setup-token accounts, the
//! production probe (`anthropic.unified_probe`).
//!
//! # Mocks
//!
//! * `ah-cred-test-server` replaces `api.anthropic.com`: its usage fixture
//!   answers `/api/oauth/usage` with scripted statuses (a 503, a body) and
//!   its inference fixture answers the probe's `/v1/messages` with scripted
//!   unified headers. Tests must never call a real provider (no real
//!   accounts in CI, external determinism, and a probe spends quota).
//! * `PageFallback` (`common/exercise_fixtures.rs`) stands in for `ah-cli`'s browser collector
//!   (`browser_page_collector.rs`), and `ScriptedFallback`
//!   (`common/exercise_fixtures.rs`, justified there) for its agent-screen
//!   collector: those live in `ah-cli`, which this crate cannot depend on,
//!   and their real browser and real agent runs are `ah-cli`'s e2e tests
//!   (AL13, AL19). Both read invented captures through the production
//!   parsers (`read_page` over the `ah-cred-test-server` claude.ai body;
//!   `read_screen` over the AL19 fixture agent's `/usage` screen), so the
//!   windows, the variants and a drift are the parsers' own.
//! * `HeldUsageApi` wraps the production usage collector unchanged and only
//!   holds its first call open until the test lets it go, so that a second
//!   refresh of the same account deterministically queues behind it on the
//!   per-host lock (the fixture server answers at once, and a race left to
//!   timing would pass or fail by luck). The call itself is the production
//!   collector's, against the fixture.
//! * `RecordingOutbox` stands in for the daemon's BI5b outbox behind an open
//!   consent gate: the gate and the outbox are the Breakage Ingestion API's
//!   and are exercised for real in `account_limits_breakage.rs` (AL22).
//!   Here the subject is which events the chain produces; each one is
//!   still checked by the contract's own parser (`from_json_bytes`).
//!
//! Account names and tokens are invented (`work-a`, `setup-a`, marker
//! strings).

#[path = "common/exercise_fixtures.rs"]
mod exercise_fixtures;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    AnthropicUnifiedProbeCollector, CollectorOutcome, CollectorRank, LimitProvider, LimitSource,
    model::CredentialKindFact,
};
use ah_breakage_report::BreakageEvent;
use ah_breakage_report::client::SubsystemFilter;
use ah_config_types::account_limits::{AccountLimitsSettings, DeviceClass, ProbeSettings};
use ah_cred_test_server::inference::{
    InferenceReply, InferenceScript, UnifiedWindow, unified_headers,
};
use ah_cred_test_server::usage::UsageReply;
use ah_credentials::AgentSoftware;
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database};
use ah_rest_server::account_limits::breakage::{BreakageOutbox, REPORT_FALLBACK_TAKEN};
use ah_rest_server::account_limits::manual::{ManualRefresh, RefreshEvent};
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, AccountSource, DatabaseSessionActivity, FixedJitter, LastRefresh,
    ManualClock, ManualRefreshOutcome, RefreshActivity, RefreshRefusal, RefreshTrigger,
    ScheduledAccount, SchedulerClock as _, SchedulerDeps,
};
use ah_rest_server::account_limits::settings::SettingsSource;
use async_trait::async_trait;
use exercise_fixtures::{FallbackScreen, PageFallback, ScriptedFallback, UsageProvider};
use serde_json::json;

/// 2025-10-20: before every reset the fixtures name.
const NOW: i64 = 1_761_000_000_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DEVICE: &str = "dev-al26-fallback-chain";
const ACCOUNT: &str = "claude:work-a";
const SETUP_ACCOUNT: &str = "claude:setup-a";
const OAUTH_TOKEN: &str = "sk-ant-oat01-AL26MARKER-oauth-login-41c7";
const SETUP_TOKEN: &str = "sk-ant-oat01-AL26MARKER-setup-token-9e02";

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
fn oauth_account() -> ScheduledAccount {
    scheduled(AccountRef {
        account_id: ACCOUNT.to_string(),
        agent: AgentSoftware::Claude,
        account_name: "work-a".to_string(),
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

/// A Claude setup-token account: no usage API; the page, then the probe.
fn setup_account() -> ScheduledAccount {
    scheduled(AccountRef {
        account_id: SETUP_ACCOUNT.to_string(),
        agent: AgentSoftware::Claude,
        account_name: "setup-a".to_string(),
        limit_provider: LimitProvider::Anthropic,
        credential_kind: Some(CredentialKindFact::LongLivedIssuedToken),
        headers: AccountHeaders::new([(
            "authorization".to_string(),
            format!("Bearer {SETUP_TOKEN}"),
        )]),
        access_expires_at_ms: None,
        oauth_scopes: Some(vec!["user:inference".into()]),
        google_cloud_project: None,
        browser_profile: None,
    })
}

/// The agent screen of the AL19 fixture agent, reading a valid `/usage`.
fn screen_fallback(account_id: &str) -> Arc<ScriptedFallback> {
    Arc::new(ScriptedFallback::new(
        "agent_screen",
        CollectorRank::AgentScreen,
        account_id,
        FallbackScreen::Usage {
            session: 40.0,
            week: 15.0,
            session_reset_ms: NOW + 3 * HOUR,
            week_reset_ms: NOW + 4 * 24 * HOUR,
        },
    ))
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

/// The usage endpoint's 503.
fn unavailable() -> UsageReply {
    UsageReply {
        status: 503,
        ..UsageReply::json(json!({"error": {"type": "overloaded_error",
            "message": "Fixture usage endpoint unavailable."}}))
    }
}

/// Settings a test can change between ticks.
#[derive(Clone)]
struct Settings(Arc<Mutex<AccountLimitsSettings>>);

impl Settings {
    /// Unattended refresh off, the trigger on, both opt-in fallbacks on, the
    /// probe of a device of `class`.
    fn new(class: DeviceClass) -> Self {
        Self(Arc::new(Mutex::new(AccountLimitsSettings {
            browser_enabled: true,
            agent_screen_enabled: true,
            probe: ProbeSettings::for_class(class),
            ..AccountLimitsSettings::default()
        })))
    }

    fn source(&self) -> Arc<dyn SettingsSource> {
        let settings = self.0.clone();
        Arc::new(move || Ok(settings.lock().unwrap().clone()))
    }
}

struct World {
    _dir: tempfile::TempDir,
    database: Arc<Database>,
    clock: Arc<ManualClock>,
    provider: UsageProvider,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("create and migrate the daemon database"),
        );
        let provider = UsageProvider::start().await;
        provider.answer(31.0, 12.0, NOW + 3 * HOUR, NOW + 4 * 24 * HOUR);
        Self {
            _dir: dir,
            database,
            clock: Arc::new(ManualClock::new(NOW)),
            provider,
        }
    }

    fn scheduler(
        &self,
        settings: &Settings,
        accounts: Vec<ScheduledAccount>,
        fallbacks: Vec<Arc<dyn AccountLimitCollector>>,
    ) -> AccountLimitsScheduler {
        let primary: Arc<dyn AccountLimitCollector> = Arc::new(
            AnthropicOauthUsageCollector::with_base_url(&self.provider.url),
        );
        self.scheduler_over(settings, accounts, primary, fallbacks)
    }

    /// [`Self::scheduler`] with `primary` as the usage-API collector.
    fn scheduler_over(
        &self,
        settings: &Settings,
        accounts: Vec<ScheduledAccount>,
        primary: Arc<dyn AccountLimitCollector>,
        fallbacks: Vec<Arc<dyn AccountLimitCollector>>,
    ) -> AccountLimitsScheduler {
        let mut collectors: Vec<Arc<dyn AccountLimitCollector>> = vec![
            primary,
            Arc::new(AnthropicUnifiedProbeCollector::with_base_url(
                &self.provider.url,
            )),
        ];
        collectors.extend(fallbacks);
        AccountLimitsScheduler::new(SchedulerDeps {
            database: self.database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.into(),
            settings: settings.source(),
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

    fn advance(&self, by: i64) {
        self.clock.advance(Duration::from_millis(u64::try_from(by).expect("forward")));
    }

    /// Script the probe's Messages API for the setup account.
    fn script_probe(&self) {
        let now_secs = self.clock.now_ms() / 1000;
        let mut script = InferenceScript::default();
        script.by_credential.insert(
            SETUP_TOKEN.to_string(),
            InferenceReply::ok(unified_headers(&[
                UnifiedWindow {
                    label: "5h",
                    utilization: 0.3,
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
            .for_account("setup-a"),
        );
        self.provider.state.set_inference_script(script);
    }

    fn probes(&self) -> usize {
        self.provider.state.messages_requests().len()
    }

    /// The sources of the account's latest windows.
    async fn sources_of(&self, account_id: &str) -> Vec<LimitSource> {
        AccountLimitStore::new(self.database.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
            .await
            .expect("read the windows")
            .into_iter()
            .map(|row| row.values.source)
            .collect()
    }

    async fn state_of(
        &self,
        account_id: &str,
        collector: &str,
    ) -> Option<ah_local_db::CollectorStateRow> {
        AccountLimitStore::new(self.database.pool())
            .collector_state(DEFAULT_TENANT_ID, account_id, collector)
            .await
            .expect("read the state")
    }
}

/// `(collector, outcome, called)` of each attempt of `record`.
fn attempts(record: &LastRefresh) -> Vec<(&'static str, &'static str, bool)> {
    record
        .attempts
        .iter()
        .map(|attempt| (attempt.collector, attempt.outcome, attempt.called))
        .collect()
}

/// The activity events received so far, as `(kind, collector, outcome)`.
fn drain(
    activity: &mut tokio::sync::broadcast::Receiver<RefreshActivity>,
) -> Vec<(&'static str, String, String)> {
    let mut seen = Vec::new();
    while let Ok(event) = activity.try_recv() {
        seen.push(match event {
            RefreshActivity::Started { refresh, .. } => {
                ("started", refresh.collector.to_string(), String::new())
            }
            RefreshActivity::Finished {
                refresh, outcome, ..
            } => (
                "finished",
                refresh.collector.to_string(),
                outcome.to_string(),
            ),
            RefreshActivity::Recorded { last_refresh, .. } => (
                "recorded",
                last_refresh.served_by.unwrap_or("").to_string(),
                last_refresh.outcome().to_string(),
            ),
        });
    }
    seen
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A stale account whose usage API answers 503 is served by the browser page
/// in the same stale turn (AL25 ended the turn there and reached the page a
/// tick later). The record says which path
/// served and what the primary answered, and the activity stream carries
/// each run and then the record. Fresh, nothing more is called; once stale
/// again the failing API passes the turn on again; once the API answers,
/// it alone serves, and the last fallback stays the earlier one. The page's
/// pacing holds on an operator's refresh too.
#[tokio::test]
async fn test_al26_a_failing_usage_api_falls_back_to_the_browser_page_in_the_same_stale_turn() {
    let world = World::new().await;
    world.provider.reply(unavailable());
    let settings = Settings::new(DeviceClass::Production);
    let page = Arc::new(PageFallback::new(&[ACCOUNT]).paced());
    let scheduler = world.scheduler(&settings, vec![oauth_account()], vec![page.clone()]);
    let mut activity = scheduler.subscribe_activity();

    let report = scheduler.tick().await;
    assert_eq!(report.stale_calls, 2, "the API, then the page: {report:?}");
    assert_eq!(world.provider.calls(), 1);
    assert_eq!(page.launches(), 1);
    let sources = world.sources_of(ACCOUNT).await;
    assert!(
        !sources.is_empty() && sources.iter().all(|source| *source == LimitSource::BrowserPage),
        "{sources:?}"
    );
    let api = world.state_of(ACCOUNT, "anthropic.oauth_usage").await.expect("a row");
    assert_eq!(api.last_outcome, Some(CollectorOutcome::Error));
    assert_eq!(api.last_error_code.as_deref(), Some("status_5xx"));
    assert!(
        api.backoff_until_ms.is_some_and(|until| until > NOW),
        "backs off"
    );

    let records = scheduler.refresh_records();
    let (last, fallback) = records.get(ACCOUNT).expect("a record");
    assert_eq!(last.trigger, RefreshTrigger::Stale);
    assert_eq!(
        attempts(last),
        vec![
            ("anthropic.oauth_usage", "error", true),
            ("browser_page", "ok", true)
        ]
    );
    assert_eq!(last.attempts[0].error_code.as_deref(), Some("status_5xx"));
    assert_eq!(last.attempts[1].source, LimitSource::BrowserPage);
    assert_eq!(last.served_by, Some("browser_page"));
    assert!(last.fell_back());
    assert!(last.windows > 0);
    assert_eq!(
        fallback.as_ref(),
        Some(last),
        "the fallback is this refresh"
    );
    assert_eq!(
        drain(&mut activity),
        vec![
            ("started", "anthropic.oauth_usage".into(), String::new()),
            ("finished", "anthropic.oauth_usage".into(), "error".into()),
            ("started", "browser_page".into(), String::new()),
            ("finished", "browser_page".into(), "ok".into()),
            ("recorded", "browser_page".into(), "ok".into()),
        ]
    );

    // An operator's refresh a minute later: the API backs off and the page
    // is paced, so nothing runs and the page is not launched again.
    world.advance(MINUTE);
    match scheduler.refresh_account(ACCOUNT).await {
        ManualRefreshOutcome::Refused(RefreshRefusal::Backoff { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(page.launches(), 1, "the page's pacing holds");

    // Within `auto-refresh-after` of the page's reading: nothing.
    world.advance(9 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 0);
    assert_eq!(world.provider.calls(), 1);

    // Stale again (the failing API's 5-minute backoff is the account's
    // shortest interval, so its budget is the 15-minute minimum), the API
    // still failing: the page serves again, its pacing passed.
    world.advance(6 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 2);
    assert_eq!(page.launches(), 2);
    let first_fallback_at = NOW + 16 * MINUTE;
    assert_eq!(
        scheduler.refresh_records()[ACCOUNT]
            .1
            .as_ref()
            .map(|record| record.finished_at_ms),
        Some(first_fallback_at)
    );

    // Negative control: once the API answers, it alone serves; the page is
    // not run, the last refresh did not fall back, and the last fallback is
    // still the earlier one.
    world.provider.answer(31.0, 12.0, NOW + 5 * HOUR, NOW + 5 * 24 * HOUR);
    world.advance(25 * MINUTE);
    assert_eq!(scheduler.tick().await.stale_calls, 1);
    assert_eq!(page.launches(), 2);
    let records = scheduler.refresh_records();
    let (last, fallback) = &records[ACCOUNT];
    assert_eq!(attempts(last), vec![("anthropic.oauth_usage", "ok", true)]);
    assert!(!last.fell_back());
    assert_eq!(
        fallback.as_ref().map(|record| record.finished_at_ms),
        Some(first_fallback_at)
    );
}

/// When the browser page drifts too, the agent screen serves (source
/// `agent_output`), after the page: the chain's order is the API, the page,
/// the screen. The page's drift is reported through AL22 (one validated
/// `browser_page` event); the API's first 503 is not (the handoff reports a
/// 5xx only at the backoff cap); the fallback taken is handed to the
/// breakage reporting and builds nothing while `REPORT_FALLBACK_TAKEN` is
/// off. Negative control: with the API answering, no fallback runs, nothing
/// is reported and no fallback is handed over.
#[tokio::test]
async fn test_al26_the_chain_reaches_the_agent_screen_and_reports_the_page_drift() {
    for api_fails in [true, false] {
        let world = World::new().await;
        if api_fails {
            world.provider.reply(unavailable());
        }
        let settings = Settings::new(DeviceClass::Production);
        let page = Arc::new(PageFallback::new(&[ACCOUNT]));
        page.drift();
        let screen = screen_fallback(ACCOUNT);
        let outbox = Arc::new(RecordingOutbox::default());
        let scheduler = world
            .scheduler(
                &settings,
                vec![oauth_account()],
                vec![screen.clone(), page.clone()],
            )
            .with_breakage(outbox.clone());
        let report = scheduler.tick().await;
        let breakage = scheduler.breakage().expect("installed");
        breakage.idle().await;
        let events = outbox.0.lock().unwrap().clone();
        if !api_fails {
            assert_eq!(report.stale_calls, 1, "{report:?}");
            assert_eq!((page.launches(), screen.launches()), (0, 0));
            assert!(events.is_empty(), "{events:?}");
            assert_eq!(breakage.fallbacks_taken(), 0);
            continue;
        }
        assert_eq!(report.stale_calls, 3, "{report:?}");
        assert_eq!((page.launches(), screen.launches()), (1, 1));
        let records = scheduler.refresh_records();
        let (last, _) = &records[ACCOUNT];
        assert_eq!(
            attempts(last),
            vec![
                ("anthropic.oauth_usage", "error", true),
                ("browser_page", "drift", true),
                ("agent_screen", "ok", true),
            ],
            "the page before the screen"
        );
        assert_eq!(last.served_by, Some("agent_screen"));
        let sources = world.sources_of(ACCOUNT).await;
        assert!(
            !sources.is_empty() && sources.iter().all(|source| *source == LimitSource::AgentOutput),
            "{sources:?}"
        );
        assert_eq!(events.len(), 1, "the page's drift only: {events:?}");
        let event = &events[0];
        assert_eq!(event.collection_path(), "browser_page");
        assert_eq!(event.error_class().as_str(), "unknown_variant");
        let bytes = event.to_json_bytes().expect("the wire form");
        BreakageEvent::from_json_bytes(&bytes).expect("the contract's parser accepts it");
        let text = String::from_utf8(bytes).expect("utf-8");
        assert!(
            !text.contains("AL26MARKER") && !text.contains("work-a"),
            "{text}"
        );
        const {
            assert!(
                !REPORT_FALLBACK_TAKEN,
                "no report class for a fallback taken exists yet"
            )
        };
        assert_eq!(breakage.fallbacks_taken(), 1, "the fallback is handed over");
        assert_eq!(breakage.events_built(), 1, "and builds nothing");
    }
}

/// An operator's refresh walks the same chain: a 503 from the usage API is
/// covered by the browser page, and the refresh ends with the page's `ok`;
/// its `refresh_finished` names the page and its `refresh_recorded` follows
/// it. Negative control: with no fallback the refresh ends `error` on the
/// API, as before AL26.
#[tokio::test]
async fn test_al26_an_operator_refresh_falls_back_and_ends_with_the_path_that_served() {
    for with_page in [true, false] {
        let world = World::new().await;
        world.provider.reply(unavailable());
        let settings = Settings::new(DeviceClass::Production);
        settings.0.lock().unwrap().auto_refresh = false;
        let page = Arc::new(PageFallback::new(&[ACCOUNT]));
        let fallbacks: Vec<Arc<dyn AccountLimitCollector>> = if with_page {
            vec![page.clone()]
        } else {
            Vec::new()
        };
        let scheduler = Arc::new(world.scheduler(&settings, vec![oauth_account()], fallbacks));
        let manual = ManualRefresh::default();
        let mut events = manual.subscribe().expect("the event stream");
        manual.install(scheduler.clone());
        manual.refresh_account(ACCOUNT, Default::default()).await.expect("accepted");
        let mut seen = Vec::new();
        while seen.len() < 3 {
            let event = tokio::time::timeout(Duration::from_secs(30), events.recv())
                .await
                .expect("an event")
                .expect("received");
            seen.push(event);
        }
        match (&seen[0], &seen[1], &seen[2]) {
            (
                RefreshEvent::Started(_),
                RefreshEvent::Finished(finished),
                RefreshEvent::Recorded(recorded),
            ) => {
                let record = &recorded.last_refresh;
                assert_eq!(record.trigger, "manual");
                if with_page {
                    assert_eq!(finished.outcome, "ok", "{finished:?}");
                    assert_eq!(finished.collector.as_deref(), Some("browser_page"));
                    assert_eq!(record.served_by.as_deref(), Some("browser_page"));
                    assert_eq!(record.source.as_deref(), Some("browser_page"));
                    assert!(record.fell_back);
                    assert_eq!(record.attempts[0].outcome, "error");
                    assert_eq!(record.attempts[0].error_code.as_deref(), Some("status_5xx"));
                    assert_eq!(
                        recorded.last_fallback.as_ref(),
                        Some(record),
                        "the last fallback"
                    );
                } else {
                    assert_eq!(finished.outcome, "error", "{finished:?}");
                    assert_eq!(finished.collector.as_deref(), Some("anthropic.oauth_usage"));
                    assert_eq!(record.served_by, None);
                    assert_eq!(record.outcome, "error");
                    assert!(!record.fell_back);
                    assert_eq!(recorded.last_fallback, None);
                }
                let wire = serde_json::to_string(recorded).expect("serialize");
                assert!(!wire.contains("AL26MARKER"), "{wire}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(page.launches(), usize::from(with_page));
    }
}

/// A setup-token account's chain is the page, then the probe (AL25: the
/// probe spends quota, so it comes last). An operator's refresh probes once
/// the page drifted, within the probe's bounds: an immediate second refresh
/// probes nothing (the page backs off after its drift and the probe is within
/// `min-interval`). Unattended, a production device never probes after the
/// page fails (`probe.enabled` off); a development device does, once.
/// Negative control: while the page serves, no probe is sent.
#[tokio::test]
async fn test_al26_a_setup_token_refresh_probes_only_after_the_page_fails_within_the_probe_bounds()
{
    // An operator's refresh.
    let world = World::new().await;
    world.script_probe();
    let settings = Settings::new(DeviceClass::Production);
    settings.0.lock().unwrap().auto_refresh = false;
    let page = Arc::new(PageFallback::new(&[SETUP_ACCOUNT]));
    let scheduler = world.scheduler(&settings, vec![setup_account()], vec![page.clone()]);
    match scheduler.refresh_account(SETUP_ACCOUNT).await {
        ManualRefreshOutcome::Called {
            collector, outcome, ..
        } => {
            assert_eq!((collector, outcome), ("browser_page", CollectorOutcome::Ok));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(world.probes(), 0, "the page served: no probe");
    page.drift();
    world.advance(20 * MINUTE);
    match scheduler.refresh_account(SETUP_ACCOUNT).await {
        ManualRefreshOutcome::Called {
            collector, outcome, ..
        } => {
            assert_eq!(
                (collector, outcome),
                ("anthropic.unified_probe", CollectorOutcome::Ok)
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(world.probes(), 1);
    let records = scheduler.refresh_records();
    assert_eq!(
        attempts(&records[SETUP_ACCOUNT].0),
        vec![
            ("browser_page", "drift", true),
            ("anthropic.unified_probe", "ok", true)
        ]
    );
    assert_eq!(
        records[SETUP_ACCOUNT].0.attempts[1].source,
        LimitSource::ProxyHeader
    );
    world.advance(MINUTE);
    match scheduler.refresh_account(SETUP_ACCOUNT).await {
        ManualRefreshOutcome::Refused(RefreshRefusal::Backoff { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(
        world.probes(),
        1,
        "within min-interval and the page's backoff"
    );

    // Unattended: a production device never probes; a development one does.
    for (class, expected) in [(DeviceClass::Production, 0), (DeviceClass::Development, 1)] {
        let world = World::new().await;
        world.script_probe();
        let settings = Settings::new(class);
        let page = Arc::new(PageFallback::new(&[SETUP_ACCOUNT]));
        page.drift();
        let scheduler = world.scheduler(&settings, vec![setup_account()], vec![page.clone()]);
        let report = scheduler.tick().await;
        assert_eq!(page.launches(), 1);
        assert_eq!(world.probes(), expected, "{class:?}: {report:?}");
        assert_eq!(report.probes, expected);
    }
}

/// The production usage collector with its first call held open until
/// [`HeldUsageApi::release`] (see the module docs, "Mocks").
struct HeldUsageApi {
    inner: AnthropicOauthUsageCollector,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    calls: std::sync::atomic::AtomicUsize,
}

impl HeldUsageApi {
    fn new(base_url: &str) -> Self {
        Self {
            inner: AnthropicOauthUsageCollector::with_base_url(base_url),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl AccountLimitCollector for HeldUsageApi {
    fn id(&self) -> ah_account_limits::CollectorId {
        self.inner.id()
    }
    fn rank(&self) -> CollectorRank {
        self.inner.rank()
    }
    fn supports(&self, account: &AccountRef) -> bool {
        self.inner.supports(account)
    }
    fn host(&self, account: &AccountRef) -> String {
        self.inner.host(account)
    }
    fn calls_per_collection(&self, account: &AccountRef) -> usize {
        self.inner.calls_per_collection(account)
    }
    fn expected_windows(
        &self,
        account: &AccountRef,
    ) -> Vec<(ah_account_limits::WindowKind, String)> {
        self.inner.expected_windows(account)
    }
    fn min_spacing(&self) -> Option<Duration> {
        self.inner.min_spacing()
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &ah_account_limits::CollectContext,
    ) -> Result<ah_account_limits::CollectedLimits, ah_account_limits::CollectError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.collect(account, ctx).await
    }
}

/// Two overlapping active refreshes of one account (an operator's refresh
/// and the daemon's stale turn) do not run a failing path twice: both read
/// the usage API as callable, the first one's call answers 503 and leaves
/// it backing off while the second waits on the per-host lock, and the
/// second then passes the API over instead of calling it again. The browser
/// page, paced, runs once for the two. The chain is bounded: every path is
/// called at most once across both refreshes. Negative control: a refresh
/// that starts after the first one ended reads the backoff up front and is
/// refused without calling anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al26_overlapping_refreshes_of_one_account_do_not_call_a_failing_path_twice() {
    let world = World::new().await;
    world.provider.reply(unavailable());
    let settings = Settings::new(DeviceClass::Production);
    let api = Arc::new(HeldUsageApi::new(&world.provider.url));
    let page = Arc::new(PageFallback::new(&[ACCOUNT]).paced());
    let scheduler = Arc::new(world.scheduler_over(
        &settings,
        vec![oauth_account()],
        api.clone(),
        vec![page.clone()],
    ));

    // The stale turn enters the usage API and is held there.
    let stale = tokio::spawn({
        let scheduler = scheduler.clone();
        async move { scheduler.tick().await }
    });
    tokio::time::timeout(Duration::from_secs(30), api.entered.notified())
        .await
        .expect("the stale turn calls the usage API");
    // The operator's refresh reads the API as callable (nothing recorded yet)
    // and queues behind the held call on the host lock.
    let manual = tokio::spawn({
        let scheduler = scheduler.clone();
        async move { scheduler.refresh_account(ACCOUNT).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    api.release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(30), stale)
        .await
        .expect("the stale turn ends")
        .expect("joined");
    let outcome = tokio::time::timeout(Duration::from_secs(30), manual)
        .await
        .expect("the operator's refresh ends")
        .expect("joined");

    assert_eq!(
        api.calls(),
        1,
        "the failing usage API is called once: {report:?}, {outcome:?}"
    );
    assert_eq!(world.provider.calls(), 1);
    assert_eq!(page.launches(), 1, "the paced page runs once for the two");
    let row = world.state_of(ACCOUNT, "anthropic.oauth_usage").await.expect("a row");
    assert_eq!(row.last_outcome, Some(CollectorOutcome::Error));
    assert_eq!(row.consecutive_failures, 1, "one failure, not two");

    // Negative control: a refresh after both ended is refused up front.
    match scheduler.refresh_account(ACCOUNT).await {
        ManualRefreshOutcome::Refused(RefreshRefusal::Backoff { .. }) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(api.calls(), 1);
    assert_eq!(page.launches(), 1);
}
