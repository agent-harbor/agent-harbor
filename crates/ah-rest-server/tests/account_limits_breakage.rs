// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Breakage reports of the account limits collectors, from the daemon's
//! refresh scheduler into the daemon's outbox (milestone AL22 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § Collector health, "Breakage
//! telemetry"; `specs/Breakage-Ingestion-API.md` § Account limits handoff).
//!
//! The real `AccountLimitsScheduler` runs over a real SQLite daemon database
//! with an injected clock, and reports into the client runtime's real
//! `OutboxService`, whose consent gate is resolved by the real configuration
//! loader from real files and the operator's installation file, exactly as
//! the device daemon builds it (`DaemonOutbox`). The provider API leg runs the
//! production Anthropic collector; the page and screen legs read invented
//! captures through the production page and screen parsers. The outbox's
//! reports are then sent by the real sender to the ingest fixture, which
//! applies the real validator.
//!
//! The proxy's legs (`proxy_header`, `proxy_body`) run the real proxy
//! recorder against this daemon route in
//! `crates/llm-api-proxy/tests/account_limits_breakage.rs`: the proxy already
//! depends on this crate for its tests, and this crate does not compile the
//! proxy.
//!
//! # Mocks
//!
//! - **The ingest service** is the loopback fixture server of BI5
//!   (`crates/ah-breakage-report/tests/client_common/mod.rs`, included by
//!   path): `agent-harbor` may not depend on the `platform` service that owns
//!   the real one (spec § Placement), and the fixture applies the real shared
//!   validator to every body. Its justification is in that file's header.
//! - **The provider** is `ah-cred-test-server` (no real accounts in CI,
//!   external determinism, and no provider may be called from a test).
//! - **The browser and agent-screen collectors** are scripted in-process
//!   collectors that read invented captures through the production
//!   `read_page` and `read_screen` and map their drift as the real
//!   collectors do (`ah-cli`'s `browser_page_collector.rs` and
//!   `agent_screen_collector.rs`): those collectors live in `ah-cli`, which
//!   this crate cannot depend on, and their real-browser and real-agent runs
//!   are `ah-cli`'s e2e tests (AL13, AL19, AL24). A scripted collector also
//!   returns each outcome the handoff excludes, which no fixture provider
//!   could produce on demand (a timeout, a signed-out page).
//! - **The exercised fallback** of the fallback exercise test (milestone
//!   AL23) is `ScriptedFallback` (`common/exercise_fixtures.rs`, justified
//!   there), reading the AL19 fixture agent's screen through the production
//!   screen parser.
//!
//! Every value is invented. The fixtures are seeded with markers (an email,
//! an organization name, an account name, usage values and a reset time),
//! and no event, report, local log line or captured log line may hold one.

#[path = "../../ah-breakage-report/tests/client_common/mod.rs"]
mod client_common;
#[path = "common/exercise_fixtures.rs"]
mod exercise_fixtures;

use std::collections::BTreeSet;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::browser_pages::{BrowserService, DomMeter, PageReading, read_page};
use ah_account_limits::screens::{ScreenClock, ScreenInput, ScreenRoute, read_screen};
use ah_account_limits::{
    AccountHeaders, AccountLimitCollector, AccountRef, AnthropicOauthUsageCollector,
    CollectContext, CollectError, CollectedLimits, CollectorId, CollectorRank, HttpStatusClass,
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues, model::CredentialKindFact,
};
use ah_breakage_report::client::{
    ConsentGate, ConsentReceipt, GateSource, HttpTransport, InstallationRecord, InstallationStore,
    InstallationToken, KillSwitches, Outbox, OutboxService, Sender, Timer as _,
};
use ah_breakage_report::validate_report_at;
use ah_config_types::account_limits::AccountLimitsSettings;
use ah_config_types::breakage_reports::BreakageReportsLayer;
use ah_config_types::policy_floor::ScopeRef;
use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database};
use ah_rest_server::account_limits::breakage::{BreakageOutbox, DaemonOutbox};
use ah_rest_server::account_limits::scheduler::SeededExerciseDraw;
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, AccountSource, DatabaseSessionActivity, FixedJitter, ManualClock,
    ScheduledAccount, SchedulerDeps,
};
use ah_rest_server::account_limits::settings::SettingsSource;
use ah_rest_server::sdk_auth::LimitIngestBinding;
use ah_rest_server::{
    Server, ServerConfig, data_auth::UiCredentialKind, dependencies::DefaultServerDependencies,
};
use async_trait::async_trait;
use client_common::{Fixture, ManualTimer, SeededRandom, fake_token, hour, reporting_client};
use exercise_fixtures::{FallbackScreen, ScriptedFallback, UsageProvider};
use serde_json::{Value, json};

/// The scheduler's clock.
const NOW: i64 = 1_800_000_000_000;
const HOUR_MS: i64 = 3_600_000;
const DEVICE: &str = "dev-al22-breakage";
/// The invented access token of the API accounts.
const ACCESS_TOKEN: &str = "sk-ant-oat01-AL22MARKER-breakage-access-5d2e";

/// The markers seeded into the fixtures. None may leave a parser.
const MARKERS: &[&str] = &[
    "drift.marker@example.invalid",
    "Acme Marker Org",
    "al22-marker-account",
    "73.456789",
    "2031-07-19T11:22:33Z",
    "Fixture Org AL19",
    ACCESS_TOKEN,
];

// ---------------------------------------------------------------------------
// The log capture
// ---------------------------------------------------------------------------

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

impl CapturedLog {
    /// The process-wide capture of every log line at every level.
    fn global() -> Self {
        static LOG: std::sync::OnceLock<CapturedLog> = std::sync::OnceLock::new();
        LOG.get_or_init(|| {
            let log = CapturedLog::default();
            let writer = log.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            let _ = tracing::subscriber::set_global_default(subscriber);
            log
        })
        .clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("log")).into_owned()
    }
}

// ---------------------------------------------------------------------------
// The outbox, as the daemon builds it
// ---------------------------------------------------------------------------

/// The `[breakage-reports]` gate over real configuration files, through the
/// real loader.
fn gate_source(config_dir: &std::path::Path, user_toml: &str) -> GateSource {
    std::fs::write(config_dir.join("user.toml"), user_toml).expect("user config");
    let config_dir = config_dir.to_path_buf();
    Arc::new(move || {
        let paths = config_core::paths::Paths {
            system: config_dir.join("system.toml"),
            user: config_dir.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let Ok(resolved) = config_core::load_all_with_policy(
            &paths,
            None,
            &[],
            config_core::FileLayerPolicy::RejectInvalid,
        ) else {
            return OutboxService::closed_gate();
        };
        let layers: Vec<BreakageReportsLayer> = resolved
            .layers
            .iter()
            .filter_map(|layer| {
                BreakageReportsLayer::from_layer_document(
                    ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                    &layer.json,
                )
                .ok()
                .flatten()
            })
            .collect();
        let enforced: BTreeSet<String> = resolved.provenance.enforced.clone();
        ConsentGate::new(&layers, &enforced, KillSwitches::NONE)
    })
}

/// The daemon's outbox over a temporary state and configuration directory.
struct DaemonOutboxFixture {
    service: Arc<OutboxService>,
    timer: Arc<ManualTimer>,
    _dir: tempfile::TempDir,
}

impl DaemonOutboxFixture {
    /// With `consented`, reporting is enabled toward `endpoint` and the
    /// operator's consent receipt is on file (what `ah breakage-reports
    /// enable` leaves); otherwise nothing is configured, so reporting is off.
    fn new(timer: Arc<ManualTimer>, consented: Option<&str>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let store = InstallationStore::new(dir.path().join("state"));
        let user_toml = match consented {
            Some(endpoint) => {
                store
                    .save(&InstallationRecord {
                        token: InstallationToken::parse(&fake_token(22)).expect("a token"),
                        consent: ConsentReceipt::now(timer.now_unix()).expect("in range"),
                        stopped: None,
                    })
                    .expect("save the installation");
                format!("[breakage-reports]\nenabled = true\nendpoint = \"{endpoint}\"\n")
            }
            None => String::new(),
        };
        let service = Arc::new(OutboxService::new(
            Outbox::new(reporting_client(), timer.clone()),
            store,
            gate_source(&config_dir, &user_toml),
        ));
        Self {
            service,
            timer,
            _dir: dir,
        }
    }

    fn outbox(&self) -> Arc<dyn BreakageOutbox> {
        Arc::new(DaemonOutbox(Arc::clone(&self.service)))
    }

    fn open_keys(&self) -> usize {
        self.service.outbox().lock().expect("outbox").open_keys()
    }

    /// Close the hour and return the reports the sender would post.
    fn reports_after_the_hour(&self) -> Vec<Vec<u8>> {
        self.timer.set(self.timer.now_unix() + 3_600);
        self.service.preview().reports
    }

    /// One sender cycle, with the gate rebuilt from the configuration.
    async fn send(&self) -> ah_breakage_report::client::DrainSummary {
        let mut sender = Sender::new(
            HttpTransport::new().expect("transport"),
            self.service.store().clone(),
            self.timer.clone(),
            Box::new(SeededRandom::new(22)),
        );
        let service = Arc::clone(&self.service);
        sender.run_cycle_with(service.outbox(), &|| service.refresh_gate()).await
    }
}

// ---------------------------------------------------------------------------
// Collectors and accounts
// ---------------------------------------------------------------------------

/// What a scripted collector answers every call with.
type ScriptedAnswer =
    Box<dyn Fn(&CollectContext) -> Result<CollectedLimits, CollectError> + Send + Sync>;

/// A scripted collector (module docs, "Mocks"): every call answers
/// `answer()`, and it says the parsed program is `version`.
struct ScriptedCollector {
    id: &'static str,
    rank: CollectorRank,
    answer: ScriptedAnswer,
    version: Option<&'static str>,
}

#[async_trait]
impl AccountLimitCollector for ScriptedCollector {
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
        format!("{}.example.invalid", self.id.replace('.', "-"))
    }
    async fn component_version(&self, _account: &AccountRef) -> Option<String> {
        self.version.map(str::to_string)
    }
    async fn collect(
        &self,
        _account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        (self.answer)(ctx)
    }
}

/// The browser collector's mapping of a page capture (`ah-cli`'s
/// `browser_page_collector.rs`): the production page parser, its drift as
/// `CollectError::drift(surface, detail)`.
fn page_collector(meters: Vec<DomMeter>) -> Arc<dyn AccountLimitCollector> {
    Arc::new(ScriptedCollector {
        id: "browser_page",
        rank: CollectorRank::BrowserPage,
        answer: Box::new(move |_| {
            read_page(BrowserService::Claude, PageReading::Dom(&meters))
                .map(|_| CollectedLimits::default())
                .map_err(|drift| CollectError::drift(drift.surface, drift.detail()))
        }),
        version: None,
    })
}

/// The agent-screen collector's mapping of a capture (`ah-cli`'s
/// `agent_screen_collector.rs`): the production screen parser, its drift as
/// `CollectError::drift(surface, screens::drift_detail)`.
fn screen_collector(
    route: ScreenRoute,
    text: &'static str,
    version: &'static str,
) -> Arc<dyn AccountLimitCollector> {
    Arc::new(ScriptedCollector {
        id: "agent_screen",
        rank: CollectorRank::AgentScreen,
        answer: Box::new(move |ctx| {
            read_screen(route, &ScreenInput::new(text, ScreenClock::utc(ctx.now_ms)))
                .map(|_| CollectedLimits::default())
                .map_err(|error| {
                    CollectError::drift(
                        route.surface().id(),
                        ah_account_limits::screens::drift_detail(&error),
                    )
                })
        }),
        version: Some(version),
    })
}

/// A provider API collector that fails with `error` every time.
fn failing_api(error: CollectError) -> Arc<dyn AccountLimitCollector> {
    Arc::new(ScriptedCollector {
        id: "anthropic.oauth_usage",
        rank: CollectorRank::ProviderApi,
        answer: Box::new(move |_| Err(error.clone())),
        version: None,
    })
}

struct OneAccount(ScheduledAccount);

#[async_trait]
impl AccountSource for OneAccount {
    async fn accounts(&self) -> anyhow::Result<Vec<ScheduledAccount>> {
        Ok(vec![self.0.clone()])
    }
}

/// An invented Claude login, `claude:work-a`.
fn account() -> ScheduledAccount {
    ScheduledAccount {
        account: AccountRef {
            account_id: "claude:work-a".to_string(),
            agent: ah_domain_types::AgentSoftware::Claude,
            account_name: "work-a".to_string(),
            limit_provider: LimitProvider::Anthropic,
            credential_kind: Some(CredentialKindFact::RotatingToken),
            headers: AccountHeaders::new([(
                "authorization".to_string(),
                format!("Bearer {ACCESS_TOKEN}"),
            )]),
            access_expires_at_ms: Some(NOW + 30 * 24 * HOUR_MS),
            oauth_scopes: None,
            google_cloud_project: None,
            browser_profile: None,
        },
        credential_generation: 1,
        credential_changed_at_ms: None,
        credential_unusable: None,
    }
}

fn settings() -> Arc<dyn SettingsSource> {
    // The opt-in fallbacks on, so that the page and screen legs run.
    let settings = AccountLimitsSettings {
        refresh_enabled: true,
        browser_enabled: true,
        agent_screen_enabled: true,
        ..AccountLimitsSettings::default()
    };
    Arc::new(move || Ok(settings.clone()))
}

/// One collector's scheduler over its own daemon database, reporting into
/// `outbox`.
struct Leg {
    _dir: tempfile::TempDir,
    database: Arc<Database>,
    clock: Arc<ManualClock>,
    scheduler: AccountLimitsScheduler,
}

impl Leg {
    async fn new(
        collector: Arc<dyn AccountLimitCollector>,
        outbox: Arc<dyn BreakageOutbox>,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("create and migrate the daemon database"),
        );
        let clock = Arc::new(ManualClock::new(NOW));
        let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
            database: database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.into(),
            settings: settings(),
            accounts: Arc::new(OneAccount(account())),
            sessions: Arc::new(DatabaseSessionActivity::new(
                database.clone(),
                DEFAULT_TENANT_ID,
            )),
            collectors: vec![collector],
            clock: clock.clone(),
            jitter: Arc::new(FixedJitter(0.0)),
        })
        .with_breakage(outbox);
        Self {
            _dir: dir,
            database,
            clock,
            scheduler,
        }
    }

    /// One manual refresh of `claude:work-a`, then wait for its judgement.
    async fn refresh(&self) {
        let _ = self.scheduler.refresh_account("claude:work-a").await;
        self.scheduler.breakage().expect("installed").idle().await;
    }

    /// `times` refreshes, each after the previous one's backoff has passed.
    async fn refresh_times(&self, times: usize) {
        for _ in 0..times {
            self.refresh().await;
            self.clock.advance(Duration::from_secs(7 * 3_600));
        }
    }

    fn built(&self) -> u64 {
        self.scheduler.breakage().expect("installed").events_built()
    }

    /// A passive observation of `claude:work-a` a minute ago: its proxied
    /// traffic succeeded (the evidence of the 401/403 rule).
    async fn record_proxy_success(&self) {
        self.record_observation(LimitSource::ProxyHeader, NOW - 60_000).await;
    }

    /// An observation of `claude:work-a`'s 5-hour window through `source`,
    /// made at `at`.
    async fn record_observation(&self, source: LimitSource, at: i64) {
        let source_detail = match source {
            LimitSource::ProxyHeader => Some("anthropic-ratelimit-unified".into()),
            _ => None,
        };
        let observation = WindowObservation {
            values: WindowValues {
                account_id: "claude:work-a".into(),
                agent: "claude".into(),
                limit_provider: LimitProvider::Anthropic,
                window_kind: WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(20.0),
                used: None,
                limit_value: None,
                unit: None,
                status: WindowStatus::Ok,
                reset_at_ms: Some(NOW + HOUR_MS),
                window_seconds: None,
                observed_at_ms: at,
                source,
                source_detail,
                device_id: DEVICE.into(),
                observation_id: ObservationId::generate(at),
            },
            observed_at_raw_ms: at,
            reset_basis: ResetBasis::Absolute,
        };
        AccountLimitStore::new(self.database.pool())
            .record_observation(DEFAULT_TENANT_ID, &observation, None, NOW)
            .await
            .expect("record the observation");
    }
}

/// The fixture provider answering the Anthropic usage endpoint with `reply`.
async fn provider(reply: UsageReply) -> (String, tokio::task::JoinHandle<()>) {
    let state = ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    state.set_usage_script(UsageScript::default().with(UsageFixture::Anthropic, reply));
    let (address, task) =
        ah_cred_test_server::serve(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), state)
            .await
            .expect("serve the fixture provider");
    (format!("http://{address}"), task)
}

fn status_reply(status: u16) -> UsageReply {
    UsageReply {
        status,
        ..UsageReply::json(json!({"error": {"message": "Acme Marker Org fixture error"}}))
    }
}

/// A drifted usage body holding every marker.
fn drifted_body() -> Value {
    json!({
        "five_hour": {"utilization": "73.456789", "resets_at": "2031-07-19T11:22:33Z"},
        "seven_day": {"utilization": 12.0, "resets_at": "2031-07-19T11:22:33Z"},
        "acme_marker_member": {
            "email": "drift.marker@example.invalid",
            "organization": "Acme Marker Org",
            "account": "al22-marker-account"
        }
    })
}

/// Claude's usage meters with one that does not read (invented values).
fn drifted_meters() -> Vec<DomMeter> {
    vec![
        DomMeter {
            label: Some("Current session".to_string()),
            used: Some(json!("37")),
            limit: Some(json!("100")),
            window_seconds: Some(json!("18000")),
            reset_at: Some("2031-07-19T11:22:33Z".to_string()),
            text: Some("Acme Marker Org session".to_string()),
        },
        DomMeter {
            label: Some("Weekly limit".to_string()),
            used: Some(json!("drift.marker@example.invalid")),
            limit: Some(json!("100")),
            window_seconds: Some(json!("604800")),
            reset_at: None,
            text: Some("al22-marker-account".to_string()),
        },
    ]
}

const CLAUDE_UNKNOWN_SCREEN: &str =
    include_str!("../../ah-account-limits/tests/fixtures/agent_screens/claude/tui_unknown.txt");
const GEMINI_CHANGED_ROW: &str = include_str!(
    "../../ah-account-limits/tests/fixtures/agent_screens/gemini/tui_model_changed_row.txt"
);

/// Every leg that must report: drift on the provider API, the browser page
/// and two agent screens, and each persistent HTTP status. Returns the
/// number of events each leg must add, by `(collection_path, surface,
/// error_class)`.
async fn drift_and_status_legs(
    outbox: &Arc<dyn BreakageOutbox>,
) -> (Vec<(&'static str, &'static str, &'static str)>, u64) {
    let mut built = 0;
    // provider_api: the production collector against a drifted body.
    let (url, provider_task) = provider(UsageReply::json(drifted_body())).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.refresh().await;
    built += leg.built();
    provider_task.abort();

    // browser_page and agent_output.
    for collector in [
        page_collector(drifted_meters()),
        screen_collector(
            ScreenRoute::ClaudeUsageScreen,
            CLAUDE_UNKNOWN_SCREEN,
            "2.1.300",
        ),
        screen_collector(ScreenRoute::GeminiModelScreen, GEMINI_CHANGED_ROW, "0.9.0"),
    ] {
        let leg = Leg::new(collector, outbox.clone()).await;
        leg.refresh().await;
        built += leg.built();
    }

    // HTTP statuses through the production collector.
    let (url, provider_task) = provider(status_reply(404)).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.refresh().await;
    built += leg.built();
    provider_task.abort();

    // 401: once with the account's proxied traffic succeeding.
    let (url, provider_task) = provider(UsageReply::unauthorized()).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.record_proxy_success().await;
    leg.refresh().await;
    built += leg.built();
    provider_task.abort();

    // 429: the third consecutive throttle, each after its Retry-After.
    let (url, provider_task) = provider(UsageReply::throttled(1)).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.refresh_times(3).await;
    built += leg.built();
    provider_task.abort();

    // 5xx: once the backoff reached its 6-hour cap (the eighth failure).
    let (url, provider_task) = provider(status_reply(502)).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.refresh_times(8).await;
    built += leg.built();
    provider_task.abort();

    (
        vec![
            ("provider_api", "anthropic.oauth_usage", "type_mismatch"),
            (
                "browser_page",
                "anthropic.claude_ai_usage_page",
                "dom_value_unparseable",
            ),
            (
                "agent_output",
                "anthropic.claude_code_usage",
                "unknown_variant",
            ),
            (
                "agent_output",
                "google_code_assist.gemini_cli_stats",
                "missing_field",
            ),
            ("provider_api", "anthropic.oauth_usage", "http_404"),
            ("provider_api", "anthropic.oauth_usage", "http_401"),
            ("provider_api", "anthropic.oauth_usage", "http_429"),
            ("provider_api", "anthropic.oauth_usage", "http_5xx"),
        ],
        built,
    )
}

/// Every leg the handoff excludes: none may build an event.
async fn excluded_legs(outbox: &Arc<dyn BreakageOutbox>) -> u64 {
    let mut built = 0;
    for error in [
        CollectError::SignedOut,
        CollectError::INVALID,
        CollectError::Unsupported,
        CollectError::CredentialExpiredAwaitingAgentRefresh,
        CollectError::transport("connect"),
        CollectError::transport("timeout"),
        CollectError::transport("body"),
        CollectError::Transport {
            code: "status_other",
            status: Some(HttpStatusClass::Other),
        },
        CollectError::Throttled { retry_after: None },
    ] {
        let leg = Leg::new(failing_api(error), outbox.clone()).await;
        leg.refresh().await;
        built += leg.built();
    }
    // A 401 without proxied traffic is the account's own credential.
    let (url, provider_task) = provider(UsageReply::unauthorized()).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.refresh().await;
    built += leg.built();
    provider_task.abort();
    // A 5xx before the backoff cap.
    let (url, provider_task) = provider(status_reply(500)).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.refresh_times(3).await;
    built += leg.built();
    provider_task.abort();
    built
}

fn report_key(report: &Value) -> (String, String, String) {
    let text = |name: &str| report[name].as_str().expect("a string").to_string();
    (
        text("collection_path"),
        text("surface"),
        text("error_class"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_drift_on_each_path_submits_one_validated_event() {
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let ingest = Fixture::start(Arc::clone(&timer)).await;
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), Some(&ingest.endpoint()));
    let outbox = daemon.outbox();

    let (expected, built) = drift_and_status_legs(&outbox).await;
    assert_eq!(built, expected.len() as u64, "one event per reporting leg");
    assert_eq!(
        excluded_legs(&outbox).await,
        0,
        "the excluded outcomes build nothing"
    );
    assert_eq!(daemon.open_keys(), expected.len(), "one outbox key per leg");

    let reports = daemon.reports_after_the_hour();
    assert_eq!(reports.len(), expected.len());
    let now = timer.now_unix();
    let mut seen = Vec::new();
    for bytes in &reports {
        validate_report_at(bytes, now).expect("the real validator accepts the report");
        let report: Value = serde_json::from_slice(bytes).expect("JSON");
        assert_eq!(report["occurrences"], 1, "{report}");
        assert_eq!(report["subsystem"], "account-limits");
        let (path, surface, class) = report_key(&report);
        match (path.as_str(), surface.as_str(), class.as_str()) {
            ("provider_api", _, "type_mismatch") => {
                assert_eq!(report["variant"], "v1");
                assert_eq!(report["changed_fields"][0]["path"], "five_hour.utilization");
            }
            ("browser_page", ..) => {
                assert_eq!(report["variant"], "claude_dom_meters_v1");
                assert_eq!(report["changed_fields"][0]["path"], "usage_meter.used");
            }
            ("agent_output", "anthropic.claude_code_usage", _) => {
                assert_eq!(report["variant"], "unknown");
                assert_eq!(report["client"]["component_version"], "2.1.300");
                assert_eq!(report["changed_fields"], json!([]));
            }
            ("agent_output", "google_code_assist.gemini_cli_stats", _) => {
                assert_eq!(report["variant"], "tui_model_usage_v1");
                assert_eq!(report["client"]["component_version"], "0.9.0");
                // One segment: the driver's pattern id, never screen text.
                assert_eq!(
                    report["changed_fields"][0]["path"],
                    "gemini_model_usage_row"
                );
            }
            (_, _, http) if http.starts_with("http_") => {
                assert_eq!(report["variant"], "unknown");
                assert_eq!(report["changed_fields"], json!([]));
                assert!(report["client"].get("component_version").is_none());
            }
            other => panic!("unexpected report {other:?}: {report}"),
        }
        seen.push((path, surface, class));
    }
    let mut expected: Vec<(String, String, String)> = expected
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect();
    expected.sort();
    seen.sort();
    assert_eq!(seen, expected);

    // The sender posts exactly these, and the fixture's validator agrees.
    let summary = daemon.send().await;
    assert_eq!(summary.delivered, reports.len(), "{summary:?}");
    let received = ingest.report_requests();
    assert_eq!(received.len(), reports.len());
    assert!(received.iter().all(|request| request.valid == Some(true)));
}

/// The `http_401` rule's evidence is a recent proxied observation of the
/// account, wherever it is stored: a newer reading of the collector itself
/// replaces the proxy's latest row (the merge rule prefers the newer
/// observation), yet the proxy's observation is still in the history and
/// still shows that the account's traffic worked within the hour. That is
/// the case the rule exists for: the collector worked until a moment ago and
/// its endpoint now refuses a credential the agent still uses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_a_401_sees_proxy_traffic_behind_a_newer_api_reading() {
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let ingest = Fixture::start(Arc::clone(&timer)).await;
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), Some(&ingest.endpoint()));
    let outbox = daemon.outbox();

    let (url, provider_task) = provider(UsageReply::unauthorized()).await;
    let leg = Leg::new(
        Arc::new(AnthropicOauthUsageCollector::with_base_url(&url)),
        outbox.clone(),
    )
    .await;
    leg.record_proxy_success().await;
    leg.record_observation(LimitSource::ProviderApi, NOW - 30_000).await;
    // Vacuity guard: the proxy's observation is no longer a latest row.
    let latest = AccountLimitStore::new(leg.database.pool())
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read the latest rows");
    assert!(!latest.is_empty());
    assert!(
        latest.iter().all(|row| row.values.source == LimitSource::ProviderApi),
        "the newer provider_api reading holds every latest row"
    );

    leg.refresh().await;
    provider_task.abort();
    assert_eq!(leg.built(), 1, "the 401 is reported");
    let reports = daemon.reports_after_the_hour();
    assert_eq!(reports.len(), 1);
    let report: Value = serde_json::from_slice(&reports[0]).expect("JSON");
    assert_eq!(report["error_class"], "http_401", "{report}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_with_reporting_off_nothing_is_built_or_sent() {
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let ingest = Fixture::start(Arc::clone(&timer)).await;
    // Reporting is not enabled: the gate is off.
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), None);
    let outbox = daemon.outbox();
    assert!(outbox.reporting().is_none(), "the gate is off");

    let (_, built) = drift_and_status_legs(&outbox).await;
    assert_eq!(built, 0, "no event is built with reporting off");
    assert_eq!(daemon.open_keys(), 0, "nothing reached the outbox");
    assert!(daemon.reports_after_the_hour().is_empty());
    let summary = daemon.send().await;
    assert_eq!(summary.requests, 0, "{summary:?}");
    assert_eq!(
        ingest.requests().len(),
        0,
        "the ingest fixture was never called"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_no_event_or_log_line_carries_a_seeded_marker() {
    let log = CapturedLog::global();
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let ingest = Fixture::start(Arc::clone(&timer)).await;
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), Some(&ingest.endpoint()));
    let outbox = daemon.outbox();

    // Vacuity guard: the markers are in what the legs serve.
    let served = format!(
        "{} {:?} {CLAUDE_UNKNOWN_SCREEN}",
        drifted_body(),
        drifted_meters()
    );
    for marker in &MARKERS[..6] {
        assert!(served.contains(marker), "the fixtures hold {marker}");
    }
    let (expected, built) = drift_and_status_legs(&outbox).await;
    assert_eq!(
        built,
        expected.len() as u64,
        "an event was built on every path"
    );

    let reports = daemon.reports_after_the_hour();
    let summary = daemon.send().await;
    assert_eq!(summary.delivered, reports.len());
    let local_log = daemon.service.store().log().read_lines().expect("the local log");
    assert_eq!(
        local_log.len(),
        reports.len(),
        "the local log holds the sent reports"
    );
    let sent: Vec<String> = ingest
        .report_requests()
        .into_iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    let captured = log.text();
    assert!(
        captured.contains("breakage event was counted"),
        "the log capture is live and saw the reporting (positive control)"
    );

    let mut hits = 0;
    for text in reports
        .iter()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .chain(local_log)
        .chain(sent)
        .chain(std::iter::once(captured.clone()))
    {
        for marker in MARKERS {
            hits += text.matches(marker).count();
        }
    }
    let _ = writeln!(
        std::io::stderr(),
        "privacy scan: {} reports, {} bytes of captured log, {hits} occurrence(s) of {} seeded markers",
        reports.len(),
        captured.len(),
        MARKERS.len()
    );
    assert_eq!(hits, 0, "a seeded marker left a parser");
}

/// The daemon's real router and data-auth layer, serving `service`.
async fn start_server(
    service: Arc<OutboxService>,
) -> (
    String,
    Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    Arc<ah_rest_server::data_auth::UiAuth>,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        breakage_reports: Some(service),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base, sdk_tokens, ui_auth, temp, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_al22_a_sandboxed_capture_wrapper_submits_nothing() {
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let ingest = Fixture::start(Arc::clone(&timer)).await;
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), Some(&ingest.endpoint()));
    let (base, sdk_tokens, ui_auth, _temp, server) =
        start_server(Arc::clone(&daemon.service)).await;
    let event = ah_account_limits::breakage::Breakage::Http {
        surface: "anthropic.oauth_usage",
        class: ah_breakage_report::ErrorClass::Http404,
    }
    .event(LimitSource::ProxyBody, None)
    .expect("valid")
    .to_json_bytes()
    .expect("wire");
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let post = |authorization: String| {
        http.post(format!("{base}/api/v1/breakage-reports/outbox"))
            .header("content-type", "application/json")
            .header("authorization", authorization)
            .body(event.clone())
            .send()
    };

    // The capability a sandboxed capture wrapper holds (sink (b), AL2c).
    let grant = sdk_tokens
        .mint_limit_ingest_token(
            "session-al22",
            &["claude:work-a".to_string()],
            LimitIngestBinding::Detached,
        )
        .expect("mint a limit-ingest token");
    let response = post(format!("AhSessionToken {}", grant.token)).await.expect("post");
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(daemon.open_keys(), 0, "the refused event left no trace");

    // Positive control: the GUI token a host wrapper is handed is admitted.
    let gui = ui_auth.mint(UiCredentialKind::GuiToken).expect("a GUI token");
    let response = post(format!("AhUiToken {gui}")).await.expect("post");
    assert_eq!(response.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(daemon.open_keys(), 1);
    server.abort();
}

// ---------------------------------------------------------------------------
// Fallback exercise (milestone AL23)
// ---------------------------------------------------------------------------

/// A scheduler of `claude:work-a` with the production Anthropic usage
/// collector against `provider` (the primary) and `fallback`, the exercise
/// at ratio 1, reporting into `outbox`.
fn exercise_scheduler(
    database: Arc<Database>,
    clock: Arc<ManualClock>,
    provider: &UsageProvider,
    fallback: Arc<ScriptedFallback>,
    outbox: Arc<dyn BreakageOutbox>,
) -> AccountLimitsScheduler {
    let mut settings = AccountLimitsSettings {
        refresh_enabled: true,
        agent_screen_enabled: true,
        ..AccountLimitsSettings::default()
    };
    settings.fallback_exercise.ratio = 1.0;
    AccountLimitsScheduler::new(SchedulerDeps {
        database: database.clone(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: DEVICE.into(),
        settings: Arc::new(move || Ok(settings.clone())),
        accounts: Arc::new(OneAccount(account())),
        sessions: Arc::new(DatabaseSessionActivity::new(database, DEFAULT_TENANT_ID)),
        collectors: vec![
            Arc::new(AnthropicOauthUsageCollector::with_base_url(&provider.url)),
            fallback,
        ],
        clock,
        jitter: Arc::new(FixedJitter(0.0)),
    })
    .with_breakage(outbox)
    .with_exercise_draw(Arc::new(SeededExerciseDraw::new(23)))
}

/// Milestone AL23 (spec § Collector health, "Fallback exercise"; AL-AREQ9:
/// "with the exercise ratio at 1, a broken fallback is reported while the
/// primary path still succeeds"): an exercise of a drifted fallback yields
/// one validated event on the fallback's surface, through AL22; a
/// disagreement yields none while `REPORT_FALLBACK_DISAGREEMENTS` is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_fallback_exercise_drift_reports_through_al22() {
    // Checked at compile time: report contract v1 has no class for a
    // disagreement (Open Question 8), so the constant stays off.
    const {
        assert!(!ah_rest_server::account_limits::breakage::REPORT_FALLBACK_DISAGREEMENTS);
    }
    let session_reset = NOW + 3 * HOUR_MS + 17 * 60_000;
    let week_reset = NOW + 4 * 24 * HOUR_MS;
    let provider = UsageProvider::start().await;
    provider.answer(62.0, 55.0, session_reset, week_reset);

    // A drifted fallback: one validated `agent_output` event, while the
    // primary path succeeds and records its windows.
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let ingest = Fixture::start(Arc::clone(&timer)).await;
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), Some(&ingest.endpoint()));
    let dir = tempfile::tempdir().expect("tempdir");
    let database = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
            .await
            .expect("create and migrate the daemon database"),
    );
    let drifted = Arc::new(ScriptedFallback::new(
        "agent_screen",
        CollectorRank::AgentScreen,
        "claude:work-a",
        FallbackScreen::Unknown,
    ));
    let scheduler = exercise_scheduler(
        database.clone(),
        Arc::new(ManualClock::new(NOW)),
        &provider,
        drifted.clone(),
        daemon.outbox(),
    );
    let report = scheduler.tick().await;
    scheduler.breakage().expect("installed").idle().await;
    assert_eq!((report.calls, report.exercises), (1, 1), "{report:?}");
    assert_eq!(drifted.launches(), 1);
    let store = AccountLimitStore::new(database.pool());
    let state = store
        .collector_state(DEFAULT_TENANT_ID, "claude:work-a", "agent_screen")
        .await
        .expect("read the state")
        .expect("the fallback's state");
    assert_eq!(
        state.last_outcome,
        Some(ah_account_limits::CollectorOutcome::Drift)
    );
    assert_eq!(state.last_variant.as_deref(), Some("unknown"));
    assert!(
        state.backoff_until_ms.is_some_and(|until| until > NOW),
        "backed off"
    );
    let latest = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("latest windows");
    assert!(
        !latest.is_empty()
            && latest.iter().all(|row| row.values.source == LimitSource::ProviderApi),
        "the primary path succeeded: {latest:#?}"
    );
    assert_eq!(scheduler.breakage().expect("installed").events_built(), 1);
    let reports = daemon.reports_after_the_hour();
    assert_eq!(reports.len(), 1, "one event");
    validate_report_at(&reports[0], timer.now_unix()).expect("the real validator accepts it");
    let event: Value = serde_json::from_slice(&reports[0]).expect("JSON");
    assert_eq!(event["collection_path"], "agent_output", "{event}");
    assert_eq!(event["surface"], "anthropic.claude_code_usage", "{event}");
    assert_eq!(event["error_class"], "unknown_variant", "{event}");
    assert_eq!(event["variant"], "unknown", "{event}");
    let summary = daemon.send().await;
    assert_eq!(summary.delivered, 1, "{summary:?}");
    assert!(ingest.report_requests().iter().all(|request| request.valid == Some(true)));

    // A disagreeing fallback: three disagreements in a row, no event.
    let timer = ManualTimer::at(hour("2031-07-18T10:00:00Z") + 600);
    let daemon = DaemonOutboxFixture::new(Arc::clone(&timer), Some(&ingest.endpoint()));
    let dir = tempfile::tempdir().expect("tempdir");
    let database = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
            .await
            .expect("create and migrate the daemon database"),
    );
    let disagreeing = Arc::new(ScriptedFallback::new(
        "agent_screen",
        CollectorRank::AgentScreen,
        "claude:work-a",
        FallbackScreen::Usage {
            session: 90.0,
            week: 55.0,
            session_reset_ms: session_reset,
            week_reset_ms: week_reset,
        },
    ));
    let clock = Arc::new(ManualClock::new(NOW));
    let scheduler = exercise_scheduler(
        database.clone(),
        clock.clone(),
        &provider,
        disagreeing.clone(),
        daemon.outbox(),
    );
    for _ in 0..3 {
        assert_eq!(scheduler.tick().await.exercises, 1);
        clock.advance(Duration::from_secs(30 * 60));
    }
    scheduler.breakage().expect("installed").idle().await;
    let state = AccountLimitStore::new(database.pool())
        .collector_state(DEFAULT_TENANT_ID, "claude:work-a", "agent_screen")
        .await
        .expect("read the state")
        .expect("the fallback's state");
    assert_eq!(
        state.exercise.last_outcome,
        Some(ah_account_limits::exercise::ExerciseOutcome::Disagree)
    );
    assert_eq!(state.exercise.consecutive_disagreements, 3);
    assert_eq!(scheduler.breakage().expect("installed").events_built(), 0);
    assert_eq!(daemon.open_keys(), 0, "a disagreement is not reported");
    assert!(daemon.reports_after_the_hour().is_empty());
}
