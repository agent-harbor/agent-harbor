// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits refresh scheduler (`specs/Account-Limits-Dashboard.md`
//! § Refresh scheduler; milestone AL10 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! Every test drives the real `AccountLimitsScheduler` over the real store
//! and a real SQLite daemon database in a temporary directory, with an
//! injected clock, so backoff, Retry-After and the per-host minute are
//! exercised without waiting.
//!
//! # Mocks
//!
//! * `FixtureCollector`, an in-process collector scripted per account,
//!   stands in for a provider usage API. Tests must not call real providers
//!   (no real accounts in CI, external determinism, blast radius on the
//!   operator's accounts), and scripting 429s, drift and sign-out from one
//!   place is what makes every rule testable (duration reduction with the
//!   injected clock).
//! * Where a real collector is wanted (the signed-out test's invalid leg,
//!   the never-refresh tests), `ah-cred-test-server` replaces
//!   `api.anthropic.com`, `chatgpt.com` and `cloudcode-pa.googleapis.com`
//!   (since AL14 and AL20 also `api.github.com`, `openrouter.ai`,
//!   `api.deepseek.com`, `api.moonshot.ai` and `api.z.ai`), and the
//!   providers' token endpoints, which only count calls, and the
//!   production collectors call it.
//! * The account source is the production `RegistryAccountSource` over an
//!   invented registry, except in the tests that need many accounts on one
//!   host, which list invented `AccountRef`s directly.
//! * The fallback exercise tests (milestone AL23) run the production
//!   Anthropic usage collector against `ah-cred-test-server` as the primary,
//!   and as the fallback `ScriptedFallback` (`common/exercise_fixtures.rs`,
//!   justified there), which renders the AL19 fixture agent's `claude -p
//!   /usage` screen and reads it through the production screen parser,
//!   counting its launches. The real agent-screen collector with the fixture
//!   agent runs the same exercise in
//!   `crates/ah-cli/tests/account_limits_agent_screen.rs`.
//!
//! * `RecordingOutbox` (milestone AL50's test) stands in for the daemon's
//!   BI5b breakage outbox behind an open gate: the test asserts what the
//!   scheduler hands to breakage reporting, and the real outbox would send
//!   it off the host. A drifted answer in the same test is its positive
//!   control.
//!
//! Account names and tokens are invented (`work-a`, marker strings).

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::exercise::ExerciseOutcome;
use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    ChatgptWhamUsageCollector, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorOutcome, CollectorRank, GoogleCodeAssistQuotaCollector, LimitProvider, LimitSource,
    ObservationId, ResetBasis, SignedInState, WindowKind, WindowObservation, WindowStatus,
    WindowValues, model::CredentialKindFact,
};
use ah_config_types::account_limits::AccountLimitsSettings;
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, CollectorStateRow, DEFAULT_TENANT_ID, Database};
use ah_rest_server::account_limits::scheduler::SeededExerciseDraw;
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, AccountSource, DatabaseSessionActivity, FixedJitter, ManualClock,
    ManualRefreshOutcome, RefreshRefusal, RegistryAccountSource, ScheduledAccount, SchedulerClock,
    SchedulerDeps, spawn_account_limits_scheduler,
};
use ah_rest_server::account_limits::settings::{ConfigFileSettings, SettingsSource};
use async_trait::async_trait;

#[path = "common/exercise_fixtures.rs"]
mod exercise_fixtures;
use exercise_fixtures::{FallbackScreen, ScriptedFallback, UsageProvider};

const NOW: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DEVICE: &str = "dev-al10-scheduler";

/// The invented access token of the registry's Claude account.
const ACCESS_MARKER: &str = "sk-ant-oat01-AL10MARKER-scheduler-access-4c1e";
const REFRESH_MARKER: &str = "sk-ant-ort01-AL10MARKER-scheduler-refresh-a3f0";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// What [`FixtureCollector`] answers.
#[derive(Debug, Clone)]
enum Answer {
    /// One 5-hour window at this share, resetting in three days.
    Window(f64),
    /// One idle 5-hour window: nothing used and no reset time, as the Claude
    /// usage API answers between windows (milestone AL44).
    Idle,
    Error(CollectError),
}

/// A scripted collector: per account, a queue of answers (the last one
/// repeats), with a call log and the highest number of calls in flight.
struct FixtureCollector {
    id: &'static str,
    rank: CollectorRank,
    host: &'static str,
    expected: Vec<(WindowKind, String)>,
    /// The requests one collection sends to the host (the per-host cap
    /// takes as many slots).
    calls_per_collection: usize,
    script: Mutex<HashMap<String, Vec<Answer>>>,
    calls: Mutex<Vec<(String, i64)>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

impl FixtureCollector {
    fn new(id: &'static str, rank: CollectorRank, host: &'static str) -> Self {
        Self {
            id,
            rank,
            host,
            expected: Vec::new(),
            calls_per_collection: 1,
            script: Mutex::new(HashMap::new()),
            calls: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
        }
    }

    fn expecting(mut self, windows: &[WindowKind]) -> Self {
        self.expected = windows.iter().map(|kind| (*kind, String::new())).collect();
        self
    }

    fn calling(mut self, calls_per_collection: usize) -> Self {
        self.calls_per_collection = calls_per_collection;
        self
    }

    fn answer(&self, account_id: &str, answers: Vec<Answer>) {
        self.script.lock().unwrap().insert(account_id.to_string(), answers);
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn calls_of(&self, account_id: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|(id, _)| id == account_id).count()
    }
}

#[async_trait]
impl AccountLimitCollector for FixtureCollector {
    fn id(&self) -> CollectorId {
        CollectorId(self.id)
    }
    fn rank(&self) -> CollectorRank {
        self.rank
    }
    fn supports(&self, _account: &AccountRef) -> bool {
        true
    }
    fn host(&self, _account: &AccountRef) -> String {
        self.host.to_string()
    }
    fn expected_windows(&self, _account: &AccountRef) -> Vec<(WindowKind, String)> {
        self.expected.clone()
    }
    fn calls_per_collection(&self, _account: &AccountRef) -> usize {
        self.calls_per_collection
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
        self.calls.lock().unwrap().push((account.account_id.clone(), ctx.now_ms));
        // Give other accounts' turns a chance to overlap this call.
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        let answer = {
            let mut script = self.script.lock().unwrap();
            let answers = script.entry(account.account_id.clone()).or_default();
            if answers.len() > 1 {
                answers.remove(0)
            } else {
                answers.first().cloned().unwrap_or(Answer::Window(10.0))
            }
        };
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        match answer {
            Answer::Window(used) => Ok(CollectedLimits {
                windows: vec![observation(
                    &account.account_id,
                    WindowKind::Rolling5h,
                    used,
                    LimitSource::ProviderApi,
                    ctx.now_ms,
                )],
                facts: None,
                retry_after: None,
                variant: None,
                member_drifts: Vec::new(),
            }),
            Answer::Idle => {
                let mut idle = observation(
                    &account.account_id,
                    WindowKind::Rolling5h,
                    0.0,
                    LimitSource::ProviderApi,
                    ctx.now_ms,
                );
                idle.values.reset_at_ms = None;
                Ok(CollectedLimits {
                    windows: vec![idle],
                    facts: None,
                    retry_after: None,
                    variant: None,
                    member_drifts: Vec::new(),
                })
            }
            Answer::Error(error) => Err(error),
        }
    }
}

fn observation(
    account_id: &str,
    kind: WindowKind,
    used: f64,
    source: LimitSource,
    at: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account_id.to_string(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent: Some(used),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(at + 3 * 24 * HOUR),
            window_seconds: None,
            observed_at_ms: at,
            source,
            source_detail: None,
            device_id: DEVICE.into(),
            observation_id: ObservationId::generate(at),
        },
        observed_at_raw_ms: at,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Invented accounts on one host.
struct FixedAccounts(Vec<ScheduledAccount>);

#[async_trait]
impl AccountSource for FixedAccounts {
    async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>> {
        Ok(self.0.clone())
    }
}

fn fixed_account(name: &str) -> ScheduledAccount {
    ScheduledAccount {
        account: AccountRef {
            account_id: format!("claude:{name}"),
            agent: AgentSoftware::Claude,
            account_name: name.to_string(),
            limit_provider: LimitProvider::Anthropic,
            credential_kind: Some(CredentialKindFact::RotatingToken),
            headers: AccountHeaders::default(),
            access_expires_at_ms: None,
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: None,
        },
        credential_generation: 7,
        credential_changed_at_ms: None,
        credential_unusable: None,
    }
}

fn enabled() -> Arc<dyn SettingsSource> {
    let settings = AccountLimitsSettings {
        refresh_enabled: true,
        ..AccountLimitsSettings::default()
    };
    Arc::new(move || Ok(settings.clone()))
}

/// A daemon database, a clock and the collectors of one test.
struct Harness {
    dir: tempfile::TempDir,
    database: Arc<Database>,
    clock: Arc<ManualClock>,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("create and migrate the daemon database"),
        );
        Self {
            dir,
            database,
            clock: Arc::new(ManualClock::new(NOW)),
        }
    }

    fn scheduler(
        &self,
        settings: Arc<dyn SettingsSource>,
        accounts: Arc<dyn AccountSource>,
        collectors: Vec<Arc<dyn AccountLimitCollector>>,
    ) -> AccountLimitsScheduler {
        AccountLimitsScheduler::new(SchedulerDeps {
            database: self.database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.into(),
            settings,
            accounts,
            sessions: Arc::new(DatabaseSessionActivity::new(
                self.database.clone(),
                DEFAULT_TENANT_ID,
            )),
            collectors,
            clock: self.clock.clone(),
            jitter: Arc::new(FixedJitter(0.0)),
        })
    }

    fn store(&self) -> AccountLimitStore<'_> {
        AccountLimitStore::new(self.database.pool())
    }

    async fn state(&self, account_id: &str, collector: &str) -> CollectorStateRow {
        self.store()
            .collector_state(DEFAULT_TENANT_ID, account_id, collector)
            .await
            .expect("read the collector state")
            .expect("a collector state row")
    }

    fn advance(&self, by: i64) {
        self.clock.advance(Duration::from_millis(u64::try_from(by).expect("forward")));
    }
}

/// An invented registry under `root` with one Claude OAuth login, `work-a`.
async fn seed_registry(root: &Path) -> (CredentialsConfig, Account) {
    let config = CredentialsConfig {
        ah_home_override: Some(root.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let account = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let mut registry = AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    write_credential(&config, &account, 1).await;
    (config, account)
}

/// (Re)write `account`'s credential; `generation` changes its contents.
async fn write_credential(config: &CredentialsConfig, account: &Account, generation: u32) {
    ah_credentials::storage::write_account_credentials(
        config,
        account,
        &serde_json::json!({ "claudeAiOauth": {
            "accessToken": format!("{ACCESS_MARKER}-{}", "g".repeat(generation as usize)),
            "refreshToken": REFRESH_MARKER,
            "expiresAt": NOW + 365 * 24 * HOUR,
        }}),
        None,
        None,
    )
    .await
    .expect("write the fixture credential");
}

/// Wait (bounded) until `condition` holds, yielding to the scheduler task.
async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A 429 with `Retry-After: 120` is not called again before 120 s; without
/// the header the delays double from 5 minutes and stop at 6 hours; under 20
/// accounts on one host, one call is in flight at a time and at most 6 are
/// made per minute.
#[tokio::test]
async fn test_scheduler_honours_retry_after_and_backs_off_exponentially() {
    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    collector.answer(
        "claude:retry",
        vec![
            Answer::Error(CollectError::Throttled {
                retry_after: Some(Duration::from_secs(120)),
            }),
            Answer::Window(20.0),
        ],
    );
    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![fixed_account("retry")])),
        vec![collector.clone()],
    );

    scheduler.tick().await;
    assert_eq!(collector.calls(), 1);
    let throttled = harness.state("claude:retry", "fixture.api").await;
    assert_eq!(throttled.last_outcome, Some(CollectorOutcome::Throttled));
    assert_eq!(throttled.backoff_until_ms, Some(NOW + 120_000));
    harness.advance(119_999);
    scheduler.tick().await;
    assert_eq!(collector.calls(), 1, "not called before Retry-After passed");
    harness.advance(1);
    scheduler.tick().await;
    assert_eq!(collector.calls(), 2, "called once Retry-After passed");
    let recovered = harness.state("claude:retry", "fixture.api").await;
    assert_eq!(recovered.last_outcome, Some(CollectorOutcome::Ok));
    assert_eq!(recovered.consecutive_failures, 0);
    assert_eq!(recovered.backoff_until_ms, None);

    // Without a header: 5, 10, 20, 40, 80, 160, 320 minutes, then 6 hours.
    let headerless = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    collector.answer(
        "claude:doubling",
        vec![Answer::Error(CollectError::Throttled { retry_after: None })],
    );
    let scheduler = headerless.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![fixed_account("doubling")])),
        vec![collector.clone()],
    );
    let mut expected_calls = 0;
    for minutes in [5, 10, 20, 40, 80, 160, 320, 360, 360] {
        scheduler.tick().await;
        expected_calls += 1;
        assert_eq!(collector.calls(), expected_calls);
        let state = headerless.state("claude:doubling", "fixture.api").await;
        let attempt = state.last_attempt_at_ms.expect("attempted");
        assert_eq!(
            state.backoff_until_ms,
            Some(attempt + minutes * MINUTE),
            "backoff after {expected_calls} failures"
        );
        headerless.advance(minutes * MINUTE - 1);
        scheduler.tick().await;
        assert_eq!(
            collector.calls(),
            expected_calls,
            "not called during the backoff"
        );
        headerless.advance(1);
    }

    // The per-host cap under 20 accounts on one host.
    let crowded = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let accounts: Vec<ScheduledAccount> =
        (0..20).map(|index| fixed_account(&format!("work-{index:02}"))).collect();
    let scheduler = crowded.scheduler(
        enabled(),
        Arc::new(FixedAccounts(accounts)),
        vec![collector.clone()],
    );
    let first = scheduler.tick().await;
    assert_eq!(
        (first.calls, first.deferred_by_host_cap),
        (6, 14),
        "{first:?}"
    );
    crowded.advance(30_000);
    let same_minute = scheduler.tick().await;
    assert_eq!(
        same_minute.calls, 0,
        "the minute's six calls are spent: {same_minute:?}"
    );
    crowded.advance(30_000);
    assert_eq!(scheduler.tick().await.calls, 6);
    crowded.advance(MINUTE);
    assert_eq!(scheduler.tick().await.calls, 6);
    crowded.advance(MINUTE);
    assert_eq!(scheduler.tick().await.calls, 2, "the last two accounts");
    assert_eq!(collector.calls(), 20, "every account called once");
    assert_eq!(
        collector.max_in_flight.load(Ordering::SeqCst),
        1,
        "one call in flight per host"
    );
}

/// A drifted response backs off 6 hours and records `drift`.
#[tokio::test]
async fn test_scheduler_backs_off_six_hours_on_drift() {
    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    collector.answer(
        "claude:drifting",
        vec![
            Answer::Error(CollectError::unknown_variant("fixture.api")),
            Answer::Window(10.0),
        ],
    );
    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![fixed_account("drifting")])),
        vec![collector.clone()],
    );
    scheduler.tick().await;
    let state = harness.state("claude:drifting", "fixture.api").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Drift));
    assert_eq!(state.last_error_code.as_deref(), Some("drift"));
    assert_eq!(state.backoff_until_ms, Some(NOW + 6 * HOUR));
    harness.advance(6 * HOUR - 1);
    scheduler.tick().await;
    assert_eq!(collector.calls(), 1);
    harness.advance(1);
    scheduler.tick().await;
    assert_eq!(collector.calls(), 2);
}

/// A running scheduler with `refresh-enabled = false` makes no unattended
/// call. After the user configuration file is rewritten with
/// `refresh-enabled = true` (through the writer `ah config --user` uses), the
/// next tick calls the collector; after it is set back to `false`, no
/// further unattended call happens even when the account is due again.
#[tokio::test]
async fn test_scheduler_picks_up_refresh_enabled_without_restart() {
    let harness = Harness::new().await;
    let config_path = harness.dir.path().join("config.toml");
    let write = |value: &str| {
        config_core::writer::write_config_key(
            &config_path,
            "credentials.account-limits.refresh-enabled",
            toml::Value::String(value.to_string()),
        )
        .expect("write the user configuration");
    };
    write("false");
    // The staleness trigger (AL25) would refresh the never-read account
    // whatever `refresh-enabled` says; this test is about the adaptive
    // schedule's switch, so the trigger is off.
    config_core::writer::write_config_key(
        &config_path,
        "credentials.account-limits.auto-refresh",
        toml::Value::String("false".to_string()),
    )
    .expect("write the user configuration");
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let scheduler = Arc::new(harness.scheduler(
        Arc::new(ConfigFileSettings::new(&config_path)),
        Arc::new(FixedAccounts(vec![fixed_account("toggle")])),
        vec![collector.clone()],
    ));
    let handle = spawn_account_limits_scheduler(scheduler.clone(), Duration::from_millis(10));
    let ticks_after = |at: u64| {
        let scheduler = scheduler.clone();
        move || scheduler.completed_ticks() >= at
    };

    eventually("three ticks while disabled", ticks_after(3)).await;
    assert_eq!(
        collector.calls(),
        0,
        "no unattended call while refresh is disabled"
    );

    write("true");
    eventually("a call after enabling", || collector.calls() >= 1).await;
    assert_eq!(collector.calls(), 1, "one call; the next is not due yet");

    write("false");
    // Every tick that may have read the old value has finished.
    let seen = scheduler.completed_ticks();
    eventually("two ticks after disabling", ticks_after(seen + 2)).await;
    let calls_when_disabled = collector.calls();
    harness.advance(24 * HOUR);
    let seen = scheduler.completed_ticks();
    eventually("three ticks with the account due", ticks_after(seen + 3)).await;
    assert_eq!(
        collector.calls(),
        calls_when_disabled,
        "no unattended call after refresh is disabled again"
    );

    let ticks = handle.shutdown().await;
    assert!(
        ticks >= 8,
        "the scheduler ran its ticks until shut down: {ticks}"
    );
}

/// A double of the credential recovery action (`ah_credentials::refresh`):
/// counts every recovery it is asked for.
#[derive(Default)]
struct CountingRecovery(AtomicUsize);

impl ah_credentials::refresh::RecoveryAction for CountingRecovery {
    fn recover(
        &self,
        _lineage: &ah_credentials::lineage::LineageKey,
    ) -> impl std::future::Future<Output = ah_credentials::Result<()>> + Send {
        self.0.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    }
}

/// A double of the login driver's transport (`ah_credentials::login_driver`):
/// counts every navigation and form submission.
#[derive(Default)]
struct CountingLoginTransport(AtomicUsize);

impl ah_credentials::login_driver::LoginTransport for CountingLoginTransport {
    fn navigate(
        &self,
        _url: &str,
    ) -> impl std::future::Future<
        Output = ah_credentials::Result<ah_credentials::login_driver::PageDocument>,
    > + Send {
        self.0.fetch_add(1, Ordering::SeqCst);
        async { Err(ah_credentials::Error::LoginFlow("double".into())) }
    }

    fn submit_form(
        &self,
        _url: &str,
        _form: &[(&str, &str)],
    ) -> impl std::future::Future<
        Output = ah_credentials::Result<ah_credentials::login_driver::PageDocument>,
    > + Send {
        self.0.fetch_add(1, Ordering::SeqCst);
        async { Err(ah_credentials::Error::LoginFlow("double".into())) }
    }
}

/// `SignedOut` records `signed_in = signed_out`, and the collector is not
/// called again until the registry's credential file changes. The real
/// registry source and `account_ref_for` build the account; a second leg runs
/// the production Anthropic collector against `ah-cred-test-server`
/// answering 401 (`invalid`). No login ceremony reaches the fixture, and the
/// recovery-action and login-transport doubles record zero calls: the
/// scheduler holds neither, and nothing on these paths reaches one (a
/// behavioural check of the paths driven, as the spec says, not a proof
/// that no other path exists).
#[tokio::test]
async fn test_scheduler_stops_signed_out_account_until_credential_changes() {
    let recovery = CountingRecovery::default();
    let transport = CountingLoginTransport::default();

    let harness = Harness::new().await;
    let (registry, account) = seed_registry(harness.dir.path()).await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.browser",
        CollectorRank::ProviderApi,
        "claude.example.com",
    ));
    collector.answer(
        "claude:work-a",
        vec![Answer::Error(CollectError::SignedOut), Answer::Window(30.0)],
    );
    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry.clone())),
        vec![collector.clone()],
    );

    scheduler.tick().await;
    assert_eq!(collector.calls(), 1);
    let state = harness.state("claude:work-a", "fixture.browser").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::SignedOut));
    assert_eq!(state.next_due_at_ms, None);
    let facts = harness
        .store()
        .credential_facts(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read the facts");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].signed_in, SignedInState::SignedOut);
    assert_eq!(facts[0].device_id, DEVICE);

    for _ in 0..3 {
        harness.advance(24 * HOUR);
        scheduler.tick().await;
    }
    assert_eq!(
        collector.calls(),
        1,
        "stopped while the credential is unchanged"
    );
    assert_eq!(
        scheduler.refresh_account("claude:work-a").await,
        ManualRefreshOutcome::Refused(RefreshRefusal::Stopped {
            outcome: CollectorOutcome::SignedOut
        }),
        "a manual refresh is refused with the reason"
    );

    // A re-login rewrites the credential file.
    write_credential(&registry, &account, 2).await;
    scheduler.tick().await;
    assert_eq!(
        collector.calls(),
        2,
        "called again once the credential changed"
    );
    let state = harness.state("claude:work-a", "fixture.browser").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));

    // The production API collector against the fixture provider answering 401.
    let provider_state =
        ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    provider_state.set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
        ah_cred_test_server::usage::UsageFixture::Anthropic,
        ah_cred_test_server::usage::UsageReply::unauthorized(),
    ));
    let (address, provider) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        provider_state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    let invalid = Harness::new().await;
    let (registry, _) = seed_registry(invalid.dir.path()).await;
    let api = Arc::new(AnthropicOauthUsageCollector::with_base_url(&format!(
        "http://{address}"
    )));
    let scheduler = invalid.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry)),
        vec![api],
    );
    scheduler.tick().await;
    invalid.advance(24 * HOUR);
    scheduler.tick().await;
    let calls: BTreeMap<String, u64> = provider_state.usage_calls();
    assert_eq!(calls.get("anthropic"), Some(&1), "one call, then stopped");
    let state = invalid.state("claude:work-a", "anthropic.oauth_usage").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Invalid));
    let facts = invalid
        .store()
        .credential_facts(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read the facts");
    assert_eq!(facts[0].signed_in, SignedInState::Invalid);
    assert_eq!(
        provider_state.ceremony_report().login_ceremonies,
        0,
        "no login ceremony"
    );
    provider.abort();

    assert_eq!(recovery.0.load(Ordering::SeqCst), 0, "no recovery action");
    assert_eq!(
        transport.0.load(Ordering::SeqCst),
        0,
        "no login navigation or submission"
    );
}

/// Set the modification time of `account`'s credential file to `at_ms`. The
/// tests' clock is in 2027, so a file written now would always look older
/// than the attempt that stopped a collector.
fn touch_credential(config: &CredentialsConfig, account: &Account, at_ms: i64) {
    let path =
        ah_credentials::storage::credential_file_path(config, &account.name, &account.agent, false)
            .expect("the credential path");
    let at =
        std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).expect("after 1970"));
    std::fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(at))
        .expect("set the credential file's modification time");
}

/// The signed-out stop is persisted: a restarted scheduler (a new instance
/// over the same database and registry) keeps it while the credential files
/// are older than the attempt that stopped it, and lifts it once a file was
/// modified after that attempt. A credential change that a rule-5 skip
/// answers (fresh passive observations, no call) also lifts it for good: the
/// next restart calls the collector when it is due instead of finding the
/// account stopped again.
#[tokio::test]
async fn test_scheduler_signed_out_stop_survives_restart_until_credential_changes() {
    let harness = Harness::new().await;
    let (registry, account) = seed_registry(harness.dir.path()).await;
    let collector = Arc::new(
        FixtureCollector::new("fixture.api", CollectorRank::ProviderApi, "api.example.com")
            .expecting(&[WindowKind::Rolling5h]),
    );
    collector.answer(
        "claude:work-a",
        vec![
            Answer::Error(CollectError::SignedOut),
            Answer::Error(CollectError::SignedOut),
            Answer::Window(20.0),
        ],
    );
    let restart = || {
        harness.scheduler(
            enabled(),
            Arc::new(RegistryAccountSource::new(registry.clone())),
            vec![collector.clone()],
        )
    };
    let stopped_at = harness.clock.now_ms();
    restart().tick().await;
    assert_eq!(collector.calls(), 1);

    // A restart a day later: the files predate the stop, so it holds.
    harness.advance(24 * HOUR);
    restart().tick().await;
    assert_eq!(collector.calls(), 1, "the stop survives a restart");

    // A re-login while the daemon was down: the credential file is newer
    // than the stopping attempt, so the next start calls again.
    write_credential(&registry, &account, 2).await;
    touch_credential(&registry, &account, stopped_at + HOUR);
    harness.advance(HOUR);
    let second_stop_at = harness.clock.now_ms();
    restart().tick().await;
    assert_eq!(collector.calls(), 2, "called once the credential changed");
    assert_eq!(
        harness.state("claude:work-a", "fixture.api").await.last_outcome,
        Some(CollectorOutcome::SignedOut),
        "signed out again"
    );

    // Another re-login, and the agent's own traffic is already being
    // recorded: rule 5 answers it without a call, and that ends the stop.
    write_credential(&registry, &account, 3).await;
    touch_credential(&registry, &account, second_stop_at + MINUTE);
    harness.advance(10 * MINUTE);
    harness
        .store()
        .record_observation(
            DEFAULT_TENANT_ID,
            &observation(
                "claude:work-a",
                WindowKind::Rolling5h,
                20.0,
                LimitSource::ProxyHeader,
                harness.clock.now_ms() - MINUTE,
            ),
            None,
            harness.clock.now_ms(),
        )
        .await
        .expect("record a passive observation");
    let report = restart().tick().await;
    assert_eq!(report.skipped_fresh, 1, "{report:?}");
    assert_eq!(collector.calls(), 2, "rule 5 made no call");
    let state = harness.state("claude:work-a", "fixture.api").await;
    assert_eq!(state.last_outcome, None, "the skip ended the stop");
    let due = state.next_due_at_ms.expect("a due time");

    // A restart once the account is due calls the collector: it is not
    // stopped again by the skip's newer attempt time.
    // Past the passive window's freshness budget, so rule 5 no longer applies.
    harness.clock.set(due + 5 * HOUR);
    restart().tick().await;
    assert_eq!(collector.calls(), 3, "due and called after a restart");
    assert_eq!(
        harness.state("claude:work-a", "fixture.api").await.last_outcome,
        Some(CollectorOutcome::Ok)
    );
}

/// Write the invented Agent Browser Profile `profile`'s `metadata.json` under
/// `root` with `origins` signed in, as `ah browser-profiles` does when it
/// signs the profile in, and set its modification time to `at_ms`.
fn write_profile_metadata(root: &Path, profile: &str, origins: &[&str], at_ms: i64) {
    let dir = root.join(profile);
    std::fs::create_dir_all(&dir).expect("profile dir");
    let path = dir.join("metadata.json");
    let authenticated: serde_json::Map<String, serde_json::Value> = origins
        .iter()
        .map(|origin| {
            (
                (*origin).to_string(),
                serde_json::json!({"lastAuthenticatedAt": "2027-01-15T08:00:00Z", "method": "cookie-session"}),
            )
        })
        .collect();
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 2,
            "profileName": profile,
            "createdAt": "2027-01-01T00:00:00Z",
            "updatedAt": "2027-01-15T08:00:00Z",
            "createdBy": ["ah-cli-test"],
            "loginExpectations": [],
            "authenticatedOrigins": authenticated,
        }))
        .expect("metadata json"),
    )
    .expect("write the profile metadata");
    let at =
        std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).expect("after 1970"));
    std::fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(at))
        .expect("set the metadata's modification time");
}

/// Milestone AL13: an account read only through its Agent Harbor browser
/// profile (no stored credential, so no credential file can change) that
/// stopped signed out resumes once the profile is signed in again, which
/// rewrites the profile's `metadata.json`, both in the running scheduler and
/// after a restart; until then it stays stopped. A profile file the
/// collector's own runs change (the browser's cookie database) does not lift
/// it.
#[tokio::test]
async fn test_scheduler_signed_out_stop_lifts_when_the_browser_profile_is_signed_in_again() {
    let harness = Harness::new().await;
    let registry = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().join("ah-home")),
        ..CredentialsConfig::default()
    };
    let mut account = Account::new("work-c".to_string(), AgentSoftware::CursorCli);
    account.browser_profile = Some("work-c-profile".to_string());
    let mut entries = AccountRegistry::new();
    entries.add_account(account);
    ah_credentials::storage::save_registry(&registry, &entries)
        .await
        .expect("write the fixture registry");
    let profiles = harness.dir.path().join("profiles");
    write_profile_metadata(&profiles, "work-c-profile", &[], NOW - 24 * HOUR);

    // The stop rule is the scheduler's, whatever the collector's rank; the
    // default settings enable the provider-API class.
    let collector = Arc::new(FixtureCollector::new(
        "fixture.browser",
        CollectorRank::ProviderApi,
        "browser.example.com",
    ));
    collector.answer(
        "cursor-cli:work-c",
        vec![
            Answer::Error(CollectError::SignedOut),
            Answer::Error(CollectError::SignedOut),
            Answer::Window(25.0),
        ],
    );
    let source = || {
        Arc::new(RegistryAccountSource::new(registry.clone()).with_browser_profiles_root(&profiles))
    };
    let scheduler = harness.scheduler(enabled(), source(), vec![collector.clone()]);
    let stopped_at = harness.clock.now_ms();
    scheduler.tick().await;
    assert_eq!(collector.calls(), 1);
    assert_eq!(
        harness.state("cursor-cli:work-c", "fixture.browser").await.last_outcome,
        Some(CollectorOutcome::SignedOut)
    );

    // The browser's own files change on every run; they lift nothing.
    let cookies = profiles.join("work-c-profile/browsers/chromium/Default");
    std::fs::create_dir_all(&cookies).expect("browser dir");
    std::fs::write(cookies.join("Cookies"), b"invented cookie db bytes").expect("cookies");
    for _ in 0..2 {
        harness.advance(24 * HOUR);
        scheduler.tick().await;
    }
    assert_eq!(
        collector.calls(),
        1,
        "stopped while the profile is not re-signed in"
    );

    // Signing the profile in again rewrites its metadata.
    write_profile_metadata(
        &profiles,
        "work-c-profile",
        &["https://cursor.com"],
        stopped_at + HOUR,
    );
    scheduler.tick().await;
    assert_eq!(
        collector.calls(),
        2,
        "called again once the profile was signed in"
    );
    let second_stop_at = harness.clock.now_ms();

    // Stopped again; a restart keeps the stop while the metadata predates it
    // and lifts it once the profile was signed in after the stopping attempt.
    harness.advance(HOUR);
    harness.scheduler(enabled(), source(), vec![collector.clone()]).tick().await;
    assert_eq!(collector.calls(), 2, "the stop survives a restart");
    write_profile_metadata(
        &profiles,
        "work-c-profile",
        &["https://cursor.com", "https://www.cursor.com"],
        second_stop_at + MINUTE,
    );
    harness.advance(HOUR);
    harness.scheduler(enabled(), source(), vec![collector.clone()]).tick().await;
    assert_eq!(collector.calls(), 3, "a restart sees the re-sign-in");
    assert_eq!(
        harness.state("cursor-cli:work-c", "fixture.browser").await.last_outcome,
        Some(CollectorOutcome::Ok)
    );
}

/// A fresh `proxy_header` observation of every window the collector would
/// produce suppresses the scheduled call; one missing or stale window does
/// not.
#[tokio::test]
async fn test_scheduler_skips_accounts_with_fresh_passive_observations() {
    let harness = Harness::new().await;
    let collector = Arc::new(
        FixtureCollector::new("fixture.api", CollectorRank::ProviderApi, "api.example.com")
            .expecting(&[WindowKind::Rolling5h, WindowKind::Weekly]),
    );
    let store = harness.store();
    let record = |account: &'static str, kind: WindowKind, at: i64| {
        let store = &store;
        async move {
            store
                .record_observation(
                    DEFAULT_TENANT_ID,
                    &observation(account, kind, 40.0, LimitSource::ProxyHeader, at),
                    None,
                    NOW,
                )
                .await
                .expect("record a passive observation");
        }
    };
    // `covered`: both windows observed by the proxy a minute ago.
    record("claude:covered", WindowKind::Rolling5h, NOW - MINUTE).await;
    record("claude:covered", WindowKind::Weekly, NOW - MINUTE).await;
    // `partial`: only the 5-hour window.
    record("claude:partial", WindowKind::Rolling5h, NOW - MINUTE).await;
    // `stale`: both windows, but an hour old (the budget is 15 minutes).
    record("claude:stale", WindowKind::Rolling5h, NOW - HOUR).await;
    record("claude:stale", WindowKind::Weekly, NOW - HOUR).await;

    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![
            fixed_account("covered"),
            fixed_account("partial"),
            fixed_account("stale"),
        ])),
        vec![collector.clone()],
    );
    let report = scheduler.tick().await;
    assert_eq!(report.skipped_fresh, 1, "{report:?}");
    assert_eq!(
        collector.calls_of("claude:covered"),
        0,
        "fresh passive windows suppress the call"
    );
    assert_eq!(collector.calls_of("claude:partial"), 1);
    assert_eq!(collector.calls_of("claude:stale"), 1);
    // The skip is recomputed: the account is due again later, not now.
    let state = harness.state("claude:covered", "fixture.api").await;
    assert!(state.next_due_at_ms.expect("a due time") > NOW);
    assert_eq!(scheduler.tick().await.calls, 0);
}

/// The cheapest collector owns an account; a more expensive one runs only
/// when the cheaper cannot serve it (here: the stored access credential
/// expired, awaiting the agent's own refresh).
#[tokio::test]
async fn test_scheduler_falls_back_to_a_costlier_collector_only_when_needed() {
    let harness = Harness::new().await;
    let api = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let browser = Arc::new(FixtureCollector::new(
        "fixture.browser",
        CollectorRank::BrowserPage,
        "claude.example.com",
    ));
    api.answer("claude:healthy", vec![Answer::Window(10.0)]);
    api.answer(
        "claude:expired",
        vec![Answer::Error(
            CollectError::CredentialExpiredAwaitingAgentRefresh,
        )],
    );
    let settings = AccountLimitsSettings {
        refresh_enabled: true,
        browser_enabled: true,
        ..AccountLimitsSettings::default()
    };
    let scheduler = harness.scheduler(
        Arc::new(move || Ok(settings.clone())),
        Arc::new(FixedAccounts(vec![
            fixed_account("healthy"),
            fixed_account("expired"),
        ])),
        vec![browser.clone(), api.clone()],
    );
    scheduler.tick().await;
    assert_eq!(api.calls_of("claude:healthy"), 1);
    assert_eq!(
        browser.calls_of("claude:healthy"),
        0,
        "the cheaper collector served it"
    );
    assert_eq!(api.calls_of("claude:expired"), 1);
    assert_eq!(
        browser.calls_of("claude:expired"),
        1,
        "the browser stood in"
    );
    harness.advance(10 * MINUTE);
    scheduler.tick().await;
    assert_eq!(
        browser.calls_of("claude:healthy"),
        0,
        "still not due for the browser"
    );
}

/// Manual refresh (the AL11 entry point) calls even with refresh disabled
/// and before the account is due, but is refused during a backoff and when
/// the host's minute is spent, saying why and until when.
#[tokio::test]
async fn test_manual_refresh_respects_backoff_and_reports_why() {
    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    collector.answer(
        "claude:manual",
        vec![
            Answer::Window(10.0),
            Answer::Error(CollectError::Throttled {
                retry_after: Some(Duration::from_secs(300)),
            }),
            Answer::Window(10.0),
        ],
    );
    // Unattended refresh off, the staleness trigger (AL25) included: only
    // the manual refreshes call.
    let disabled: Arc<dyn SettingsSource> = Arc::new(|| {
        Ok(AccountLimitsSettings {
            auto_refresh: false,
            ..AccountLimitsSettings::default()
        })
    });
    let mut accounts = vec![fixed_account("manual")];
    accounts.extend((0..6).map(|index| fixed_account(&format!("other-{index}"))));
    let scheduler = harness.scheduler(
        disabled,
        Arc::new(FixedAccounts(accounts)),
        vec![collector.clone()],
    );

    assert_eq!(
        scheduler.tick().await.calls,
        0,
        "refresh disabled: no unattended call"
    );
    assert_eq!(
        scheduler.refresh_account("claude:manual").await,
        ManualRefreshOutcome::Called {
            collector: "fixture.api",
            outcome: CollectorOutcome::Ok,
            windows: 1
        }
    );
    // Not due for 30 minutes, but a manual refresh is an explicit request.
    harness.advance(MINUTE);
    assert_eq!(
        scheduler.refresh_account("claude:manual").await,
        ManualRefreshOutcome::Called {
            collector: "fixture.api",
            outcome: CollectorOutcome::Throttled,
            windows: 0
        }
    );
    let throttled_at = NOW + MINUTE;
    assert_eq!(
        scheduler.refresh_account("claude:manual").await,
        ManualRefreshOutcome::Refused(RefreshRefusal::Backoff {
            until_ms: throttled_at + 300_000
        })
    );
    assert_eq!(collector.calls(), 2, "the refused refresh made no call");

    // Spend the host's minute on six other accounts.
    harness.advance(5 * MINUTE);
    for index in 0..5 {
        scheduler.refresh_account(&format!("claude:other-{index}")).await;
    }
    assert!(matches!(
        scheduler.refresh_account("claude:manual").await,
        ManualRefreshOutcome::Called { .. }
    ));
    assert_eq!(
        scheduler.refresh_account("claude:other-5").await,
        ManualRefreshOutcome::Refused(RefreshRefusal::HostCap {
            retry_at_ms: throttled_at + 5 * MINUTE + MINUTE
        })
    );
    assert_eq!(
        scheduler.refresh_account("claude:nobody").await,
        ManualRefreshOutcome::Refused(RefreshRefusal::UnknownAccount)
    );
}

/// A collector whose first call panics and whose later calls never answer
/// (a provider that accepts the connection and then hangs).
#[derive(Default)]
struct PanickingThenHangingCollector {
    calls: AtomicUsize,
}

#[async_trait]
impl AccountLimitCollector for PanickingThenHangingCollector {
    fn id(&self) -> CollectorId {
        CollectorId("fixture.hanging")
    }
    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }
    fn supports(&self, _account: &AccountRef) -> bool {
        true
    }
    fn host(&self, _account: &AccountRef) -> String {
        "hang.example.com".into()
    }
    async fn collect(
        &self,
        _account: &AccountRef,
        _ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("fixture: a defect in a collector");
        }
        std::future::pending().await
    }
}

/// A tick that panics does not end the scheduler: the next tick runs and
/// calls again. Shutting down while a call hangs returns at once instead of
/// waiting for the call, so a daemon exit or hot upgrade is never held up by
/// a provider.
#[tokio::test]
async fn test_scheduler_survives_a_panicking_tick_and_shuts_down_during_a_hung_call() {
    let harness = Harness::new().await;
    let collector = Arc::new(PanickingThenHangingCollector::default());
    let scheduler = Arc::new(harness.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![fixed_account("hang")])),
        vec![collector.clone()],
    ));
    let handle = spawn_account_limits_scheduler(scheduler.clone(), Duration::from_millis(10));

    // The first call panicked before any state was saved, so the account is
    // still due and the next tick calls it again; that call hangs.
    eventually("a call after the panicking tick", || {
        collector.calls.load(Ordering::SeqCst) >= 2
    })
    .await;

    let ticks = tokio::time::timeout(Duration::from_secs(10), handle.shutdown())
        .await
        .expect("shutdown does not wait for the hung call");
    assert!(ticks >= 1, "the panicking tick was counted: {ticks}");
}

/// The Claude leg of milestone AL12's guarantee that collectors never use a
/// refresh token. `account_ref_for`, the builder the daemon runtime uses,
/// builds the `AccountRef` of a stored Claude login whose access token has
/// expired and whose refresh token is valid. The production Anthropic
/// collector answers `CredentialExpiredAwaitingAgentRefresh` without a
/// request; a manual refresh and an unattended tick report the same and make
/// no call either; the fixture's token endpoint (`POST /v1/oauth/token`)
/// records zero calls; and the stored credential file is byte-identical
/// afterwards. The ChatGPT and Gemini legs are milestone AL12b.
#[tokio::test]
async fn test_api_collectors_never_use_refresh_tokens() {
    let provider_state =
        ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, provider) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        provider_state.clone(),
    )
    .await
    .expect("serve the fixture provider");

    let harness = Harness::new().await;
    let registry = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let account = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let mut accounts = AccountRegistry::new();
    accounts.add_account(account.clone());
    ah_credentials::storage::save_registry(&registry, &accounts)
        .await
        .expect("write the fixture registry");
    // Expired an hour before the test clock's now; the refresh token is good.
    ah_credentials::storage::write_account_credentials(
        &registry,
        &account,
        &serde_json::json!({ "claudeAiOauth": {
            "accessToken": ACCESS_MARKER,
            "refreshToken": REFRESH_MARKER,
            "expiresAt": NOW - HOUR,
            "scopes": ["user:inference", "user:profile"],
        }}),
        None,
        None,
    )
    .await
    .expect("write the fixture credential");
    let path = ah_credentials::storage::credential_file_path(
        &registry,
        &account.name,
        &account.agent,
        false,
    )
    .expect("the credential path");
    let before = std::fs::read(&path).expect("read the stored credential");

    let reference = ah_credentials::account_limits::account_ref_for(&registry, &account)
        .await
        .expect("a reference");
    assert_eq!(reference.access_expires_at_ms, Some(NOW - HOUR));
    assert!(
        reference.headers.iter().all(|(_, value)| !value.contains(REFRESH_MARKER)),
        "the refresh token is never in the reference"
    );
    let collector = Arc::new(AnthropicOauthUsageCollector::with_base_url(&format!(
        "http://{address}"
    )));
    assert_eq!(
        collector
            .collect(
                &reference,
                &CollectContext {
                    device_id: DEVICE.into(),
                    now_ms: NOW,
                },
            )
            .await,
        Err(CollectError::CredentialExpiredAwaitingAgentRefresh)
    );

    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry.clone())),
        vec![collector],
    );
    assert_eq!(
        scheduler.refresh_account("claude:work-a").await,
        ManualRefreshOutcome::Refused(RefreshRefusal::AwaitingAgentRefresh),
        "a manual refresh says the agent must refresh the credential"
    );
    harness.advance(HOUR);
    scheduler.tick().await;

    let calls = provider_state.usage_calls();
    assert_eq!(
        calls.get("anthropic").copied().unwrap_or(0),
        0,
        "no usage call"
    );
    assert_eq!(
        calls
            .get(ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS)
            .copied()
            .unwrap_or(0),
        0,
        "no call to the token endpoint"
    );
    assert_eq!(
        std::fs::read(&path).expect("read the stored credential"),
        before,
        "the stored credential is untouched"
    );

    // Positive control: the token endpoint's counter does count, under the
    // key read above, so the zero is evidence and not a misnamed key or a
    // route the fixture does not serve. A collector that refreshed (for
    // example `collect` posting to `/v1/oauth/token` when the access token
    // has expired; checked 2026-10-23 by a temporary patch) is caught here.
    let control = reqwest::Client::new()
        .post(format!("http://{address}/v1/oauth/token"))
        .body("grant_type=refresh_token")
        .send()
        .await
        .expect("reach the fixture token endpoint");
    assert_eq!(control.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        provider_state
            .usage_calls()
            .get(ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS)
            .copied(),
        Some(1),
        "the token endpoint counts a call"
    );
    provider.abort();
}

/// A 403 from the usage endpoint says the credential may not read it, not
/// that the credential is bad: a login granted `user:inference` but not
/// `user:profile` still serves inference. The production Anthropic collector
/// against the fixture provider answering 403 records `unsupported` with the
/// code `no_usage_scope`; no signed-in verdict is written and nothing stops
/// the account, so a manual refresh is not refused as `invalid`. A login
/// whose stored scopes are known to lack `user:profile` is never called at
/// all, by a tick or a manual refresh (Claude Code does not call the
/// endpoint with one either).
#[tokio::test]
async fn test_scheduler_keeps_an_inference_credential_on_a_usage_403() {
    let provider_state =
        ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    provider_state.set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
        ah_cred_test_server::usage::UsageFixture::Anthropic,
        ah_cred_test_server::usage::UsageReply::forbidden(),
    ));
    let (address, provider) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        provider_state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    let usage_calls = || provider_state.usage_calls().get("anthropic").copied().unwrap_or(0);

    // A login whose scopes are not stored: called, and the 403 is kept apart
    // from a credential verdict.
    let harness = Harness::new().await;
    let (registry, account) = seed_registry(harness.dir.path()).await;
    let api = Arc::new(AnthropicOauthUsageCollector::with_base_url(&format!(
        "http://{address}"
    )));
    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry.clone())),
        vec![api],
    );
    scheduler.tick().await;
    assert_eq!(usage_calls(), 1, "one call");
    let state = harness.state("claude:work-a", "anthropic.oauth_usage").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Unsupported));
    assert_eq!(state.last_error_code.as_deref(), Some("no_usage_scope"));
    let facts = harness
        .store()
        .credential_facts(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read the facts");
    assert!(
        facts.iter().all(|facts| !matches!(
            facts.signed_in,
            SignedInState::Invalid | SignedInState::SignedOut
        )),
        "no credential verdict: {facts:?}"
    );
    let outcome = scheduler.refresh_account("claude:work-a").await;
    assert!(
        !matches!(
            outcome,
            ManualRefreshOutcome::Refused(RefreshRefusal::Stopped { .. })
        ),
        "the account is not stopped: {outcome:?}"
    );

    // The same login, now stating it lacks `user:profile`: never called.
    ah_credentials::storage::write_account_credentials(
        &registry,
        &account,
        &serde_json::json!({ "claudeAiOauth": {
            "accessToken": ACCESS_MARKER,
            "refreshToken": REFRESH_MARKER,
            "expiresAt": NOW + 365 * 24 * HOUR,
            "scopes": ["user:inference"],
        }}),
        None,
        None,
    )
    .await
    .expect("rewrite the fixture credential");
    let before = usage_calls();
    assert_eq!(
        scheduler.prepare_refresh("claude:work-a", None).await.map(|_| ()),
        Err(RefreshRefusal::NoCollector),
        "a manual refresh has no collector for it"
    );
    harness.advance(7 * 24 * HOUR);
    scheduler.tick().await;
    assert_eq!(
        usage_calls(),
        before,
        "no call with a known scopeless login"
    );
    provider.abort();
}

/// The `refresh_finished` event of `refresh_id` for `account_id` on `events`
/// (bounded wait).
async fn manual_refresh_finished(
    events: &mut tokio::sync::broadcast::Receiver<
        ah_rest_server::account_limits::manual::RefreshEvent,
    >,
    refresh_id: &str,
) -> ah_rest_api_contract::AccountLimitsRefreshFinished {
    use ah_rest_server::account_limits::manual::RefreshEvent;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match events.recv().await.expect("the refresh event channel") {
                RefreshEvent::Finished(finished) if finished.refresh_id == refresh_id => {
                    return finished;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("refresh_finished within 30 s")
}

/// A looping client cannot hammer the provider through the manual-refresh
/// POSTs (`ManualRefresh`, which both REST routes drive). With the clock
/// held still and unattended refresh off, 20 POSTs for one account, each
/// awaited to its `refresh_finished`, make exactly `HOST_CALLS_PER_MINUTE`
/// calls; the rest are refused before anything runs with `host_cap` and the
/// time a slot frees up. The all-accounts route is refused the same way.
/// Once the provider throttles, every POST during the backoff is refused
/// `backoff` and calls nothing.
#[tokio::test]
async fn test_manual_refresh_post_storm_respects_the_host_cap_and_backoff() {
    use ah_rest_server::account_limits::manual::{ManualRefresh, RefreshError};

    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let unattended_off: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let scheduler = Arc::new(harness.scheduler(
        unattended_off,
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    manual.install(scheduler);
    let mut events = manual.subscribe().expect("refresh events");

    let mut accepted = 0;
    let mut host_capped = 0;
    for _ in 0..20 {
        match manual.refresh_account("claude:work-a", Default::default()).await {
            Ok(started) => {
                accepted += 1;
                let finished = manual_refresh_finished(&mut events, &started.refresh_id).await;
                assert_eq!(finished.outcome, "ok", "{finished:?}");
            }
            Err(RefreshError::Refused(refused)) => {
                host_capped += 1;
                assert_eq!(refused.reason, "host_cap", "{refused:?}");
                let until_ms = refused.until_ms.expect("when a slot frees up");
                assert!(
                    (NOW..=NOW + MINUTE).contains(&(until_ms - MINUTE)),
                    "{until_ms}"
                );
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(
        collector.calls(),
        ah_account_limits::schedule::HOST_CALLS_PER_MINUTE,
        "the per-host cap holds against a POST storm"
    );
    assert_eq!(accepted, ah_account_limits::schedule::HOST_CALLS_PER_MINUTE);
    assert_eq!(
        host_capped,
        20 - ah_account_limits::schedule::HOST_CALLS_PER_MINUTE
    );
    let all = manual.refresh_all(Default::default()).await.expect("always 202");
    assert!(all.accounts.is_empty(), "{all:?}");
    assert_eq!(all.skipped.len(), 1, "{all:?}");
    assert_eq!(all.skipped[0].reason, "host_cap");

    // A minute later the provider throttles for ten minutes.
    harness.advance(MINUTE + 1);
    collector.answer(
        "claude:work-a",
        vec![Answer::Error(CollectError::Throttled {
            retry_after: Some(Duration::from_secs(600)),
        })],
    );
    let started = manual
        .refresh_account("claude:work-a", Default::default())
        .await
        .expect("a slot is free again");
    let finished = manual_refresh_finished(&mut events, &started.refresh_id).await;
    assert_eq!(finished.outcome, "throttled", "{finished:?}");
    let calls = collector.calls();
    for _ in 0..20 {
        match manual.refresh_account("claude:work-a", Default::default()).await {
            Err(RefreshError::Refused(refused)) => assert_eq!(refused.reason, "backoff"),
            other => panic!("refused during the backoff, got {other:?}"),
        }
    }
    assert_eq!(collector.calls(), calls, "no call during the backoff");
}

/// A collector whose calls wait until the test opens its gate.
struct GatedCollector {
    gate: tokio::sync::Semaphore,
    calls: AtomicUsize,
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
        "gated.example.com".to_string()
    }
    fn expected_windows(&self, _account: &AccountRef) -> Vec<(WindowKind, String)> {
        Vec::new()
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _permit = self.gate.acquire().await.expect("the gate");
        Ok(CollectedLimits {
            windows: vec![observation(
                &account.account_id,
                WindowKind::Rolling5h,
                20.0,
                LimitSource::ProviderApi,
                ctx.now_ms,
            )],
            facts: None,
            retry_after: None,
            variant: None,
            member_drifts: Vec::new(),
        })
    }
}

/// A collector that serves either the accounts with a browser profile (a
/// slow rank-4 collection, held at a gate until the test opens it) or those
/// without one (an immediate rank-2 answer), recording whom it collected.
struct SplitCollector {
    browser: bool,
    gate: tokio::sync::Semaphore,
    collected: Mutex<Vec<String>>,
}

impl SplitCollector {
    fn new(browser: bool) -> Self {
        Self {
            browser,
            gate: tokio::sync::Semaphore::new(0),
            collected: Mutex::new(Vec::new()),
        }
    }

    fn collected(&self) -> usize {
        self.collected.lock().unwrap().len()
    }
}

#[async_trait]
impl AccountLimitCollector for SplitCollector {
    fn id(&self) -> CollectorId {
        CollectorId(if self.browser {
            "fixture.slow_browser"
        } else {
            "fixture.api"
        })
    }
    fn rank(&self) -> CollectorRank {
        if self.browser {
            CollectorRank::BrowserPage
        } else {
            CollectorRank::ProviderApi
        }
    }
    fn supports(&self, account: &AccountRef) -> bool {
        account.browser_profile.is_some() == self.browser
    }
    // One API host per account, so the per-host minute cap (6 calls) is not
    // what holds the eight API accounts back.
    fn host(&self, account: &AccountRef) -> String {
        if self.browser {
            "browser.example.com".to_string()
        } else {
            format!("{}.api.example.com", account.account_name)
        }
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        self.collected.lock().unwrap().push(account.account_id.clone());
        if self.browser {
            let _permit = self.gate.acquire().await.expect("the gate");
        }
        Ok(CollectedLimits {
            windows: vec![observation(
                &account.account_id,
                WindowKind::Rolling5h,
                20.0,
                LimitSource::ProviderApi,
                ctx.now_ms,
            )],
            facts: None,
            retry_after: None,
            variant: None,
            member_drifts: Vec::new(),
        })
    }
}

/// Milestone AL13: a slow browser collection (it paces itself and may take
/// two minutes) does not hold back the other accounts' provider API
/// collections in the same tick, even past the first `ACCOUNT_CONCURRENCY`
/// (8) accounts: every API account is collected while the browser one is
/// still running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_slow_browser_collection_does_not_hold_back_other_accounts() {
    let harness = Harness::new().await;
    let mut slow = fixed_account("slow");
    slow.account.browser_profile = Some("slow-profile".to_string());
    let mut accounts = vec![slow];
    accounts.extend((0..8).map(|index| fixed_account(&format!("fast-{index}"))));
    let browser = Arc::new(SplitCollector::new(true));
    let api = Arc::new(SplitCollector::new(false));
    let settings: Arc<dyn SettingsSource> = {
        let settings = AccountLimitsSettings {
            refresh_enabled: true,
            browser_enabled: true,
            collectors: vec![
                ah_config_types::account_limits::AccountLimitsCollectorKind::ProviderApi,
                ah_config_types::account_limits::AccountLimitsCollectorKind::BrowserPage,
            ],
            ..AccountLimitsSettings::default()
        };
        Arc::new(move || Ok(settings.clone()))
    };
    let scheduler = Arc::new(harness.scheduler(
        settings,
        Arc::new(FixedAccounts(accounts)),
        vec![browser.clone(), api.clone()],
    ));
    let tick = tokio::spawn({
        let scheduler = scheduler.clone();
        async move { scheduler.tick().await }
    });
    eventually("the browser collection to start", || {
        browser.collected() == 1
    })
    .await;
    eventually(
        "every API account while the browser collection runs",
        || api.collected() == 8,
    )
    .await;
    assert!(
        !tick.is_finished(),
        "the browser collection is still running"
    );
    browser.gate.add_permits(1);
    let report = tick.await.expect("the tick");
    assert_eq!(report.calls, 9, "{report:?}");
}

/// POSTs for an account whose refresh is still running, concurrent or
/// sequential, answer that refresh's id and make no second call; the
/// all-accounts route lists the account as `in_progress`. Once it finishes,
/// a new POST starts a new refresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_manual_refresh_dedupes_posts_for_a_running_refresh() {
    use ah_rest_server::account_limits::manual::ManualRefresh;

    let harness = Harness::new().await;
    let collector = Arc::new(GatedCollector {
        gate: tokio::sync::Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let scheduler = Arc::new(harness.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    manual.install(scheduler);
    let mut events = manual.subscribe().expect("refresh events");

    let (first, second) = tokio::join!(
        manual.refresh_account("claude:work-a", Default::default()),
        manual.refresh_account("claude:work-a", Default::default()),
    );
    let first = first.expect("accepted");
    let second = second.expect("accepted");
    assert_eq!(first.refresh_id, second.refresh_id, "one refresh");
    eventually("the call to start", || {
        collector.calls.load(Ordering::SeqCst) == 1
    })
    .await;
    let third = manual
        .refresh_account("claude:work-a", Default::default())
        .await
        .expect("accepted");
    assert_eq!(third.refresh_id, first.refresh_id, "still the running one");
    let all = manual.refresh_all(Default::default()).await.expect("always 202");
    assert!(all.accounts.is_empty(), "{all:?}");
    assert_eq!(all.skipped[0].reason, "in_progress", "{all:?}");

    collector.gate.add_permits(1);
    let finished = manual_refresh_finished(&mut events, &first.refresh_id).await;
    assert_eq!(finished.outcome, "ok", "{finished:?}");
    assert_eq!(
        collector.calls.load(Ordering::SeqCst),
        1,
        "one call for three POSTs"
    );

    collector.gate.add_permits(1);
    let next = manual
        .refresh_account("claude:work-a", Default::default())
        .await
        .expect("accepted");
    assert_ne!(
        next.refresh_id, first.refresh_id,
        "a new refresh once it ended"
    );
    manual_refresh_finished(&mut events, &next.refresh_id).await;
    assert_eq!(collector.calls.load(Ordering::SeqCst), 2);
}

/// An unsigned JWS whose claims are `claims`: the shape of a Codex access
/// token, whose `exp` claim is its expiry (AL6). The signature part is a
/// placeholder; nothing verifies it.
fn unsigned_jwt(claims: serde_json::Value) -> String {
    use base64::Engine as _;
    let encode = |value: &serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
    };
    format!(
        "{}.{}.fixture-signature",
        encode(&serde_json::json!({"alg": "none"})),
        encode(&claims)
    )
}

/// Milestone AL12b, the ChatGPT and Gemini legs of
/// `test_api_collectors_never_use_refresh_tokens`. `account_ref_for`, the
/// builder the daemon runtime uses, builds the `AccountRef` of a stored Codex
/// ChatGPT login and of a stored Gemini CLI login, each with an access token
/// that expired an hour before the test clock's now and a valid refresh
/// token. Neither reference holds the refresh token; both production
/// collectors answer `CredentialExpiredAwaitingAgentRefresh` without a
/// request; a manual refresh of each is refused `AwaitingAgentRefresh` and a
/// tick calls nothing; the fixture's usage endpoints and its OpenAI and
/// Google token endpoints record zero calls (the counters are proven to count
/// at the end); and both credential files are byte-identical afterwards.
#[tokio::test]
async fn test_api_collectors_never_use_refresh_tokens_chatgpt_and_gemini() {
    use ah_cred_test_server::usage::{GOOGLE_OAUTH_TOKEN_CALLS, OPENAI_OAUTH_TOKEN_CALLS};
    const CODEX_REFRESH: &str = "AL12BMARKER-scheduler-codex-refresh-9c8b";
    const GEMINI_ACCESS: &str = "ya29.AL12BMARKER-scheduler-gemini-access-7d6e";
    const GEMINI_REFRESH: &str = "1//AL12BMARKER-scheduler-gemini-refresh-5f4a";

    let provider_state =
        ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, provider) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        provider_state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    let base_url = format!("http://{address}");

    let harness = Harness::new().await;
    let registry = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let codex = Account::new("work-c".to_string(), AgentSoftware::Codex);
    let gemini = Account::new("work-g".to_string(), AgentSoftware::Gemini);
    let mut accounts = AccountRegistry::new();
    accounts.add_account(codex.clone());
    accounts.add_account(gemini.clone());
    ah_credentials::storage::save_registry(&registry, &accounts)
        .await
        .expect("write the fixture registry");
    // Each access token expired an hour before the test clock's now; each
    // refresh token is good.
    let expired_ms = NOW - HOUR;
    let codex_access = unsigned_jwt(serde_json::json!({ "exp": expired_ms / 1000 }));
    let credentials = [
        (
            &codex,
            serde_json::json!({ "auth_mode": "chatgpt", "tokens": {
                "access_token": codex_access,
                "refresh_token": CODEX_REFRESH,
                "account_id": "acct-fixture-al12b-scheduler",
            }}),
        ),
        (
            &gemini,
            serde_json::json!({ "oauth_creds.json": {
                "access_token": GEMINI_ACCESS,
                "refresh_token": GEMINI_REFRESH,
                "token_type": "Bearer",
                "expiry_date": expired_ms,
            }}),
        ),
    ];
    let mut before = Vec::new();
    for (account, payload) in &credentials {
        ah_credentials::storage::write_account_credentials(&registry, account, payload, None, None)
            .await
            .expect("write the fixture credential");
        let path = ah_credentials::storage::credential_file_path(
            &registry,
            &account.name,
            &account.agent,
            false,
        )
        .expect("the credential path");
        let bytes = std::fs::read(&path).expect("read the stored credential");
        before.push((path, bytes));
    }

    let chatgpt_collector = Arc::new(ChatgptWhamUsageCollector::with_base_url(&base_url));
    let gemini_collector = Arc::new(GoogleCodeAssistQuotaCollector::with_base_url(&base_url));
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: NOW,
    };
    for (account, refresh_token, collector) in [
        (
            &codex,
            CODEX_REFRESH,
            chatgpt_collector.clone() as Arc<dyn AccountLimitCollector>,
        ),
        (
            &gemini,
            GEMINI_REFRESH,
            gemini_collector.clone() as Arc<dyn AccountLimitCollector>,
        ),
    ] {
        let reference = ah_credentials::account_limits::account_ref_for(&registry, account)
            .await
            .expect("a reference");
        assert_eq!(
            reference.access_expires_at_ms,
            Some(expired_ms),
            "{}",
            account.name
        );
        assert!(
            reference.headers.iter().all(|(_, value)| !value.contains(refresh_token)),
            "{}: the refresh token is never in the reference",
            account.name
        );
        assert!(collector.supports(&reference), "{}", account.name);
        assert_eq!(
            collector.collect(&reference, &ctx).await,
            Err(CollectError::CredentialExpiredAwaitingAgentRefresh),
            "{}",
            account.name
        );
    }

    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry.clone())),
        vec![chatgpt_collector, gemini_collector],
    );
    for account_id in ["codex:work-c", "gemini:work-g"] {
        assert_eq!(
            scheduler.refresh_account(account_id).await,
            ManualRefreshOutcome::Refused(RefreshRefusal::AwaitingAgentRefresh),
            "{account_id}: a manual refresh says the agent must refresh the credential"
        );
    }
    harness.advance(HOUR);
    scheduler.tick().await;

    let calls = provider_state.usage_calls();
    for key in [
        "chatgpt",
        "gemini",
        "gemini_load_code_assist",
        OPENAI_OAUTH_TOKEN_CALLS,
        GOOGLE_OAUTH_TOKEN_CALLS,
    ] {
        assert_eq!(
            calls.get(key).copied().unwrap_or(0),
            0,
            "no call under {key}"
        );
    }
    for (path, bytes) in &before {
        assert_eq!(
            &std::fs::read(path).expect("read the stored credential"),
            bytes,
            "the stored credential {} is untouched",
            path.display()
        );
    }

    // Positive control: each token endpoint's counter counts, under the key
    // read above, so the zeros are evidence and not a misnamed key or a route
    // the fixture does not serve.
    let client = reqwest::Client::new();
    for (path, key) in [
        ("/oauth/token", OPENAI_OAUTH_TOKEN_CALLS),
        ("/token", GOOGLE_OAUTH_TOKEN_CALLS),
    ] {
        let control = client
            .post(format!("{base_url}{path}"))
            .body("grant_type=refresh_token")
            .send()
            .await
            .expect("reach the fixture token endpoint");
        assert_eq!(control.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(
            provider_state.usage_calls().get(key).copied(),
            Some(1),
            "the token endpoint {path} counts a call"
        );
    }
    provider.abort();
}

/// Review of milestone AL12b: the per-host cap bounds *calls* to a provider
/// host (spec § Refresh scheduler, "at most 6 calls per minute per host"),
/// and a Code Assist collection is two calls (`loadCodeAssist`, then
/// `retrieveUserQuota`). A collector that declares two calls per collection
/// therefore gets three collections a minute, unattended and manual alike;
/// a refused manual refresh says when the two slots it needs are free.
/// Before the fix every collection took one slot, so six two-call
/// collections (twelve calls) went to one host in a minute.
#[tokio::test]
async fn test_scheduler_host_cap_counts_every_call_of_a_collection() {
    use ah_account_limits::schedule::HOST_CALLS_PER_MINUTE;
    use ah_rest_server::account_limits::manual::{ManualRefresh, RefreshError};

    // Unattended: ten accounts behind a two-call collector on one host.
    let crowded = Harness::new().await;
    let collector = Arc::new(
        FixtureCollector::new(
            "fixture.two_calls",
            CollectorRank::ProviderApi,
            "rpc.example.com",
        )
        .calling(2),
    );
    let accounts: Vec<ScheduledAccount> =
        (0..10).map(|index| fixed_account(&format!("work-{index:02}"))).collect();
    let scheduler = crowded.scheduler(
        enabled(),
        Arc::new(FixedAccounts(accounts)),
        vec![collector.clone()],
    );
    let first = scheduler.tick().await;
    assert_eq!(
        (first.calls, first.deferred_by_host_cap),
        (HOST_CALLS_PER_MINUTE / 2, 10 - HOST_CALLS_PER_MINUTE / 2),
        "two slots per collection: {first:?}"
    );
    crowded.advance(30_000);
    assert_eq!(
        scheduler.tick().await.calls,
        0,
        "the minute's calls are spent"
    );
    crowded.advance(30_000);
    assert_eq!(scheduler.tick().await.calls, HOST_CALLS_PER_MINUTE / 2);
    assert_eq!(collector.calls(), HOST_CALLS_PER_MINUTE);

    // Manual: a POST storm gets three collections, then `host_cap` with
    // the time both slots are free again.
    let harness = Harness::new().await;
    let collector = Arc::new(
        FixtureCollector::new(
            "fixture.two_calls",
            CollectorRank::ProviderApi,
            "rpc.example.com",
        )
        .calling(2),
    );
    let unattended_off: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let scheduler = Arc::new(harness.scheduler(
        unattended_off,
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    manual.install(scheduler);
    let mut events = manual.subscribe().expect("refresh events");
    let mut accepted = 0;
    for _ in 0..10 {
        match manual.refresh_account("claude:work-a", Default::default()).await {
            Ok(started) => {
                accepted += 1;
                let finished = manual_refresh_finished(&mut events, &started.refresh_id).await;
                assert_eq!(finished.outcome, "ok", "{finished:?}");
            }
            Err(RefreshError::Refused(refused)) => {
                assert_eq!(refused.reason, "host_cap", "{refused:?}");
                assert_eq!(refused.until_ms, Some(NOW + MINUTE), "{refused:?}");
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(accepted, HOST_CALLS_PER_MINUTE / 2);
    assert_eq!(collector.calls(), HOST_CALLS_PER_MINUTE / 2);
    harness.advance(MINUTE + 1);
    let started = manual
        .refresh_account("claude:work-a", Default::default())
        .await
        .expect("both slots are free again");
    manual_refresh_finished(&mut events, &started.refresh_id).await;
    assert_eq!(collector.calls(), HOST_CALLS_PER_MINUTE / 2 + 1);
}

/// "Refresh all" refreshes every account it accepted, under the per-host
/// cap (milestone AL44; issue
/// `issues/2026-10-31-refresh-all-leaves-rows-stale-past-the-per-host-cap-and-an-idle-reading-never-replaces-a-rolled-over-window.org`).
/// Eight accounts on one host pass the POST's check (a slot is free when it
/// is made), so all eight are accepted; the background run then meets the
/// cap after six calls. Before AL44 the last two ended `host_cap` and their
/// rows stayed stale; now the run waits for the minute's oldest call to
/// leave it and calls them, never more than six calls in any minute. The
/// injected clock's wait moves the clock instead of sleeping.
#[tokio::test]
async fn test_al44_refresh_all_waits_for_the_host_cap_instead_of_dropping_accounts() {
    use ah_account_limits::schedule::HOST_CALLS_PER_MINUTE;
    use ah_rest_server::account_limits::manual::ManualRefresh;

    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let accounts: Vec<ScheduledAccount> =
        (0..8).map(|index| fixed_account(&format!("work-{index:02}"))).collect();
    let unattended_off: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let scheduler = Arc::new(harness.scheduler(
        unattended_off,
        Arc::new(FixedAccounts(accounts)),
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    manual.install(scheduler);
    let mut events = manual.subscribe().expect("refresh events");

    let all = manual.refresh_all(Default::default()).await.expect("always 202");
    assert_eq!(all.accounts.len(), 8, "{all:?}");
    assert!(all.skipped.is_empty(), "{all:?}");
    let mut outcomes = BTreeMap::new();
    while outcomes.len() < 8 {
        let finished = manual_refresh_finished(&mut events, &all.refresh_id).await;
        outcomes.insert(finished.account_id.clone(), finished.outcome.clone());
    }
    assert!(
        outcomes.values().all(|outcome| outcome == "ok"),
        "every accepted account is refreshed: {outcomes:?}"
    );
    assert_eq!(collector.calls(), 8);
    // The cap held: no minute saw more than six calls.
    let times: Vec<i64> = collector.calls.lock().unwrap().iter().map(|(_, at)| *at).collect();
    for start in &times {
        let in_minute = times.iter().filter(|at| (*start..*start + MINUTE).contains(at)).count();
        assert!(in_minute <= HOST_CALLS_PER_MINUTE, "{times:?}");
    }
    assert!(
        harness.clock.now_ms() >= NOW + MINUTE,
        "the last two waited for the minute"
    );
}

/// A clock whose wait returns without moving it, and counts the waits: the
/// minute's calls never leave it, so a refresh that waits for the per-host
/// cap meets the cap again on every retry.
struct StuckClock {
    inner: Arc<ManualClock>,
    waits: AtomicUsize,
}

impl SchedulerClock for StuckClock {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn wait_until(
        &self,
        _at_ms: i64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.waits.fetch_add(1, Ordering::SeqCst);
        Box::pin(tokio::task::yield_now())
    }
}

/// The wait for the per-host cap is bounded (milestone AL44): when no slot
/// frees up, an accepted account waits twice, then ends `host_cap` with the
/// time a slot frees up, and the cap is never exceeded. Eight accounts on
/// one host: six are called, the other two wait twice each and end
/// `host_cap`.
#[tokio::test]
async fn test_al44_the_host_cap_wait_is_bounded_and_never_exceeds_the_cap() {
    use ah_account_limits::schedule::HOST_CALLS_PER_MINUTE;
    use ah_rest_server::account_limits::manual::ManualRefresh;

    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let accounts: Vec<ScheduledAccount> =
        (0..8).map(|index| fixed_account(&format!("work-{index:02}"))).collect();
    let unattended_off: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let clock = Arc::new(StuckClock {
        inner: harness.clock.clone(),
        waits: AtomicUsize::new(0),
    });
    let scheduler = Arc::new(AccountLimitsScheduler::new(SchedulerDeps {
        database: harness.database.clone(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: DEVICE.into(),
        settings: unattended_off,
        accounts: Arc::new(FixedAccounts(accounts)),
        sessions: Arc::new(DatabaseSessionActivity::new(
            harness.database.clone(),
            DEFAULT_TENANT_ID,
        )),
        collectors: vec![collector.clone()],
        clock: clock.clone(),
        jitter: Arc::new(FixedJitter(0.0)),
    }));
    let manual = ManualRefresh::default();
    manual.install(scheduler);
    let mut events = manual.subscribe().expect("refresh events");

    let all = manual.refresh_all(Default::default()).await.expect("always 202");
    assert_eq!(all.accounts.len(), 8, "{all:?}");
    let mut outcomes = Vec::new();
    while outcomes.len() < 8 {
        let finished = manual_refresh_finished(&mut events, &all.refresh_id).await;
        outcomes.push(finished.outcome.clone());
    }
    let ok = outcomes.iter().filter(|outcome| *outcome == "ok").count();
    let capped = outcomes.iter().filter(|outcome| *outcome == "host_cap").count();
    assert_eq!((ok, capped), (HOST_CALLS_PER_MINUTE, 2), "{outcomes:?}");
    assert_eq!(collector.calls(), HOST_CALLS_PER_MINUTE);
    assert_eq!(
        clock.waits.load(Ordering::SeqCst),
        2 * 2,
        "two waits per capped account"
    );
    assert_eq!(harness.clock.now_ms(), NOW, "no wait moved the clock");
}

/// A refresh that reads a rolled-over 5-hour window as idle (nothing used,
/// no reset: the Claude usage API's answer between windows) replaces the
/// rolled-over row, so the row is fresh and no longer presumed (milestone
/// AL44). Before AL44 the idle reading never replaced a row with a reset
/// time: the refresh reported `ok` with one window, and the row kept its
/// old observation time ("reset since", then stale).
#[tokio::test]
async fn test_al44_an_idle_refresh_replaces_a_rolled_over_window() {
    use ah_rest_server::account_limits::manual::ManualRefresh;

    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let mut stored = observation(
        "claude:work-a",
        WindowKind::Rolling5h,
        30.0,
        LimitSource::ProviderApi,
        NOW - 4 * HOUR,
    );
    stored.values.reset_at_ms = Some(NOW + HOUR);
    harness
        .store()
        .record_observation(DEFAULT_TENANT_ID, &stored, None, NOW - 4 * HOUR)
        .await
        .expect("record the old reading");
    // The window resets, and nothing reads the account for two hours.
    harness.advance(3 * HOUR);
    collector.answer("claude:work-a", vec![Answer::Idle]);
    let unattended_off: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let scheduler = Arc::new(harness.scheduler(
        unattended_off,
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    ));
    let manual = ManualRefresh::default();
    manual.install(scheduler);
    let mut events = manual.subscribe().expect("refresh events");
    let started = manual
        .refresh_account("claude:work-a", Default::default())
        .await
        .expect("accepted");
    let finished = manual_refresh_finished(&mut events, &started.refresh_id).await;
    assert_eq!((finished.outcome.as_str(), finished.windows), ("ok", 1));

    let latest = harness
        .store()
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("latest");
    let five_hour = latest
        .iter()
        .find(|row| row.values.window_kind == WindowKind::Rolling5h)
        .expect("the 5-hour row");
    assert_eq!(
        five_hour.values.observed_at_ms,
        harness.clock.now_ms(),
        "{five_hour:?}"
    );
    assert_eq!(five_hour.values.used_percent, Some(0.0));
    assert_eq!(five_hour.values.reset_at_ms, None);
    assert_eq!(
        ah_account_limits::classify_freshness(&five_hour.values, harness.clock.now_ms(), None),
        ah_account_limits::Freshness::Fresh
    );
}

/// A collector that reports the plan `pro` and, before it answers, has a
/// concurrent writer hold this device's facts row of the account locked and
/// change its access expiry, committing [`RACE_HOLD`] later: AL6's
/// recomputation writing while the scheduler records the plan.
struct RacingPlanCollector {
    pool: sqlx::AnyPool,
    writer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// How long the concurrent writer holds the row before it commits.
const RACE_HOLD: Duration = Duration::from_millis(500);

/// The access expiry the concurrent writer stores.
const RACED_EXPIRY_MS: i64 = NOW + 9 * HOUR;

#[async_trait]
impl AccountLimitCollector for RacingPlanCollector {
    fn id(&self) -> CollectorId {
        CollectorId("fixture.plan")
    }
    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }
    fn supports(&self, _account: &AccountRef) -> bool {
        true
    }
    fn host(&self, _account: &AccountRef) -> String {
        "plan.example.com".to_string()
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let (locked_tx, locked) = tokio::sync::oneshot::channel();
        let pool = self.pool.clone();
        let account_id = account.account_id.clone();
        let device_id = ctx.device_id.clone();
        *self.writer.lock().unwrap() = Some(tokio::spawn(async move {
            let mut tx = pool.begin().await.expect("begin the concurrent write");
            sqlx::query(
                "UPDATE account_credential_facts SET access_expires_at_ms = ?, \
                 observed_at_ms = ? WHERE org_id = ? AND account_id = ? AND device_id = ?",
            )
            .bind(RACED_EXPIRY_MS)
            .bind(NOW - 1)
            .bind(DEFAULT_TENANT_ID)
            .bind(account_id)
            .bind(device_id)
            .execute(&mut *tx)
            .await
            .expect("the concurrent write");
            locked_tx.send(()).expect("the collector waits");
            tokio::time::sleep(RACE_HOLD).await;
            tx.commit().await.expect("commit the concurrent write");
        }));
        locked.await.expect("the concurrent writer holds the row");
        Ok(CollectedLimits {
            windows: Vec::new(),
            facts: Some(ah_account_limits::CredentialFacts {
                account_id: account.account_id.clone(),
                device_id: ctx.device_id.clone(),
                signed_in: SignedInState::SignedIn,
                credential_kind: Some(CredentialKindFact::RotatingToken),
                access_expires_at_ms: None,
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some("pro".into()),
                last_verified_at_ms: None,
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: ctx.now_ms,
                source: LimitSource::ProviderApi,
                observation_id: ObservationId::generate(ctx.now_ms),
            }),
            retry_after: None,
            variant: None,
            member_drifts: Vec::new(),
        })
    }
}

/// Review of milestone AL12b: the scheduler records a reported plan tier on
/// this device's facts row, keeping the row's other facts, which AL6's
/// recomputation writes. Here a concurrent writer changes the access expiry
/// and holds the row while the scheduler records the plan. The stored row
/// must end with both the plan and the concurrent expiry. Before the fix
/// the scheduler read the row first and upserted its copy after the other
/// writer committed, so the older expiry came back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_scheduler_plan_write_keeps_a_concurrent_facts_change() {
    let harness = Harness::new().await;
    let seeded = ah_account_limits::CredentialFacts {
        account_id: "claude:work-a".into(),
        device_id: DEVICE.into(),
        signed_in: SignedInState::SignedIn,
        credential_kind: Some(CredentialKindFact::RotatingToken),
        access_expires_at_ms: Some(NOW + HOUR),
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: None,
        plan_tier: None,
        last_verified_at_ms: None,
        last_verify_result: None,
        refresh_urgency: None,
        factors: Vec::new(),
        observed_at_ms: NOW - HOUR,
        source: LimitSource::CredentialMetadata,
        observation_id: ObservationId::generate(NOW - HOUR),
    };
    assert!(
        harness
            .store()
            .upsert_credential_facts(DEFAULT_TENANT_ID, &seeded, NOW - HOUR)
            .await
            .expect("seed the facts row")
    );
    let collector = Arc::new(RacingPlanCollector {
        pool: harness.database.pool().clone(),
        writer: Mutex::new(None),
    });
    let unattended_off: Arc<dyn SettingsSource> = Arc::new(|| Ok(AccountLimitsSettings::default()));
    let scheduler = harness.scheduler(
        unattended_off,
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    );

    let started = std::time::Instant::now();
    let outcome = scheduler.refresh_account("claude:work-a").await;
    assert!(
        matches!(
            outcome,
            ManualRefreshOutcome::Called {
                outcome: CollectorOutcome::Ok,
                ..
            }
        ),
        "{outcome:?}"
    );
    // Vacuity guard: the scheduler's write waited for the concurrent one,
    // so the two really overlapped.
    assert!(
        started.elapsed() >= RACE_HOLD / 2,
        "{:?}",
        started.elapsed()
    );
    let writer = collector.writer.lock().unwrap().take().expect("the writer ran");
    writer.await.expect("the concurrent writer committed");

    let stored = harness
        .store()
        .credential_facts(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read the facts")
        .into_iter()
        .find(|facts| facts.device_id == DEVICE)
        .expect("this device's row");
    assert_eq!(stored.plan_tier.as_deref(), Some("pro"), "{stored:?}");
    assert_eq!(
        stored.access_expires_at_ms,
        Some(RACED_EXPIRY_MS),
        "the concurrent writer's expiry survives the plan write: {stored:?}"
    );
    assert_eq!(stored.source, LimitSource::ProviderApi);
}

/// Review of milestone AL12b: when a collector this device has would serve
/// the account but `credentials.account-limits.collectors` leaves its class
/// out, a manual refresh is refused `no_collector` with the detail
/// `collectors_disabled`, so the CLI and the WebUI blame the configuration
/// rather than the credential; nothing is called. With the class allowed the
/// same account refreshes, and an account no collector serves is still a
/// plain `no_collector`.
#[tokio::test]
async fn test_manual_refresh_says_when_the_configuration_disables_the_collector() {
    use ah_config_types::account_limits::AccountLimitsCollectorKind;
    use ah_rest_server::account_limits::scheduler::COLLECTORS_DISABLED;

    let harness = Harness::new().await;
    let collector = Arc::new(FixtureCollector::new(
        "fixture.api",
        CollectorRank::ProviderApi,
        "api.example.com",
    ));
    let browser_only = AccountLimitsSettings {
        collectors: vec![AccountLimitsCollectorKind::BrowserPage],
        ..AccountLimitsSettings::default()
    };
    let scheduler = harness.scheduler(
        Arc::new(move || Ok(browser_only.clone())),
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    );
    let refused = scheduler.refresh_account("claude:work-a").await;
    assert_eq!(
        refused,
        ManualRefreshOutcome::Refused(RefreshRefusal::CollectorsDisabled)
    );
    let ManualRefreshOutcome::Refused(refusal) = refused else {
        unreachable!()
    };
    assert_eq!(refusal.code(), "no_collector");
    assert_eq!(refusal.detail(), Some(COLLECTORS_DISABLED));
    assert_eq!(collector.calls(), 0, "nothing is called");

    // The class allowed: the same account refreshes.
    let allowed = harness.scheduler(
        Arc::new(|| Ok(AccountLimitsSettings::default())),
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        vec![collector.clone()],
    );
    assert!(matches!(
        allowed.refresh_account("claude:work-a").await,
        ManualRefreshOutcome::Called { .. }
    ));

    // No collector at all serves the account: a plain `no_collector`.
    let none = harness.scheduler(
        Arc::new(|| Ok(AccountLimitsSettings::default())),
        Arc::new(FixedAccounts(vec![fixed_account("work-a")])),
        Vec::new(),
    );
    let plain = none.refresh_account("claude:work-a").await;
    assert_eq!(
        plain,
        ManualRefreshOutcome::Refused(RefreshRefusal::NoCollector)
    );
    let ManualRefreshOutcome::Refused(refusal) = plain else {
        unreachable!()
    };
    assert_eq!(refusal.detail(), None);
}

/// Review of milestone AL12b, the other direction of
/// `test_scheduler_plan_write_keeps_a_concurrent_facts_change`: AL6's
/// recomputation keeps a plan a collector reported, and must not blank one
/// the scheduler records while it runs. Here the credential's expiry changed
/// (so the recomputation writes) and a concurrent writer holds this device's
/// row while it records the plan `pro`. The stored row must end with both
/// the new expiry and the plan. Before the fix the recomputation decided the
/// plan from the rows it read first and upserted after the other writer
/// committed, so the plan was lost until the next collection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_facts_recomputation_keeps_a_plan_recorded_concurrently() {
    use ah_rest_server::account_limits_facts::recompute_credential_facts;

    let harness = Harness::new().await;
    let config = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let account = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let mut registry = AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    let write = |expires_at_ms: i64| {
        let config = config.clone();
        let account = account.clone();
        async move {
            ah_credentials::storage::write_account_credentials(
                &config,
                &account,
                &serde_json::json!({ "claudeAiOauth": {
                    "accessToken": ACCESS_MARKER,
                    "refreshToken": REFRESH_MARKER,
                    "expiresAt": expires_at_ms,
                }}),
                None,
                None,
            )
            .await
            .expect("write the fixture credential");
        }
    };
    write(NOW + 30 * 24 * HOUR).await;
    let first = recompute_credential_facts(&harness.database, &config, DEVICE, DEFAULT_TENANT_ID)
        .await
        .expect("the first recomputation");
    assert_eq!(first.stored, 1, "{first:?}");
    // The credential changes, so the next recomputation writes the row.
    let renewed_ms = NOW + 31 * 24 * HOUR;
    write(renewed_ms).await;

    let (locked_tx, locked) = tokio::sync::oneshot::channel();
    let pool = harness.database.pool().clone();
    let writer = tokio::spawn(async move {
        let mut tx = pool.begin().await.expect("begin the concurrent write");
        sqlx::query(
            "UPDATE account_credential_facts SET plan_tier = 'pro', source = 'provider_api', \
             observed_at_ms = ? WHERE org_id = ? AND account_id = ? AND device_id = ?",
        )
        .bind(chrono::Utc::now().timestamp_millis() - 1_000)
        .bind(DEFAULT_TENANT_ID)
        .bind("claude:work-a")
        .bind(DEVICE)
        .execute(&mut *tx)
        .await
        .expect("the concurrent write");
        locked_tx.send(()).expect("the test waits");
        tokio::time::sleep(RACE_HOLD).await;
        tx.commit().await.expect("commit the concurrent write");
    });
    locked.await.expect("the concurrent writer holds the row");
    let started = std::time::Instant::now();
    let second = recompute_credential_facts(&harness.database, &config, DEVICE, DEFAULT_TENANT_ID)
        .await
        .expect("the second recomputation");
    // Vacuity guard: the recomputation's write waited for the concurrent one.
    assert!(
        started.elapsed() >= RACE_HOLD / 2,
        "{:?}",
        started.elapsed()
    );
    writer.await.expect("the concurrent writer committed");
    assert_eq!(second.stored, 1, "{second:?}");

    let stored = harness
        .store()
        .credential_facts(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read the facts")
        .into_iter()
        .find(|facts| facts.device_id == DEVICE)
        .expect("this device's row");
    assert_eq!(stored.access_expires_at_ms, Some(renewed_ms), "{stored:?}");
    assert_eq!(
        stored.plan_tier.as_deref(),
        Some("pro"),
        "the concurrently recorded plan survives the recomputation: {stored:?}"
    );
}

/// Milestone AL14, the Copilot and OpenRouter legs of
/// `test_api_collectors_never_use_refresh_tokens`. The registry holds two
/// OpenCode accounts (the agent whose credentials the registry stores for
/// these providers): `work-p`, OpenCode's GitHub Copilot login (`auth.json`
/// `github-copilot`, the non-expiring `gho_` GitHub token as `refresh` and
/// `access`), and `work-r`, an OpenRouter key (`openrouter: {type: "api",
/// key}`). `account_ref_for`, the builder the daemon runtime uses, gives them
/// the limit providers `github-copilot` and `openrouter` and the stored
/// token or key as the bearer. A manual refresh of each calls its usage
/// endpoint once and records its windows; neither calls Copilot's token
/// exchange nor GitHub's token endpoint (each counter is proven to count at
/// the end); both credential files are byte-identical afterwards; and no
/// credential byte reaches the daemon database.
#[tokio::test]
async fn test_api_collectors_never_use_refresh_tokens_copilot_and_openrouter() {
    use ah_account_limits::{GithubCopilotUserCollector, OpenRouterKeyCollector};
    use ah_cred_test_server::usage::{GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS};
    const COPILOT_TOKEN: &str = "gho_AL14MARKER-scheduler-opencode-copilot-2c4e";
    const OPENROUTER_KEY: &str = "sk-or-v1-AL14MARKER-scheduler-openrouter-5d1f";

    let provider_state =
        ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, provider) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        provider_state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    let base_url = format!("http://{address}");

    let harness = Harness::new().await;
    let registry = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let copilot = Account::new("work-p".to_string(), AgentSoftware::Opencode);
    let openrouter = Account::new("work-r".to_string(), AgentSoftware::Opencode);
    let mut accounts = AccountRegistry::new();
    accounts.add_account(copilot.clone());
    accounts.add_account(openrouter.clone());
    ah_credentials::storage::save_registry(&registry, &accounts)
        .await
        .expect("write the fixture registry");
    let credentials = [
        (
            &copilot,
            serde_json::json!({ "github-copilot": {
                "type": "oauth", "refresh": COPILOT_TOKEN, "access": COPILOT_TOKEN,
                "expires": 0,
            }}),
        ),
        (
            &openrouter,
            serde_json::json!({ "openrouter": { "type": "api", "key": OPENROUTER_KEY } }),
        ),
    ];
    let mut before = Vec::new();
    for (account, payload) in &credentials {
        ah_credentials::storage::write_account_credentials(&registry, account, payload, None, None)
            .await
            .expect("write the fixture credential");
        let path = ah_credentials::storage::credential_file_path(
            &registry,
            &account.name,
            &account.agent,
            false,
        )
        .expect("the credential path");
        let bytes = std::fs::read(&path).expect("read the stored credential");
        before.push((path, bytes));
    }

    let copilot_collector = Arc::new(GithubCopilotUserCollector::with_base_url(&base_url));
    let openrouter_collector = Arc::new(OpenRouterKeyCollector::with_base_url(&base_url));
    for (account, provider, secret, collector) in [
        (
            &copilot,
            LimitProvider::GithubCopilot,
            COPILOT_TOKEN,
            copilot_collector.clone() as Arc<dyn AccountLimitCollector>,
        ),
        (
            &openrouter,
            LimitProvider::OpenRouter,
            OPENROUTER_KEY,
            openrouter_collector.clone() as Arc<dyn AccountLimitCollector>,
        ),
    ] {
        let reference = ah_credentials::account_limits::account_ref_for(&registry, account)
            .await
            .expect("a reference");
        assert_eq!(reference.limit_provider, provider, "{}", account.name);
        assert_eq!(
            reference.headers.get("authorization"),
            Some(format!("Bearer {secret}").as_str()),
            "{}: the stored token is the bearer",
            account.name
        );
        assert_eq!(reference.access_expires_at_ms, None, "{}", account.name);
        assert!(collector.supports(&reference), "{}", account.name);
    }

    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry.clone())),
        vec![copilot_collector, openrouter_collector],
    );
    for (account_id, expected_collector, expected_windows) in [
        ("opencode:work-p", "github_copilot.copilot_internal_user", 3),
        ("opencode:work-r", "openrouter.key", 5),
    ] {
        match scheduler.refresh_account(account_id).await {
            ManualRefreshOutcome::Called {
                collector,
                outcome,
                windows,
            } => {
                assert_eq!(collector, expected_collector, "{account_id}");
                assert_eq!(outcome, CollectorOutcome::Ok, "{account_id}");
                assert_eq!(windows, expected_windows, "{account_id}");
            }
            other => panic!("{account_id} is refreshed: {other:?}"),
        }
    }

    let calls = provider_state.usage_calls();
    assert_eq!(calls.get("copilot").copied(), Some(1), "{calls:?}");
    assert_eq!(calls.get("openrouter").copied(), Some(1), "{calls:?}");
    for key in [GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS] {
        assert_eq!(
            calls.get(key).copied().unwrap_or(0),
            0,
            "no call under {key}"
        );
    }
    for (path, bytes) in &before {
        assert_eq!(
            &std::fs::read(path).expect("read the stored credential"),
            bytes,
            "the stored credential {} is untouched",
            path.display()
        );
    }
    let stored = harness
        .store()
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the windows");
    assert_eq!(stored.len(), 8, "{stored:?}");
    // No credential byte reached the daemon database (the file and its WAL).
    for entry in std::fs::read_dir(harness.dir.path()).expect("list the harness directory") {
        let path = entry.expect("an entry").path();
        let is_database = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("daemon.sqlite"));
        if !is_database {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read the database file");
        assert!(
            !bytes.windows(10).any(|window| window == b"AL14MARKER"),
            "{} holds no part of a credential",
            path.display()
        );
    }

    // Positive control: each counter counts under the key read above.
    let client = reqwest::Client::new();
    let exchange = client
        .get(format!("{base_url}/copilot_internal/v2/token"))
        .send()
        .await
        .expect("reach the fixture token exchange");
    assert_eq!(exchange.status(), reqwest::StatusCode::UNAUTHORIZED);
    let refresh = client
        .post(format!("{base_url}/login/oauth/access_token"))
        .body("grant_type=refresh_token")
        .send()
        .await
        .expect("reach the fixture token endpoint");
    assert_eq!(refresh.status(), reqwest::StatusCode::BAD_REQUEST);
    let calls = provider_state.usage_calls();
    for key in [GITHUB_COPILOT_TOKEN_CALLS, GITHUB_OAUTH_TOKEN_CALLS] {
        assert_eq!(calls.get(key).copied(), Some(1), "{key} counts a call");
    }
    provider.abort();
}

/// Milestone AL20: OpenCode accounts holding a DeepSeek, a Kimi and a Z.ai
/// Coding Plan key (`auth.json` `deepseek`, `moonshotai`,
/// `zai-coding-plan`: `{type: "api", key}`) reach their collectors through
/// the registry. `account_ref_for` gives them the limit providers
/// `deepseek`, `moonshot` and `zai` and the key as the bearer; a manual
/// refresh of each calls its balance or quota endpoint once and records its
/// windows (two balances, one balance, three quota windows) and, for Z.ai,
/// the plan; no inference or token endpoint is called (no quota is spent,
/// AL-AREQ11); the credential files are byte-identical afterwards; and no
/// key byte reaches the daemon database.
#[tokio::test]
async fn test_api_collectors_read_opencode_deepseek_kimi_and_zai_keys() {
    use ah_account_limits::{
        DeepSeekBalanceCollector, MoonshotBalanceCollector, ZaiQuotaLimitCollector,
    };
    const DEEPSEEK_KEY: &str = "sk-AL20MARKER-scheduler-deepseek-6e2a";
    const MOONSHOT_KEY: &str = "sk-AL20MARKER-scheduler-moonshot-7f3b";
    const ZAI_KEY: &str = "AL20MARKER-scheduler-zai-plan-8a4c";

    let provider_state =
        ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, provider) = ah_cred_test_server::serve(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        provider_state.clone(),
    )
    .await
    .expect("serve the fixture provider");
    let base_url = format!("http://{address}");

    let harness = Harness::new().await;
    let registry = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let deepseek = Account::new("work-d".to_string(), AgentSoftware::Opencode);
    let moonshot = Account::new("work-k".to_string(), AgentSoftware::Opencode);
    let zai = Account::new("work-z".to_string(), AgentSoftware::Opencode);
    let mut accounts = AccountRegistry::new();
    for account in [&deepseek, &moonshot, &zai] {
        accounts.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(&registry, &accounts)
        .await
        .expect("write the fixture registry");
    let api = |key: &str| serde_json::json!({ "type": "api", "key": key });
    let credentials = [
        (
            &deepseek,
            serde_json::json!({ "deepseek": api(DEEPSEEK_KEY) }),
        ),
        (
            &moonshot,
            serde_json::json!({ "moonshotai": api(MOONSHOT_KEY) }),
        ),
        (&zai, serde_json::json!({ "zai-coding-plan": api(ZAI_KEY) })),
    ];
    let mut before = Vec::new();
    for (account, payload) in &credentials {
        ah_credentials::storage::write_account_credentials(&registry, account, payload, None, None)
            .await
            .expect("write the fixture credential");
        let path = ah_credentials::storage::credential_file_path(
            &registry,
            &account.name,
            &account.agent,
            false,
        )
        .expect("the credential path");
        let bytes = std::fs::read(&path).expect("read the stored credential");
        before.push((path, bytes));
    }

    let deepseek_collector = Arc::new(DeepSeekBalanceCollector::with_base_url(&base_url));
    let moonshot_collector = Arc::new(MoonshotBalanceCollector::with_base_url(&base_url));
    let zai_collector = Arc::new(ZaiQuotaLimitCollector::with_base_url(&base_url));
    let collectors: [Arc<dyn AccountLimitCollector>; 3] = [
        deepseek_collector.clone(),
        moonshot_collector.clone(),
        zai_collector.clone(),
    ];
    for ((account, provider, secret), collector) in [
        (&deepseek, LimitProvider::DeepSeek, DEEPSEEK_KEY),
        (&moonshot, LimitProvider::Moonshot, MOONSHOT_KEY),
        (&zai, LimitProvider::Zai, ZAI_KEY),
    ]
    .into_iter()
    .zip(&collectors)
    {
        let reference = ah_credentials::account_limits::account_ref_for(&registry, account)
            .await
            .expect("a reference");
        assert_eq!(reference.limit_provider, provider, "{}", account.name);
        assert_eq!(
            reference.headers.get("authorization"),
            Some(format!("Bearer {secret}").as_str()),
            "{}: the stored key is the bearer",
            account.name
        );
        assert!(collector.supports(&reference), "{}", account.name);
        // Each collector serves its own provider's account only.
        let served = collectors.iter().filter(|other| other.supports(&reference)).count();
        assert_eq!(served, 1, "{}", account.name);
    }

    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(RegistryAccountSource::new(registry.clone())),
        collectors.to_vec(),
    );
    for (account_id, expected_collector, expected_windows) in [
        ("opencode:work-d", "deepseek.balance", 2),
        ("opencode:work-k", "moonshot.balance", 1),
        ("opencode:work-z", "zai.quota_limit", 3),
    ] {
        match scheduler.refresh_account(account_id).await {
            ManualRefreshOutcome::Called {
                collector,
                outcome,
                windows,
            } => {
                assert_eq!(collector, expected_collector, "{account_id}");
                assert_eq!(outcome, CollectorOutcome::Ok, "{account_id}");
                assert_eq!(windows, expected_windows, "{account_id}");
            }
            other => panic!("{account_id} is refreshed: {other:?}"),
        }
    }

    let calls = provider_state.usage_calls();
    for key in ["deepseek", "moonshot", "zai"] {
        assert_eq!(calls.get(key).copied(), Some(1), "{key}: {calls:?}");
    }
    assert_eq!(calls.len(), 3, "nothing else is called: {calls:?}");
    assert!(
        provider_state.inference_calls().values().all(|count| *count == 0),
        "no inference call: {:?}",
        provider_state.inference_calls()
    );
    for (path, bytes) in &before {
        assert_eq!(
            &std::fs::read(path).expect("read the stored credential"),
            bytes,
            "the stored credential {} is untouched",
            path.display()
        );
    }
    let stored = harness
        .store()
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the windows");
    assert_eq!(stored.len(), 6, "{stored:?}");
    let units: std::collections::BTreeSet<_> = stored
        .iter()
        .filter(|window| window.values.window_kind == WindowKind::Credits)
        .filter_map(|window| window.values.unit.clone())
        .collect();
    assert_eq!(
        units,
        ["cny", "usd"].into_iter().map(str::to_string).collect(),
        "the balances keep their currencies"
    );
    let zai_kinds: std::collections::BTreeSet<_> = stored
        .iter()
        .filter(|window| window.values.limit_provider == LimitProvider::Zai)
        .map(|window| window.values.window_kind)
        .collect();
    assert!(
        zai_kinds.contains(&WindowKind::Rolling5h) && zai_kinds.contains(&WindowKind::Weekly),
        "{zai_kinds:?}"
    );
    for entry in std::fs::read_dir(harness.dir.path()).expect("list the harness directory") {
        let path = entry.expect("an entry").path();
        let is_database = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("daemon.sqlite"));
        if !is_database {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read the database file");
        assert!(
            !bytes.windows(10).any(|window| window == b"AL20MARKER"),
            "{} holds no part of a key",
            path.display()
        );
    }
    provider.abort();
}

/// What [`PageArmsCollector`] reads for an account: the arm of a provider
/// A/B test the account is on.
#[derive(Debug, Clone)]
enum PageArm {
    /// The page's in-page JSON.
    Json(serde_json::Value),
    /// The page's usage meters (the DOM).
    Dom(Vec<ah_account_limits::browser_pages::DomMeter>),
}

/// A browser-page collector whose captures are scripted per account and read
/// through the production page parser (`ah_account_limits::browser_pages::
/// read_page`, the variants of claude.ai's usage page). The capture is
/// scripted because the browser and its automation host live in `ah-cli`
/// (their e2e tests, `account_limits_browser.rs`, drive the real browser);
/// here the subject is the scheduler's per-account variant bookkeeping. The
/// JSON arm is the `ah-cred-test-server` claude.ai fixture body, which
/// stands in for the provider.
struct PageArmsCollector {
    arms: Mutex<HashMap<String, PageArm>>,
}

impl PageArmsCollector {
    fn new() -> Self {
        Self {
            arms: Mutex::new(HashMap::new()),
        }
    }

    fn serve(&self, account_id: &str, arm: PageArm) {
        self.arms.lock().unwrap().insert(account_id.to_string(), arm);
    }
}

#[async_trait]
impl AccountLimitCollector for PageArmsCollector {
    fn id(&self) -> CollectorId {
        CollectorId("fixture.page")
    }
    fn rank(&self) -> CollectorRank {
        CollectorRank::ProviderApi
    }
    fn supports(&self, _account: &AccountRef) -> bool {
        true
    }
    fn host(&self, account: &AccountRef) -> String {
        // One host per account: the accounts' collections do not queue.
        format!("{}.page.example", account.account_name)
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        use ah_account_limits::browser_pages::{BrowserService, PageReading, read_page};
        let arm = self.arms.lock().unwrap().get(&account.account_id).cloned();
        let arm = arm.ok_or(CollectError::Unsupported)?;
        let reading = match &arm {
            PageArm::Json(body) => PageReading::Json {
                body,
                now_ms: ctx.now_ms,
            },
            PageArm::Dom(meters) => PageReading::Dom(meters),
        };
        let (variant, windows) = read_page(BrowserService::Claude, reading)
            .map_err(|drift| CollectError::drift(drift.surface, drift.detail()))?;
        let observed = account.observed_account();
        Ok(CollectedLimits {
            windows: windows
                .into_iter()
                .map(|window| {
                    window.into_observation(
                        BrowserService::Claude,
                        &observed,
                        &ctx.device_id,
                        ctx.now_ms,
                    )
                })
                .collect(),
            facts: None,
            retry_after: None,
            variant: Some(variant),
            member_drifts: Vec::new(),
        })
    }
}

/// Claude's usage meters as the page shows them (invented values).
fn claude_meters() -> Vec<ah_account_limits::browser_pages::DomMeter> {
    let meter =
        |label: &str, used: &str, seconds: &str| ah_account_limits::browser_pages::DomMeter {
            label: Some(label.to_string()),
            used: Some(serde_json::json!(used)),
            limit: Some(serde_json::json!("100")),
            window_seconds: Some(serde_json::json!(seconds)),
            reset_at: Some(ah_cred_test_server::browser_usage::FIVE_HOUR_RESET.to_string()),
            text: None,
        };
    vec![
        meter("Current session", "37", "18000"),
        meter("Weekly limit", "12", "604800"),
    ]
}

/// Milestone AL24 (spec § Collector health, "Variant recognition", rules 6
/// and 7): a provider serves one arm of an A/B test to `work-a` (the usage
/// JSON) and another to `work-b` (the meters only) at once. Both accounts
/// record windows, and their `last_variant` values differ; an account on an
/// arm no variant knows (`work-c`) drifts alone, with `last_variant`
/// `unknown` and no window. When `work-a` moves to the other arm, its
/// `last_variant` follows.
#[tokio::test]
async fn test_two_accounts_on_different_variants_both_parse() {
    let harness = Harness::new().await;
    let collector = Arc::new(PageArmsCollector::new());
    collector.serve(
        "claude:work-a",
        PageArm::Json(ah_cred_test_server::browser_usage::claude_usage_json()),
    );
    collector.serve("claude:work-b", PageArm::Dom(claude_meters()));
    collector.serve(
        "claude:work-c",
        PageArm::Json(serde_json::json!({"usage_v3": {"session": {"pct": 37}}})),
    );
    let scheduler = harness.scheduler(
        enabled(),
        Arc::new(FixedAccounts(vec![
            fixed_account("work-a"),
            fixed_account("work-b"),
            fixed_account("work-c"),
        ])),
        vec![collector.clone()],
    );
    scheduler.tick().await;

    let windows = |account_id: &str| {
        let store = harness.store();
        let account_id = account_id.to_string();
        async move {
            store
                .latest_windows(DEFAULT_TENANT_ID, Some(&account_id))
                .await
                .expect("latest windows")
        }
    };
    for (account_id, variant) in [
        ("claude:work-a", "claude_json_v1"),
        ("claude:work-b", "claude_dom_meters_v1"),
    ] {
        let state = harness.state(account_id, "fixture.page").await;
        assert_eq!(
            state.last_outcome,
            Some(CollectorOutcome::Ok),
            "{account_id}"
        );
        assert_eq!(state.last_variant.as_deref(), Some(variant), "{account_id}");
        let recorded = windows(account_id).await;
        assert!(
            recorded.iter().any(|row| row.values.window_kind == WindowKind::Rolling5h)
                && recorded.iter().any(|row| row.values.window_kind == WindowKind::Weekly),
            "{account_id} records its windows: {recorded:#?}"
        );
    }
    assert_ne!(
        harness.state("claude:work-a", "fixture.page").await.last_variant,
        harness.state("claude:work-b", "fixture.page").await.last_variant
    );
    let unknown = harness.state("claude:work-c", "fixture.page").await;
    assert_eq!(unknown.last_outcome, Some(CollectorOutcome::Drift));
    assert_eq!(unknown.last_variant.as_deref(), Some("unknown"));
    assert!(windows("claude:work-c").await.is_empty(), "no window");

    // `work-a` is moved to the other arm: its variant follows.
    collector.serve("claude:work-a", PageArm::Dom(claude_meters()));
    let outcome = scheduler.refresh_account("claude:work-a").await;
    assert!(
        matches!(outcome, ManualRefreshOutcome::Called { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        harness.state("claude:work-a", "fixture.page").await.last_variant.as_deref(),
        Some("claude_dom_meters_v1")
    );
}

// ---------------------------------------------------------------------------
// Fallback exercise (milestone AL23)
// ---------------------------------------------------------------------------

/// The session and weekly resets the primary and the fallback both state, on
/// the minute (the screens print minutes).
const EXERCISE_SESSION_RESET: i64 = NOW + 3 * HOUR + 17 * MINUTE;
const EXERCISE_WEEK_RESET: i64 = NOW + 4 * 24 * HOUR;
/// The primary's shares: above 50 %, so the account is never "idle" (rule
/// 4) and the base interval of 30 minutes applies.
const EXERCISE_SESSION: f64 = 62.0;
const EXERCISE_WEEK: f64 = 55.0;

/// What the fallback shows when it agrees with the primary.
fn agreeing_screen() -> FallbackScreen {
    FallbackScreen::Usage {
        session: EXERCISE_SESSION,
        week: EXERCISE_WEEK,
        session_reset_ms: EXERCISE_SESSION_RESET,
        week_reset_ms: EXERCISE_WEEK_RESET,
    }
}

/// What the fallback shows when it disagrees: the session 18 points off.
fn disagreeing_screen() -> FallbackScreen {
    FallbackScreen::Usage {
        session: EXERCISE_SESSION + 18.0,
        week: EXERCISE_WEEK,
        session_reset_ms: EXERCISE_SESSION_RESET,
        week_reset_ms: EXERCISE_WEEK_RESET,
    }
}

/// Refresh on, the agent screens (and, with `browser`, the browser) on, and
/// the exercise at `ratio` with at most `max_per_day` runs.
fn exercise_settings(ratio: f64, max_per_day: u32, browser: bool) -> Arc<dyn SettingsSource> {
    let mut settings = AccountLimitsSettings {
        refresh_enabled: true,
        agent_screen_enabled: true,
        browser_enabled: browser,
        ..AccountLimitsSettings::default()
    };
    settings.fallback_exercise.ratio = ratio;
    settings.fallback_exercise.max_per_day = max_per_day;
    Arc::new(move || Ok(settings.clone()))
}

/// One account (`claude:work-a`, a real registry), the production Anthropic
/// usage collector against the fixture provider (the primary) and the given
/// fallbacks, with seeded exercise draws.
struct ExerciseWorld {
    harness: Harness,
    provider: UsageProvider,
    scheduler: AccountLimitsScheduler,
}

impl ExerciseWorld {
    async fn new(
        settings: Arc<dyn SettingsSource>,
        fallbacks: Vec<Arc<dyn AccountLimitCollector>>,
    ) -> Self {
        let harness = Harness::new().await;
        let (registry, _) = seed_registry(harness.dir.path()).await;
        let provider = UsageProvider::start().await;
        provider.answer(
            EXERCISE_SESSION,
            EXERCISE_WEEK,
            EXERCISE_SESSION_RESET,
            EXERCISE_WEEK_RESET,
        );
        let mut collectors: Vec<Arc<dyn AccountLimitCollector>> = vec![Arc::new(
            AnthropicOauthUsageCollector::with_base_url(&provider.url),
        )];
        collectors.extend(fallbacks);
        let scheduler = harness
            .scheduler(
                settings,
                Arc::new(RegistryAccountSource::new(registry)),
                collectors,
            )
            .with_exercise_draw(Arc::new(SeededExerciseDraw::new(23)));
        Self {
            harness,
            provider,
            scheduler,
        }
    }

    /// Move the clock to the primary's next due time and tick.
    async fn refresh(&self) -> ah_rest_server::account_limits::scheduler::TickReport {
        let due = self
            .harness
            .state(ACCOUNT, "anthropic.oauth_usage")
            .await
            .next_due_at_ms
            .expect("a due time");
        if due > self.harness.clock.now_ms() {
            self.harness.clock.set(due);
        }
        self.scheduler.tick().await
    }

    async fn exercise_state(&self, collector: &str) -> ah_local_db::CollectorExerciseState {
        self.harness.state(ACCOUNT, collector).await.exercise
    }
}

const ACCOUNT: &str = "claude:work-a";

fn screen_fallback() -> Arc<ScriptedFallback> {
    Arc::new(ScriptedFallback::new(
        "agent_screen",
        CollectorRank::AgentScreen,
        ACCOUNT,
        agreeing_screen(),
    ))
}

/// Milestone AL23 (spec § Collector health, "Fallback exercise"): at ratio 1
/// each successful scheduled provider-API refresh runs the enabled fallback
/// once; at ratio 0 none does (negative control: no launch over 50
/// refreshes); a manual refresh never exercises; a failed primary falls
/// back as before and is not an exercise; `max-per-day` stops the day's
/// exercises.
#[tokio::test]
async fn test_fallback_exercise_runs_at_ratio_one_and_never_at_zero() {
    // Ratio 1: every refresh, once.
    let fallback = screen_fallback();
    let world =
        ExerciseWorld::new(exercise_settings(1.0, 100, false), vec![fallback.clone()]).await;
    let report = world.scheduler.tick().await;
    assert_eq!((report.calls, report.exercises), (1, 1), "{report:?}");
    assert_eq!(world.provider.calls(), 1);
    assert_eq!(fallback.launches(), 1);
    let exercised = world.exercise_state("agent_screen").await;
    assert_eq!(exercised.last_outcome, Some(ExerciseOutcome::Agree));
    assert_eq!(exercised.last_at_ms, Some(NOW));
    assert_eq!(
        exercised.last_primary.as_deref(),
        Some("anthropic.oauth_usage")
    );
    // A tick at which the primary is not due draws nothing.
    world.harness.advance(MINUTE);
    assert_eq!(world.scheduler.tick().await.exercises, 0);
    for refresh in 2..=4 {
        let report = world.refresh().await;
        assert_eq!(
            (report.calls, report.exercises),
            (1, 1),
            "refresh {refresh}"
        );
        assert_eq!(fallback.launches(), refresh, "one launch per refresh");
    }

    // A manual refresh never exercises, and leaves nothing pending.
    let outcome = world.scheduler.refresh_account(ACCOUNT).await;
    assert!(
        matches!(
            outcome,
            ManualRefreshOutcome::Called {
                collector: "anthropic.oauth_usage",
                outcome: CollectorOutcome::Ok,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(fallback.launches(), 4);
    assert_eq!(world.scheduler.tick().await.exercises, 0);
    assert_eq!(fallback.launches(), 4);

    // Ratio 0 (negative control): 50 refreshes, no launch.
    let idle_fallback = screen_fallback();
    let never = ExerciseWorld::new(
        exercise_settings(0.0, 100, false),
        vec![idle_fallback.clone()],
    )
    .await;
    never.scheduler.tick().await;
    for _ in 1..50 {
        assert_eq!(never.refresh().await.exercises, 0);
    }
    assert_eq!(never.provider.calls(), 50);
    assert_eq!(idle_fallback.launches(), 0, "no exercise at ratio 0");

    // A failed primary falls back as before (the fallback serves and records
    // its windows), and that run is not an exercise.
    let serving = screen_fallback();
    let failing =
        ExerciseWorld::new(exercise_settings(1.0, 100, false), vec![serving.clone()]).await;
    failing.provider.reply(ah_cred_test_server::usage::UsageReply::unauthorized());
    let report = failing.scheduler.tick().await;
    assert_eq!((report.calls, report.exercises), (2, 0), "{report:?}");
    assert_eq!(serving.launches(), 1);
    let state = failing.harness.state(ACCOUNT, "agent_screen").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));
    assert_eq!(
        state.exercise,
        ah_local_db::CollectorExerciseState::default()
    );
    let recorded = failing
        .harness
        .store()
        .latest_windows(DEFAULT_TENANT_ID, Some(ACCOUNT))
        .await
        .expect("latest windows");
    assert!(
        !recorded.is_empty()
            && recorded.iter().all(|row| row.values.source == LimitSource::AgentOutput),
        "the fallback served the account: {recorded:#?}"
    );

    // `max-per-day`: two exercises, then none until a day has passed.
    let capped_fallback = screen_fallback();
    let capped = ExerciseWorld::new(
        exercise_settings(1.0, 2, false),
        vec![capped_fallback.clone()],
    )
    .await;
    capped.scheduler.tick().await;
    for _ in 0..4 {
        capped.refresh().await;
    }
    assert_eq!(capped.provider.calls(), 5);
    assert_eq!(capped_fallback.launches(), 2, "max-per-day");
    capped.harness.advance(24 * HOUR);
    assert_eq!(capped.refresh().await.exercises, 1, "a new day");
    assert_eq!(capped_fallback.launches(), 3);
}

/// Every window and history row of the account, as `(source, used_percent)`.
async fn windows_and_history(
    harness: &Harness,
) -> (Vec<(LimitSource, f64)>, Vec<(LimitSource, f64)>) {
    let store = harness.store();
    // The 5-hour-limit marker (milestone AL48) is evidence, not a window
    // with a share; the primary writes it with its windows.
    let latest: Vec<_> = store
        .latest_windows(DEFAULT_TENANT_ID, Some(ACCOUNT))
        .await
        .expect("latest")
        .into_iter()
        .filter(|row| {
            !ah_account_limits::is_five_hour_limit_marker(row.values.window_kind, &row.values.scope)
        })
        .collect();
    let mut history = Vec::new();
    for row in &latest {
        let key = ah_local_db::WindowKey {
            account_id: ACCOUNT,
            window_kind: row.values.window_kind,
            scope: &row.values.scope,
        };
        for observed in store.history(DEFAULT_TENANT_ID, key, None, 1_000).await.expect("history") {
            let values = &observed.observation.values;
            history.push((values.source, values.used_percent.unwrap_or(-1.0)));
        }
    }
    let latest = latest
        .iter()
        .map(|row| (row.values.source, row.values.used_percent.unwrap_or(-1.0)))
        .collect();
    (latest, history)
}

/// Milestone AL23: after an exercise whose fallback reads other values than
/// the primary, `account_limit_windows` and `account_limit_observations`
/// hold only the primary's rows, and the fallback's collector state holds
/// `last_outcome = ok`, its `last_variant` and `last_exercise_outcome =
/// disagree`.
///
/// The fallback reads its screen a minute after the primary's call, as a
/// real agent run takes a while, so its observations are the newer ones: had
/// they been recorded, the merge rule would have put them in the latest
/// windows, and the windows assertion (not only the history's) is red.
#[tokio::test]
async fn test_fallback_exercise_never_writes_windows_or_history() {
    let fallback = Arc::new(
        ScriptedFallback::new(
            "agent_screen",
            CollectorRank::AgentScreen,
            ACCOUNT,
            disagreeing_screen(),
        )
        .observed_after(MINUTE),
    );
    let world =
        ExerciseWorld::new(exercise_settings(1.0, 100, false), vec![fallback.clone()]).await;
    let report = world.scheduler.tick().await;
    assert_eq!(report.exercises, 1, "{report:?}");
    assert_eq!(fallback.launches(), 1);

    let (latest, history) = windows_and_history(&world.harness).await;
    let primary_only = vec![
        (LimitSource::ProviderApi, EXERCISE_SESSION),
        (LimitSource::ProviderApi, EXERCISE_WEEK),
    ];
    let mut sorted_latest = latest.clone();
    sorted_latest.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut expected = primary_only.clone();
    expected.sort_by(|a, b| a.1.total_cmp(&b.1));
    assert_eq!(
        sorted_latest, expected,
        "the latest windows are the primary's"
    );
    let mut sorted_history = history.clone();
    sorted_history.sort_by(|a, b| a.1.total_cmp(&b.1));
    assert_eq!(
        sorted_history, expected,
        "the history holds the primary's rows only"
    );

    let state = world.harness.state(ACCOUNT, "agent_screen").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));
    assert_eq!(state.last_variant.as_deref(), Some("p_usage_v1"));
    assert_eq!(state.last_success_at_ms, Some(NOW));
    assert_eq!(state.exercise.last_outcome, Some(ExerciseOutcome::Disagree));
    assert_eq!(state.exercise.consecutive_disagreements, 1);
    // The fallback did not serve the account: it is not scheduled from the
    // exercise, so it stays due for the day the primary fails.
    assert_eq!(state.next_due_at_ms, None);

    // A second exercise, still disagreeing, adds no row either.
    world.refresh().await;
    let (latest, history) = windows_and_history(&world.harness).await;
    assert!(
        latest
            .iter()
            .chain(&history)
            .all(|(source, _)| *source == LimitSource::ProviderApi)
    );
    assert_eq!(history.len(), 4, "two primary readings of two windows");
    assert_eq!(
        world.exercise_state("agent_screen").await.consecutive_disagreements,
        2
    );
}

/// Milestone AL23: a disabled collector is never exercised; an exercise
/// waits for the fallback's per-account pacing and is dropped when it would
/// run more than an hour after its draw; with two candidates, the least
/// recently exercised runs.
#[tokio::test]
async fn test_fallback_exercise_respects_enablement_and_pacing() {
    // Disabled: `agent-screen-enabled` off.
    let disabled_fallback = screen_fallback();
    let mut off = AccountLimitsSettings {
        refresh_enabled: true,
        ..AccountLimitsSettings::default()
    };
    off.fallback_exercise.ratio = 1.0;
    let disabled = ExerciseWorld::new(
        Arc::new(move || Ok(off.clone())),
        vec![disabled_fallback.clone()],
    )
    .await;
    disabled.scheduler.tick().await;
    for _ in 0..5 {
        assert_eq!(disabled.refresh().await.exercises, 0);
    }
    assert_eq!(
        disabled_fallback.launches(),
        0,
        "a disabled collector is never exercised"
    );

    // Pacing: the fallback waits 45 minutes between runs; the primary is due
    // every 30.
    let paced = Arc::new(
        ScriptedFallback::new(
            "agent_screen",
            CollectorRank::AgentScreen,
            ACCOUNT,
            agreeing_screen(),
        )
        .paced(Duration::from_secs(45 * 60)),
    );
    let world = ExerciseWorld::new(exercise_settings(1.0, 100, false), vec![paced.clone()]).await;
    world.scheduler.tick().await;
    assert_eq!(paced.launches(), 1);
    let report = world.refresh().await;
    assert_eq!(world.harness.clock.now_ms(), NOW + 30 * MINUTE);
    assert_eq!(
        (report.calls, report.exercises),
        (1, 0),
        "drawn, held back by the pacing"
    );
    world.harness.clock.set(NOW + 44 * MINUTE);
    assert_eq!(world.scheduler.tick().await.exercises, 0);
    assert_eq!(paced.launches(), 1);
    world.harness.clock.set(NOW + 45 * MINUTE);
    assert_eq!(
        world.scheduler.tick().await.exercises,
        1,
        "the exercise waited"
    );
    assert_eq!(paced.launches(), 2);
    assert_eq!(
        world.exercise_state("agent_screen").await.last_at_ms,
        Some(NOW + 45 * MINUTE)
    );

    // Dropped after an hour: 100 minutes of pacing. Drawn at +30; still
    // waiting at +60; at +91 it is 61 minutes old and dropped, so at +101,
    // with the pacing over and the primary not due, nothing runs.
    let slow = Arc::new(
        ScriptedFallback::new(
            "agent_screen",
            CollectorRank::AgentScreen,
            ACCOUNT,
            agreeing_screen(),
        )
        .paced(Duration::from_secs(100 * 60)),
    );
    let world = ExerciseWorld::new(exercise_settings(1.0, 100, false), vec![slow.clone()]).await;
    world.scheduler.tick().await;
    assert_eq!(slow.launches(), 1);
    world.refresh().await; // +30: drawn
    world.refresh().await; // +60: waiting
    assert_eq!(world.harness.clock.now_ms(), NOW + 60 * MINUTE);
    world.harness.clock.set(NOW + 91 * MINUTE);
    assert_eq!(world.scheduler.tick().await.calls, 1, "the primary at +91");
    world.harness.clock.set(NOW + 101 * MINUTE);
    assert_eq!(world.scheduler.tick().await.exercises, 0);
    assert_eq!(slow.launches(), 1, "dropped after an hour, not queued");
    // Control: the next draw (the primary at +121) runs at once.
    world.harness.clock.set(NOW + 121 * MINUTE);
    assert_eq!(world.scheduler.tick().await.exercises, 1);
    assert_eq!(slow.launches(), 2);

    // Two candidates: the least recently exercised runs (never exercised
    // first, then the cheaper).
    let screen = screen_fallback();
    let page = Arc::new(ScriptedFallback::new(
        "browser_page",
        CollectorRank::BrowserPage,
        ACCOUNT,
        agreeing_screen(),
    ));
    let world = ExerciseWorld::new(
        exercise_settings(1.0, 100, true),
        vec![screen.clone(), page.clone()],
    )
    .await;
    world.scheduler.tick().await;
    assert_eq!((screen.launches(), page.launches()), (1, 0));
    world.refresh().await;
    assert_eq!((screen.launches(), page.launches()), (1, 1));
    world.refresh().await;
    assert_eq!((screen.launches(), page.launches()), (2, 1));
    world.refresh().await;
    assert_eq!((screen.launches(), page.launches()), (2, 2));
}

/// Review of milestone AL23: `max-per-day` is a limit per device, and a
/// tick runs up to eight accounts' turns at once. Three accounts, each with
/// its own fallback, all draw on one tick with `max-per-day = 1`: exactly one
/// exercise runs. As implemented, every turn checked the day's count before
/// any of them had recorded its run, so all three ran.
#[tokio::test]
async fn test_fallback_exercise_max_per_day_holds_across_concurrent_accounts() {
    let harness = Harness::new().await;
    let config = CredentialsConfig {
        ah_home_override: Some(harness.dir.path().to_path_buf()),
        ..CredentialsConfig::default()
    };
    let names = ["work-a", "work-b", "work-c"];
    let mut registry = AccountRegistry::new();
    let accounts: Vec<Account> = names
        .iter()
        .map(|name| Account::new((*name).to_string(), AgentSoftware::Claude))
        .collect();
    for account in &accounts {
        registry.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    for account in &accounts {
        write_credential(&config, account, 1).await;
    }
    let provider = UsageProvider::start().await;
    provider.answer(
        EXERCISE_SESSION,
        EXERCISE_WEEK,
        EXERCISE_SESSION_RESET,
        EXERCISE_WEEK_RESET,
    );
    let fallbacks: Vec<Arc<ScriptedFallback>> = names
        .iter()
        .map(|name| {
            // A real agent run takes seconds; meanwhile the other accounts'
            // primaries answer and their turns reach the exercise.
            Arc::new(
                ScriptedFallback::new(
                    "agent_screen",
                    CollectorRank::AgentScreen,
                    &format!("claude:{name}"),
                    agreeing_screen(),
                )
                .taking(Duration::from_millis(300)),
            )
        })
        .collect();
    let mut collectors: Vec<Arc<dyn AccountLimitCollector>> = vec![Arc::new(
        AnthropicOauthUsageCollector::with_base_url(&provider.url),
    )];
    collectors.extend(
        fallbacks
            .iter()
            .map(|fallback| Arc::clone(fallback) as Arc<dyn AccountLimitCollector>),
    );
    let scheduler = harness
        .scheduler(
            exercise_settings(1.0, 1, false),
            Arc::new(RegistryAccountSource::new(config)),
            collectors,
        )
        .with_exercise_draw(Arc::new(SeededExerciseDraw::new(23)));

    let report = scheduler.tick().await;
    let launches: usize = fallbacks.iter().map(|fallback| fallback.launches()).sum();
    assert_eq!(report.calls, 3, "every primary ran: {report:?}");
    assert_eq!(
        (report.exercises, launches),
        (1, 1),
        "one exercise per device per day: {report:?}"
    );
    // The day's one run is spent: the next refreshes exercise nothing.
    harness.advance(30 * MINUTE);
    assert_eq!(scheduler.tick().await.exercises, 0);
    // Control: a day later each account may be exercised again, one a day.
    harness.advance(24 * HOUR);
    assert_eq!(scheduler.tick().await.exercises, 1);
}

/// Captures every log line of the current thread (the scheduler's ticks
/// run on the test's single-threaded runtime).
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
    type Writer = CapturedLog;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Review of milestone AL23 (spec § Collector health, "Fallback exercise":
/// "a disagreement is logged at warn level with the window kind, the scope
/// and the name of the field that differed, never the values"): the warn
/// line names the window kind, the scope, the field and the two collectors,
/// and carries neither the readings' values nor the account's id. As
/// implemented, it carried the account id (`claude:work-a`, the operator's
/// own name for a login).
#[tokio::test]
async fn test_fallback_exercise_disagreement_log_names_no_value_or_account() {
    let log = CapturedLog::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.clone())
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        // No timestamp: its digits could hold a value the line must not.
        .without_time()
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let fallback = Arc::new(ScriptedFallback::new(
        "agent_screen",
        CollectorRank::AgentScreen,
        ACCOUNT,
        disagreeing_screen(),
    ));
    let world =
        ExerciseWorld::new(exercise_settings(1.0, 100, false), vec![fallback.clone()]).await;
    assert_eq!(world.scheduler.tick().await.exercises, 1);
    assert_eq!(
        world.exercise_state("agent_screen").await.last_outcome,
        Some(ExerciseOutcome::Disagree)
    );

    let text = String::from_utf8(log.0.lock().expect("log").clone()).expect("UTF-8 log");
    let exercise_lines: Vec<&str> =
        text.lines().filter(|line| line.contains("exercised fallback")).collect();
    assert_eq!(exercise_lines.len(), 1, "one differing field:\n{text}");
    let line = exercise_lines[0];
    assert!(line.contains("WARN"), "{line}");
    for (key, value) in [
        ("window_kind", "rolling_5h"),
        ("field", "used_percent"),
        ("collector", "agent_screen"),
        ("primary", "anthropic.oauth_usage"),
    ] {
        assert!(
            line.contains(&format!("{key}=")) && line.contains(value),
            "{key}={value} in {line}"
        );
    }
    // Neither the account nor a value: 62 (the primary's share), 80 (the
    // fallback's) and 55 (the weekly share both read).
    for unwanted in ["work-a", "claude:", "62", "80", "55"] {
        assert!(!line.contains(unwanted), "{unwanted} in {line}");
    }
}

/// The daemon outbox behind an open gate (module docs, "Mocks").
#[derive(Default)]
struct RecordingOutbox(Mutex<Vec<ah_breakage_report::BreakageEvent>>);

impl ah_rest_server::account_limits::breakage::BreakageOutbox for RecordingOutbox {
    fn reporting(&self) -> Option<ah_breakage_report::client::SubsystemFilter> {
        Some(ah_breakage_report::client::SubsystemFilter::All)
    }
    fn record(
        &self,
        event: &ah_breakage_report::BreakageEvent,
        _subsystems: &ah_breakage_report::client::SubsystemFilter,
    ) {
        self.0.lock().unwrap().push(event.clone());
    }
}

/// Milestone AL50 through the scheduler: a manual refresh with the
/// production Anthropic usage collector against the invented usage server
/// answering a body with only `limits[]` (variant `v2`) records its four
/// windows and the `present` 5-hour-limit marker. Answering an empty
/// `limits[]`, the refresh ends `ok` with no window ("no subscription
/// windows"), the earlier rows stay exactly as they were, and nothing is
/// handed to breakage reporting. Positive control: a drifted answer is
/// handed to it.
#[tokio::test]
async fn e2e_al50_the_provider_api_collector_reads_a_limits_only_usage_body() {
    use ah_cred_test_server::usage::{
        UsageReply, anthropic_usage_body_limits_empty, anthropic_usage_body_limits_only,
    };
    let harness = Harness::new().await;
    let (registry, _) = seed_registry(harness.dir.path()).await;
    let provider = UsageProvider::start().await;
    provider.reply(UsageReply::json(anthropic_usage_body_limits_only()));
    let outbox = Arc::new(RecordingOutbox::default());
    let scheduler = harness
        .scheduler(
            enabled(),
            Arc::new(RegistryAccountSource::new(registry)),
            vec![Arc::new(AnthropicOauthUsageCollector::with_base_url(
                &provider.url,
            ))],
        )
        .with_breakage(outbox.clone());
    let breakage = scheduler.breakage().expect("installed");
    let collector = "anthropic.oauth_usage";

    assert_eq!(
        scheduler.refresh_account(ACCOUNT).await,
        ManualRefreshOutcome::Called {
            collector,
            outcome: CollectorOutcome::Ok,
            windows: 4,
        }
    );
    let latest = || async {
        let mut rows: Vec<_> = harness
            .store()
            .latest_windows(DEFAULT_TENANT_ID, Some(ACCOUNT))
            .await
            .expect("latest windows")
            .into_iter()
            .map(|row| row.values)
            .collect();
        rows.sort_by(|a, b| {
            (a.window_kind.as_str(), &a.scope).cmp(&(b.window_kind.as_str(), &b.scope))
        });
        rows
    };
    let first = latest().await;
    let summary: Vec<_> = first
        .iter()
        .map(|values| {
            (
                values.window_kind,
                values.scope.clone(),
                values.used_percent,
                values.label.clone(),
                values.source,
            )
        })
        .collect();
    let row = |kind, scope: &str, used: Option<f64>, label: Option<&str>| {
        (
            kind,
            scope.to_string(),
            used,
            label.map(str::to_string),
            LimitSource::ProviderApi,
        )
    };
    assert_eq!(
        summary,
        vec![
            row(
                WindowKind::Other,
                ah_account_limits::FIVE_HOUR_LIMIT_API_SCOPE,
                None,
                Some("present")
            ),
            row(WindowKind::Rolling5h, "", Some(31.0), Some("session")),
            row(WindowKind::Weekly, "", Some(58.0), Some("weekly")),
            row(
                WindowKind::Weekly,
                "opus",
                Some(12.0),
                Some("seven_day_opus")
            ),
            row(
                WindowKind::Weekly,
                "sonnet",
                Some(44.0),
                Some("seven_day_sonnet")
            ),
        ]
    );
    let state = harness.state(ACCOUNT, collector).await;
    assert_eq!(state.last_variant.as_deref(), Some("v2"));
    breakage.idle().await;
    assert!(
        outbox.0.lock().unwrap().is_empty(),
        "a v2 body is no breakage"
    );

    // An empty `limits[]`: a successful read with no window.
    harness.advance(HOUR);
    provider.reply(UsageReply::json(anthropic_usage_body_limits_empty()));
    assert_eq!(
        scheduler.refresh_account(ACCOUNT).await,
        ManualRefreshOutcome::Called {
            collector,
            outcome: CollectorOutcome::Ok,
            windows: 0,
        }
    );
    // The script's counter starts again with each reply: one call made.
    assert_eq!(provider.calls(), 1);
    assert_eq!(latest().await, first, "the earlier rows are unchanged");
    let state = harness.state(ACCOUNT, collector).await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));
    assert_eq!(state.last_error_code, None);
    assert_eq!(state.last_variant.as_deref(), Some("v2"));
    assert_eq!(state.backoff_until_ms, None);
    breakage.idle().await;
    assert!(
        outbox.0.lock().unwrap().is_empty(),
        "no subscription windows is no breakage"
    );

    // Positive control: a drifted answer is handed to breakage reporting.
    harness.advance(HOUR);
    provider.reply(UsageReply::drifted());
    let outcome = scheduler.refresh_account(ACCOUNT).await;
    assert!(
        matches!(
            outcome,
            ManualRefreshOutcome::Called {
                outcome: CollectorOutcome::Drift,
                ..
            }
        ),
        "{outcome:?}"
    );
    breakage.idle().await;
    assert_eq!(outbox.0.lock().unwrap().len(), 1, "the drift is reported");
}
