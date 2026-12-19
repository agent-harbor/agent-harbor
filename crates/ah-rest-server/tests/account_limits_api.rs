// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits dashboard's read-only REST API and SSE stream
//! (`specs/Account-Limits-Dashboard.md` § REST API; milestone AL3 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database) is served on loopback TCP and driven with plain
//! HTTP. Its credential registry is a real `accounts.toml` with real
//! credential files in a temporary directory, written with
//! `ah_credentials::storage`. Windows and credential facts are written with
//! the real `AccountLimitStore` through a **second, independently opened
//! database** on the same file, which stands in for the `llm-api-proxy`
//! process: it shares no pool, no channel and no memory with the server, just
//! as the proxy's sink (a) does.
//!
//! # Mocks
//!
//! Only the provider, in the manual-refresh tests (AL11): `ah-cred-test-server`
//! replaces `api.anthropic.com` (no real accounts in CI, external determinism,
//! blast radius on the operator's accounts), and the production refresh
//! scheduler and Anthropic usage collector call it. The fallback exercise
//! test (AL23) also runs a scripted agent-screen fallback,
//! `common/exercise_fixtures.rs`'s `ScriptedFallback`, justified there.
//! The in-flight list test (AL25) runs a `HeldCollector`, which holds a
//! usage-API call open until the test releases it; no fixture server can do
//! that deterministically. Nothing else is mocked. UI credentials are minted from the server's own `UiAuth` store (the
//! store the control socket mints into; the control socket's peer checks are
//! tested against a real daemon in `crates/ah-cli/tests/daemon_rest.rs`), and
//! session capability tokens from the server's own issuer, for a session
//! created in the server's own session store. Every account, device, token
//! and credential here is an invented fixture; the "secrets" are marker
//! strings that exist only to be searched for.

#[path = "common/exercise_fixtures.rs"]
mod exercise_fixtures;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::{collections::HashMap, pin::Pin, sync::Arc, time::Duration};

use ah_account_limits::AnthropicOauthUsageCollector;
use ah_account_limits::{
    CollectorOutcome, CredentialFacts, CredentialKindFact, FactorFact, LimitProvider, LimitSource,
    ObservationId, RefreshUrgencyFact, ResetBasis, SignedInState, VerifyResultFact, WindowKind,
    WindowObservation, WindowStatus, WindowValues,
};
use ah_config_types::account_limits::AccountLimitsSettings;
use ah_credentials::{Account, CredentialsConfig, kind::CredentialKind, types::AccountRegistry};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{AccountLimitStore, CollectorStateRow, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::account_limits::manual::ManualRefresh;
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, DatabaseSessionActivity, FixedJitter, RegistryAccountSource,
    SchedulerDeps, SettingsSource, SystemClock,
};
use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{
        ACCOUNT_LIMITS_SOURCE, LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE, UiAuth,
        UiCredentialKind,
    },
    dependencies::DefaultServerDependencies,
    sdk_auth::{LimitIngestBinding, SdkTokenIssuer},
};
use futures::{Stream, StreamExt as _};
use reqwest::{StatusCode, header};
use serde_json::Value;
use tokio::task::JoinHandle;

use failure_log::FailureLog;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// The API key of the server that has REST authentication configured.
const API_KEY: &str = "al3-invented-operator-api-key";

/// Marker "secrets" stored in the registry's credential files. None may
/// appear in any response or SSE frame.
const SECRET_MARKERS: [&str; 5] = [
    "sk-ant-oat01-AL3MARKER-claude-work-a-access-0f9e2b",
    "sk-ant-ort01-AL3MARKER-claude-work-a-refresh-77aa1c",
    "AL3MARKER-codex-work-b-id-token-c0ffee",
    "AIzaAL3MARKERgeminiApiKey00000000000000",
    "sk-ant-oat01-AL3MARKER-claude-idle-access-5150",
];

/// The device the "proxy" observes from.
const PROXY_DEVICE: &str = "dev-al3-proxy-fixture";

/// The device a manual refresh observes from (AL11).
const REFRESH_DEVICE: &str = "dev-al11-daemon-fixture";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    sdk_tokens: Arc<SdkTokenIssuer>,
    agent_session_id: String,
    /// The second, independent connection: the "proxy process".
    proxy_db: Database,
    /// The server's own database handle, for writes this process makes.
    server_db: Arc<Database>,
    /// When the fixture rows were written.
    seeded_at_ms: i64,
    /// The server's registry file (`accounts.toml`).
    accounts_file: std::path::PathBuf,
    /// The server's registry, for rewriting a credential.
    credentials: CredentialsConfig,
    /// The refresh scheduler the manual refresh runs on, when one was
    /// installed (`RefreshSetup`); a test ticks it to run unattended refreshes.
    scheduler: Option<Arc<AccountLimitsScheduler>>,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/account-limits{path}", self.base)
    }

    fn gui_token(&self) -> String {
        self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint GUI token")
    }

    fn session_token(&self, sources: &[&str]) -> String {
        let sources: Vec<String> = sources.iter().map(|s| s.to_string()).collect();
        self.sdk_tokens
            .mint_session_capability_token(&self.agent_session_id, &sources)
            .expect("mint session token")
    }
}

fn account(name: &str, agent: AgentSoftware) -> Account {
    Account::new(name.to_string(), agent)
}

/// Write the fixture registry and its credential files (with the markers).
async fn seed_registry(credentials: &CredentialsConfig) {
    let work_a = account("work-a", AgentSoftware::Claude);
    let work_b = account("work-b", AgentSoftware::Codex);
    let mut api_key = account("api-key", AgentSoftware::Gemini);
    api_key.credential_kind = Some(CredentialKind::StaticKey);
    let idle = account("idle", AgentSoftware::Claude);
    // A registry account with no stored credential: only the store knows
    // anything about it (a stale window).
    let quiet = account("quiet", AgentSoftware::Codex);

    let mut registry = AccountRegistry::new();
    for account in [&work_a, &work_b, &api_key, &idle, &quiet] {
        registry.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(credentials, &registry)
        .await
        .expect("write the fixture registry");

    let files = [
        (
            &work_a,
            serde_json::json!({ "claudeAiOauth": {
                "accessToken": SECRET_MARKERS[0],
                "refreshToken": SECRET_MARKERS[1],
                "expiresAt": 4_102_444_800_000_u64,
                // A `claude /login` grant always includes `user:profile`,
                // which the usage collector requires (AL12).
                "scopes": ["user:inference", "user:profile"]
            }}),
        ),
        (
            &work_b,
            serde_json::json!({ "tokens": {
                "id_token": SECRET_MARKERS[2],
                "access_token": SECRET_MARKERS[2],
                "refresh_token": SECRET_MARKERS[2]
            }}),
        ),
        (
            &api_key,
            serde_json::json!({ "GEMINI_API_KEY": SECRET_MARKERS[3] }),
        ),
        (
            &idle,
            serde_json::json!({ "claudeAiOauth": {
                "accessToken": SECRET_MARKERS[4],
                "expiresAt": 4_102_444_800_000_u64
            }}),
        ),
    ];
    for (account, data) in files {
        ah_credentials::storage::write_account_credentials(credentials, account, &data, None, None)
            .await
            .expect("write fixture credentials");
    }
}

struct WindowSpec<'a> {
    account_id: &'a str,
    agent: &'a str,
    provider: LimitProvider,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: Option<f64>,
    reset_at_ms: Option<i64>,
    observed_at_ms: i64,
}

fn window_observation(spec: &WindowSpec<'_>) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: spec.account_id.into(),
            agent: spec.agent.into(),
            limit_provider: spec.provider,
            window_kind: spec.kind,
            scope: String::new(),
            label: Some(format!("{} window", spec.kind)),
            used_percent: spec.used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status: spec.status,
            reset_at_ms: spec.reset_at_ms,
            window_seconds: None,
            observed_at_ms: spec.observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: PROXY_DEVICE.into(),
            observation_id: ObservationId::generate(spec.observed_at_ms),
        },
        observed_at_raw_ms: spec.observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Through `db`'s announcing store: on the server's own handle the write is
/// announced to its readers (the list's in-memory view, the change stream),
/// as the daemon's own writes are; on the "proxy process" handle the
/// announcement reaches only that handle, and the server sees the write
/// through its watcher.
async fn record(db: &Database, spec: WindowSpec<'_>) {
    AccountLimitStore::for_database(db)
        .record_observation(
            DEFAULT_TENANT_ID,
            &window_observation(&spec),
            None,
            now_ms(),
        )
        .await
        .expect("record a window from the proxy connection");
}

/// An account with stored rows that is not in the registry (it was removed
/// from it): never listed while the server holds a registry.
const REMOVED_ACCOUNT: &str = "codex:removed";

/// The removed account's credential facts and collector row.
async fn seed_removed_account_facts_and_collector(db: &Database, now: i64) {
    let store = AccountLimitStore::new(db.pool());
    store
        .upsert_credential_facts(
            DEFAULT_TENANT_ID,
            &CredentialFacts {
                account_id: REMOVED_ACCOUNT.into(),
                device_id: PROXY_DEVICE.into(),
                signed_in: SignedInState::SignedIn,
                credential_kind: Some(CredentialKindFact::RotatingToken),
                access_expires_at_ms: Some(now + HOUR_MS),
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some("plus".into()),
                last_verified_at_ms: None,
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: now - MINUTE_MS,
                source: LimitSource::CredentialMetadata,
                observation_id: ObservationId::generate(now - MINUTE_MS),
            },
            now,
        )
        .await
        .expect("seed the removed account's facts");
    store
        .upsert_collector_state(
            DEFAULT_TENANT_ID,
            &CollectorStateRow {
                account_id: REMOVED_ACCOUNT.into(),
                collector: "openai-chatgpt-usage".into(),
                next_due_at_ms: Some(now + 30 * MINUTE_MS),
                last_attempt_at_ms: Some(now - MINUTE_MS),
                last_success_at_ms: Some(now - MINUTE_MS),
                consecutive_failures: 0,
                backoff_until_ms: None,
                last_outcome: Some(CollectorOutcome::Ok),
                last_error_code: None,
                updated_at_ms: now,
                refused_requests: Vec::new(),
                last_variant: None,
                exercise: Default::default(),
            },
        )
        .await
        .expect("seed the removed account's collector");
}

/// The seeded 5-hour window of `account_id`, for a fixture seeded at
/// `seeded_at_ms`, or `None` for an account seeded without one.
/// claude:work-a is fresh at 42.5 % and resets in three hours; codex:work-b
/// is fresh at 17 % and resets in four.
fn seeded_rolling_5h(account_id: &str, seeded_at_ms: i64) -> Option<WindowSpec<'_>> {
    let (agent, provider, used_percent, reset_in_ms) = match account_id {
        "claude:work-a" => ("claude", LimitProvider::Anthropic, 42.5, 3 * HOUR_MS),
        "codex:work-b" => ("codex", LimitProvider::OpenAiChatgpt, 17.0, 4 * HOUR_MS),
        _ => return None,
    };
    Some(WindowSpec {
        account_id,
        agent,
        provider,
        kind: WindowKind::Rolling5h,
        status: WindowStatus::Ok,
        used_percent: Some(used_percent),
        reset_at_ms: Some(seeded_at_ms + reset_in_ms),
        observed_at_ms: seeded_at_ms - MINUTE_MS,
    })
}

/// A later reading of `account_id`'s 5-hour window, as the secret-bytes scan
/// writes one per SSE frame, in a fixture seeded at `seeded_at_ms`.
///
/// It must replace the window's latest row, or the stream has nothing to
/// announce. The merge key's first component is the window *instance*, the
/// 5-hour bucket of the reset time (`ah_account_limits::merge::instance`), so
/// a reading of the same window carries the same reset time as the seeded
/// one (a rolling window's reset does not move while it runs), not one
/// recomputed from its own observation time: a reset three hours after the
/// reading falls in an earlier bucket than codex:work-b's seeded four-hour
/// reset whenever the clock is one to two hours into a 5-hour bucket, and the
/// reading is then an older instance that never becomes the latest row.
fn scan_write_spec(
    account_id: &str,
    seeded_at_ms: i64,
    observed_at_ms: i64,
    used_percent: f64,
) -> WindowSpec<'_> {
    let (agent, provider) = if account_id.starts_with("codex") {
        ("codex", LimitProvider::OpenAiChatgpt)
    } else {
        ("claude", LimitProvider::Anthropic)
    };
    // An account seeded without a 5-hour window (claude:idle) gets one that
    // resets three hours after seeding, the same for every reading.
    let reset_at_ms = seeded_rolling_5h(account_id, seeded_at_ms)
        .and_then(|seeded| seeded.reset_at_ms)
        .unwrap_or(seeded_at_ms + 3 * HOUR_MS);
    WindowSpec {
        account_id,
        agent,
        provider,
        kind: WindowKind::Rolling5h,
        status: WindowStatus::Ok,
        used_percent: Some(used_percent),
        reset_at_ms: Some(reset_at_ms),
        observed_at_ms,
    }
}

/// The fixture windows, facts and collector state, as the proxy (and later
/// collectors) would write them. Times are relative to `now`.
async fn seed_store(db: &Database, now: i64) {
    // claude:work-a: a fresh 5-hour window at 42.5 %, and a weekly window
    // that is limited until tomorrow (held).
    record(db, seeded_rolling_5h("claude:work-a", now).expect("seeded")).await;
    record(
        db,
        WindowSpec {
            account_id: "claude:work-a",
            agent: "claude",
            provider: LimitProvider::Anthropic,
            kind: WindowKind::Weekly,
            status: WindowStatus::Limited,
            used_percent: Some(100.0),
            reset_at_ms: Some(now + DAY_MS),
            observed_at_ms: now - 2 * HOUR_MS,
        },
    )
    .await;
    // codex:work-b: fresh and available.
    record(db, seeded_rolling_5h("codex:work-b", now).expect("seeded")).await;
    // codex:quiet: last seen two hours ago with no reset time (stale).
    record(
        db,
        WindowSpec {
            account_id: "codex:quiet",
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Ok,
            used_percent: Some(5.0),
            reset_at_ms: None,
            observed_at_ms: now - 2 * HOUR_MS,
        },
    )
    .await;
    // codex:removed: removed from the registry. Its window, facts and
    // collector row stay in the store, which never deletes them, and the
    // dashboard does not list it.
    record(
        db,
        WindowSpec {
            account_id: REMOVED_ACCOUNT,
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Limited,
            used_percent: Some(100.0),
            reset_at_ms: Some(now + HOUR_MS),
            observed_at_ms: now - MINUTE_MS,
        },
    )
    .await;
    seed_removed_account_facts_and_collector(db, now).await;

    let store = AccountLimitStore::new(db.pool());
    store
        .upsert_credential_facts(
            DEFAULT_TENANT_ID,
            &CredentialFacts {
                account_id: "claude:work-a".into(),
                device_id: PROXY_DEVICE.into(),
                signed_in: SignedInState::SignedIn,
                credential_kind: Some(CredentialKindFact::RotatingToken),
                access_expires_at_ms: Some(now + 8 * HOUR_MS),
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some("max".into()),
                last_verified_at_ms: Some(now - HOUR_MS),
                last_verify_result: Some(VerifyResultFact::Success),
                refresh_urgency: Some(RefreshUrgencyFact::None),
                factors: vec![FactorFact {
                    kind: "totp".into(),
                    label: "al3-phone".into(),
                    enrolled_at: now - 30 * DAY_MS,
                }],
                observed_at_ms: now - MINUTE_MS,
                source: LimitSource::ProviderApi,
                observation_id: ObservationId::generate(now - MINUTE_MS),
            },
            now,
        )
        .await
        .expect("seed credential facts");
    store
        .upsert_collector_state(
            DEFAULT_TENANT_ID,
            &CollectorStateRow {
                account_id: "codex:work-b".into(),
                collector: "openai-chatgpt-usage".into(),
                next_due_at_ms: Some(now + 30 * MINUTE_MS),
                last_attempt_at_ms: Some(now - 30 * MINUTE_MS),
                last_success_at_ms: Some(now - 30 * MINUTE_MS),
                consecutive_failures: 0,
                backoff_until_ms: None,
                last_outcome: Some(CollectorOutcome::Ok),
                last_error_code: None,
                updated_at_ms: now,
                refused_requests: Vec::new(),
                last_variant: Some("v1".into()),
                exercise: Default::default(),
            },
        )
        .await
        .expect("seed collector state");
}

async fn start_server(api_key: Option<&str>) -> RunningServer {
    start_server_with(api_key, None).await
}

/// A server whose registry facts are derived on `facts_device` (AL6), when
/// given; `None` derives nothing, as the AL3 tests expect.
async fn start_server_with(api_key: Option<&str>, facts_device: Option<&str>) -> RunningServer {
    start_server_full(api_key, facts_device, None, None, None).await
}

/// A server like a device daemon's (AL11): its manual refresh runs on a real
/// refresh scheduler, with `refresh-enabled` off (the default settings), the
/// registry's accounts, and the production Anthropic usage collector pointed
/// at `provider_url`.
async fn start_server_with_refresh(provider_url: &str) -> RunningServer {
    start_server_full(
        None,
        None,
        Some(RefreshSetup {
            provider_url,
            fallbacks: Vec::new(),
            settings: AccountLimitsSettings::default(),
        }),
        None,
        None,
    )
    .await
}

/// The scheduler a device daemon would install (AL11): the production
/// Anthropic usage collector against `provider_url`, these fallbacks, and
/// these settings.
struct RefreshSetup<'a> {
    provider_url: &'a str,
    fallbacks: Vec<Arc<dyn ah_account_limits::AccountLimitCollector>>,
    settings: AccountLimitsSettings,
}

async fn start_server_full(
    api_key: Option<&str>,
    facts_device: Option<&str>,
    refresh: Option<RefreshSetup<'_>>,
    named_api_keys: Option<ah_rest_server::auth::NamedApiKeys>,
    jwt_secret: Option<&str>,
) -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let credentials = CredentialsConfig {
        storage_path: Some(temp.path().join("credentials")),
        ..CredentialsConfig::default()
    };
    seed_registry(&credentials).await;
    let accounts_file = credentials.accounts_file().expect("the registry path");
    let credentials_for_test = credentials.clone();

    let database_path = temp.path().join("daemon.sqlite");
    let manual_refresh = ManualRefresh::default();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: database_path.to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        credential_registry: Some(credentials.clone()),
        account_limits_device_id: facts_device.map(str::to_string),
        api_key: api_key.map(str::to_string),
        account_limits_manual_refresh: manual_refresh.clone(),
        named_api_keys,
        jwt_secret: jwt_secret.map(str::to_string),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let mut installed = None;
    if let Some(RefreshSetup {
        provider_url,
        fallbacks,
        settings,
    }) = refresh
    {
        // What the daemon runtime installs (`crate::daemon::account_limits_scheduler`
        // in ah-cli), over this server's own database.
        let disabled: Arc<dyn SettingsSource> = Arc::new(move || Ok(settings.clone()));
        let mut collectors: Vec<Arc<dyn ah_account_limits::AccountLimitCollector>> =
            vec![Arc::new(AnthropicOauthUsageCollector::with_base_url(
                provider_url,
            ))];
        collectors.extend(fallbacks);
        let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
            database: Arc::clone(&state.db),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: REFRESH_DEVICE.to_string(),
            settings: disabled,
            accounts: Arc::new(RegistryAccountSource::new(credentials)),
            sessions: Arc::new(DatabaseSessionActivity::new(
                Arc::clone(&state.db),
                DEFAULT_TENANT_ID,
            )),
            collectors,
            clock: Arc::new(SystemClock),
            jitter: Arc::new(FixedJitter(0.0)),
        });
        let scheduler = Arc::new(scheduler);
        manual_refresh.install(Arc::clone(&scheduler));
        installed = Some(scheduler);
    }

    // The "proxy process": its own database handle on the migrated file.
    let proxy_db = Database::open_sqlite_path(&database_path, &PoolConfig::default())
        .await
        .expect("open the proxy's connection");
    let seeded_at_ms = now_ms();
    seed_store(&proxy_db, seeded_at_ms).await;

    let agent_session_id = state
        .session_store
        .create_session(&sample_task_request())
        .await
        .expect("create session")
        .pop()
        .expect("session id");

    let server_db = Arc::clone(&state.db);
    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let healthz = format!("{base}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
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

    RunningServer {
        base,
        ui_auth,
        sdk_tokens,
        agent_session_id,
        proxy_db,
        server_db,
        seeded_at_ms,
        accounts_file,
        credentials: credentials_for_test,
        scheduler: installed,
        handle,
        _temp: temp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// `(status, body, problem type)` of a response.
async fn read(response: reqwest::Response) -> (StatusCode, String, Option<String>) {
    let status = response.status();
    let body = response.text().await.expect("body");
    let problem_type = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|json| json["type"].as_str().map(str::to_string));
    (status, body, problem_type)
}

async fn get_json(http: &reqwest::Client, url: &str, authorization: &str) -> Value {
    let (status, body, _) = read(
        http.get(url)
            .header(header::AUTHORIZATION, authorization)
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{url}: {body}");
    serde_json::from_str(&body).expect("JSON body")
}

fn account_ids(list: &Value) -> Vec<String> {
    list["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .map(|account| account["account_id"].as_str().expect("account_id").to_string())
        .collect()
}

fn find<'a>(list: &'a Value, account_id: &str) -> &'a Value {
    list["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|account| account["account_id"] == account_id)
        .unwrap_or_else(|| panic!("{account_id} is listed"))
}

fn window<'a>(account: &'a Value, kind: &str) -> &'a Value {
    account["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|window| window["window_kind"] == kind)
        .unwrap_or_else(|| panic!("{} has a {kind} window", account["account_id"]))
}

// ---------------------------------------------------------------------------
// SSE
// ---------------------------------------------------------------------------

/// One server-sent event block.
#[derive(Debug, Clone)]
struct Frame {
    /// The `event:` name, when the block has one.
    event: Option<String>,
    /// The `data:` lines joined with newlines.
    data: String,
    /// Whether the block is only a comment (the keep-alive).
    comment: bool,
    /// The block as received.
    raw: String,
}

type ByteStream = Pin<Box<dyn Stream<Item = reqwest::Result<Vec<u8>>> + Send>>;

/// Reads the `text/event-stream` format
/// (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>).
struct SseReader {
    stream: ByteStream,
    buffer: String,
}

impl SseReader {
    async fn open(http: &reqwest::Client, url: &str, authorization: &str) -> Self {
        let response = http
            .get(url)
            .header(header::AUTHORIZATION, authorization)
            .header(header::ACCEPT, "text/event-stream")
            .send()
            .await
            .expect("open the event stream");
        assert_eq!(response.status(), StatusCode::OK, "{url}");
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/event-stream")
        );
        Self {
            stream: Box::pin(
                response.bytes_stream().map(|chunk| chunk.map(|bytes| bytes.to_vec())),
            ),
            buffer: String::new(),
        }
    }

    /// The next block, or `None` when `within` passes first.
    async fn next(&mut self, within: Duration) -> Option<Frame> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let normalized = self.buffer.replace("\r\n", "\n");
            if let Some(end) = normalized.find("\n\n") {
                let raw = normalized[..end].to_string();
                self.buffer = normalized[end + 2..].to_string();
                return Some(parse_block(raw));
            }
            let chunk = tokio::time::timeout_at(deadline, self.stream.next()).await.ok()?;
            let bytes = chunk.expect("the stream stays open").expect("stream bytes");
            self.buffer.push_str(std::str::from_utf8(&bytes).expect("UTF-8 stream"));
        }
    }

    /// The next block that is an event (not a keep-alive comment).
    async fn next_event(&mut self, within: Duration) -> Option<Frame> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = self.next(left).await?;
            if !frame.comment {
                return Some(frame);
            }
        }
    }
}

fn parse_block(raw: String) -> Frame {
    let mut event = None;
    let mut data: Vec<&str> = Vec::new();
    let mut comment = true;
    for line in raw.lines() {
        if line.starts_with(':') {
            continue;
        }
        comment = false;
        if let Some(value) = line.strip_prefix("event:") {
            event = Some(value.trim_start().to_string());
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    Frame {
        event,
        data: data.join("\n"),
        comment,
        raw,
    }
}

fn frame_json(frame: &Frame) -> Value {
    serde_json::from_str(&frame.data).unwrap_or_else(|_| panic!("JSON data: {}", frame.raw))
}

fn assert_no_secret(label: &str, body: &str) {
    for marker in SECRET_MARKERS {
        assert!(
            !body.contains(marker),
            "{label}: a seeded credential marker reached the response"
        );
    }
    // The marker stems too, in case a field carried a fragment.
    assert!(
        !body.contains("AL3MARKER"),
        "{label}: a fragment of a seeded credential reached the response"
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The list and one account return the spec shape, availability included,
/// for registry accounts with and without windows and for an account only
/// the store knows. Filters, both sorts and `changed_since` select as
/// documented.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_list_and_account_over_rest() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "list_and_account");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    let now = list["now_ms"].as_i64().expect("now_ms");
    assert!(now >= server.seeded_at_ms, "now_ms is the server's clock");

    // The availability sort (spec § Availability): available now and fresh,
    // available now but stale, available at a known time, unknown (ties by
    // account id).
    assert_eq!(
        account_ids(&list),
        [
            "codex:work-b",
            "codex:quiet",
            "claude:work-a",
            "claude:idle",
            "gemini:api-key"
        ]
    );

    let work_a = find(&list, "claude:work-a");
    assert_eq!(work_a["agent"], "claude");
    assert_eq!(work_a["name"], "work-a");
    assert_eq!(work_a["limit_provider"], "anthropic");
    assert_eq!(work_a["plan_tier"], "max");
    assert_eq!(work_a["signed_in"], "signed_in");
    assert_eq!(work_a["no_limit_source"], false);
    let weekly_reset = server.seeded_at_ms + DAY_MS;
    assert_eq!(
        work_a["availability"],
        serde_json::json!({
            "state": "at",
            "available_at_ms": weekly_reset,
            "reason": null,
            "stale": false
        })
    );
    let five_hour = window(work_a, "rolling_5h");
    assert_eq!(five_hour["used_percent"], 42.5);
    assert_eq!(five_hour["status"], "ok");
    assert_eq!(five_hour["freshness"], "fresh");
    assert_eq!(five_hour["scope"], "");
    assert_eq!(five_hour["label"], "rolling_5h window");
    assert_eq!(five_hour["source"], "proxy_header");
    assert_eq!(five_hour["source_detail"], "anthropic-ratelimit-unified");
    assert_eq!(five_hour["device_id"], PROXY_DEVICE);
    assert_eq!(five_hour["reset_at_ms"], server.seeded_at_ms + 3 * HOUR_MS);
    assert_eq!(five_hour["observed_at_ms"], server.seeded_at_ms - MINUTE_MS);
    let weekly = window(work_a, "weekly");
    assert_eq!(weekly["status"], "limited");
    assert_eq!(weekly["freshness"], "held");
    // Every documented window field is present, and nothing else.
    let mut fields: Vec<&str> = five_hour
        .as_object()
        .expect("window object")
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "device_id",
            "freshness",
            "label",
            "limit_value",
            "observed_at_ms",
            "reset_at_ms",
            "scope",
            "source",
            "source_detail",
            "status",
            "unit",
            "used",
            "used_percent",
            "window_kind",
            "window_seconds"
        ]
    );
    let credentials = work_a["credentials"].as_array().expect("credentials");
    assert_eq!(credentials.len(), 1);
    assert_eq!(credentials[0]["device_id"], PROXY_DEVICE);
    assert_eq!(credentials[0]["credential_kind"], "rotating-token");
    assert_eq!(
        credentials[0]["access_expires_at_ms"],
        server.seeded_at_ms + 8 * HOUR_MS
    );
    assert_eq!(credentials[0]["refresh_expires_at_ms"], Value::Null);
    assert_eq!(credentials[0]["last_verify_result"], "success");
    assert_eq!(credentials[0]["factors"][0]["label"], "al3-phone");
    assert_eq!(work_a["collectors"], serde_json::json!([]));

    let work_b = find(&list, "codex:work-b");
    assert_eq!(work_b["limit_provider"], "openai-chatgpt");
    assert_eq!(work_b["availability"]["state"], "now");
    assert_eq!(work_b["availability"]["stale"], false);
    assert_eq!(work_b["signed_in"], "unknown");
    assert_eq!(
        work_b["collectors"],
        serde_json::json!([{
            "collector": "openai-chatgpt-usage",
            "last_outcome": "ok",
            "last_success_at_ms": server.seeded_at_ms - 30 * MINUTE_MS,
            "next_due_at_ms": server.seeded_at_ms + 30 * MINUTE_MS,
            "backoff_until_ms": null,
            "last_variant": "v1"
        }])
    );

    // Only the store knows this account; it is stale, still available.
    let quiet = find(&list, "codex:quiet");
    assert_eq!(quiet["agent"], "codex");
    assert_eq!(quiet["name"], "quiet");
    assert_eq!(window(quiet, "rolling_5h")["freshness"], "stale");
    assert_eq!(
        quiet["availability"],
        serde_json::json!({"state": "now", "available_at_ms": null, "reason": "stale", "stale": true})
    );

    // Registry accounts with no observation yet.
    let idle = find(&list, "claude:idle");
    assert_eq!(idle["windows"], serde_json::json!([]));
    assert_eq!(idle["credentials"], serde_json::json!([]));
    assert_eq!(idle["no_limit_source"], false);
    assert_eq!(idle["limit_provider"], "anthropic");
    assert_eq!(
        idle["availability"],
        serde_json::json!({"state": "unknown", "available_at_ms": null, "reason": "no_source", "stale": false})
    );
    let api_key = find(&list, "gemini:api-key");
    assert_eq!(api_key["limit_provider"], "google-api");
    assert_eq!(api_key["no_limit_source"], true);
    assert_eq!(api_key["windows"], serde_json::json!([]));

    // Filters and the provider sort.
    let anthropic = get_json(&http, &server.url("?provider=anthropic"), &auth).await;
    assert_eq!(account_ids(&anthropic), ["claude:work-a", "claude:idle"]);
    let codex = get_json(&http, &server.url("?agent=codex&sort=provider"), &auth).await;
    assert_eq!(account_ids(&codex), ["codex:quiet", "codex:work-b"]);
    let by_provider = get_json(&http, &server.url("?sort=provider"), &auth).await;
    // AL45: within a provider the weekly-depleted claude:work-a (its weekly
    // window held until tomorrow) comes first, and claude:idle, with no
    // weekly reading, last; the two Codex accounts have no weekly reading
    // and so tie, by id.
    assert_eq!(
        account_ids(&by_provider),
        [
            "claude:work-a",
            "claude:idle",
            "gemini:api-key",
            "codex:quiet",
            "codex:work-b"
        ]
    );
    let none_changed = get_json(
        &http,
        &server.url(&format!("?changed_since={}", now_ms() + MINUTE_MS)),
        &auth,
    )
    .await;
    assert_eq!(account_ids(&none_changed), Vec::<String>::new());
    let since_seed = get_json(
        &http,
        &server.url(&format!(
            "?changed_since={}",
            server.seeded_at_ms - MINUTE_MS
        )),
        &auth,
    )
    .await;
    assert_eq!(
        account_ids(&since_seed),
        ["codex:work-b", "codex:quiet", "claude:work-a"],
        "only accounts with stored rows written since"
    );
    let (status, _, _) = read(
        http.get(server.url("?sort=name"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unknown sort is refused"
    );

    // One account, percent-encoded, in the same shape.
    let one = get_json(&http, &server.url("/claude%3Awork-a"), &auth).await;
    assert_eq!(one["account_id"], "claude:work-a");
    assert_eq!(one["availability"], work_a["availability"]);
    assert_eq!(one["windows"], work_a["windows"]);
    assert_eq!(one["credentials"], work_a["credentials"]);
    let idle_one = get_json(&http, &server.url("/claude%3Aidle"), &auth).await;
    assert_eq!(idle_one["windows"], serde_json::json!([]));
    let (status, body, problem) = read(
        http.get(server.url("/claude%3Anobody"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(problem.is_some(), "a problem document: {body}");
}

/// An account removed from the registry leaves the dashboard although its
/// rows stay in the store, comes back with them when it is added again, and
/// a server that holds no registry still lists every account the store
/// knows (spec § REST API, "Which accounts are listed"; AL6's review left
/// this to AL7).
/// Milestone AL24 (spec § Collector health, "Variant recognition", rule 6):
/// `collectors[]` of the list and of the one-account route carry
/// `last_variant`, `null` for a collector that never parsed an answer, and
/// the TypeScript client's type declares the field.
/// The served windows of `account` as the pacing rule's inputs.
/// The plan-worth listing (AL-AREQ12) over REST: the seeded Claude account on
/// the bare tier `max` is priced as Claude Max, marked as an assumed tier,
/// with no served usage and no measurement, so its series with a prior (Opus,
/// and Sonnet from the Opus row) are in the prior state, `unrescaled`, and
/// Opus's `K` is the row's weekly median (775 USD). An account with no
/// recorded plan tier (`codex:work-b`) has no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_plan_worth_lists_the_priced_claude_plan_over_rest() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "plan_worth");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    let listing = get_json(&http, &server.url("/plan-worth"), &auth).await;
    log.record(format_args!("plan-worth: {listing:#}"));
    assert!(listing["now_ms"].as_i64().is_some(), "now_ms is served");
    let rows = listing["rows"].as_array().expect("rows");
    assert!(
        rows.iter().all(|row| row["account_id"] != "codex:work-b"),
        "an account with no plan tier has no row: {listing:#}"
    );
    let series: Vec<(&str, &str)> = rows
        .iter()
        .filter(|row| row["account_id"] == "claude:work-a")
        .map(|row| {
            (
                row["model_class"].as_str().unwrap_or_default(),
                row["mode"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        series,
        [("opus", "standard"), ("sonnet", "standard")],
        "{listing:#}"
    );
    let row = rows
        .iter()
        .find(|row| row["account_id"] == "claude:work-a" && row["model_class"] == "opus")
        .unwrap_or_else(|| panic!("claude:work-a has an opus row: {listing:#}"));
    assert_eq!(row["provider"], "anthropic");
    assert_eq!(row["unrescaled"], true, "a prior-state row is unrescaled");
    assert_eq!(row["prior_derived"], false);
    assert_eq!(row["plan"], "claude-max");
    assert_eq!(row["assumed_tier"], true, "a bare max is an assumed tier");
    assert_eq!(row["model_class"], "opus");
    assert_eq!(row["window"], "weekly");
    assert_eq!(row["state"], "prior");
    assert_eq!(row["plan_price_usd_month"], 100.0);
    let k = row["k_usd"].as_f64().expect("k_usd");
    assert!((k - 775.0).abs() < 1e-6, "the weekly median of Max: {k}");
    let worth = row["worth_month_usd"].as_f64().expect("worth");
    assert!((worth - 775.0 * 30.45 / 7.0).abs() < 1e-6, "{worth}");
    assert!(row["worth_per_dollar"].as_f64().is_some());
    let interval = row["k_interval_90_usd"].as_array().expect("interval");
    assert!(interval[0].as_f64().unwrap() < interval[1].as_f64().unwrap());
}

fn pacing_inputs(account: &Value) -> Vec<ah_account_limits::PacingWindow<'_>> {
    account["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .map(|window| ah_account_limits::PacingWindow {
            kind: WindowKind::parse(window["window_kind"].as_str().expect("kind")).expect("kind"),
            scope: window["scope"].as_str().expect("scope"),
            used_percent: window["used_percent"].as_f64(),
            status: WindowStatus::parse(window["status"].as_str().expect("status"))
                .expect("status"),
            reset_at_ms: window["reset_at_ms"].as_i64(),
            window_seconds: window["window_seconds"].as_i64(),
        })
        .collect()
}

/// Milestone AL28 (AL-WEBUI-SORT): every listed account carries its pacing,
/// the 5-hour underutilization score with its inputs and the nearest reset,
/// computed at the list's `now_ms` by the one rule over the windows as
/// served, and the registry account's creation time (the "account age"
/// order). One account of each class: paced, depleted (a held weekly
/// window), unknown (no reset time; no window at all).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_al28_the_list_carries_each_accounts_pacing_and_age() {
    let started_ms = now_ms();
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "al28_pacing_and_age");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());
    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    let now = list["now_ms"].as_i64().expect("now_ms");
    let seeded = server.seeded_at_ms;

    // codex:work-b: 17 % of a 5-hour window that resets 4 h after seeding,
    // so about one hour of it has elapsed: well over pace, finite.
    let work_b = find(&list, "codex:work-b");
    let pacing = &work_b["pacing"];
    assert_eq!(pacing["state"], "paced", "{work_b}");
    let elapsed = (now - (seeded + 4 * HOUR_MS - 5 * HOUR_MS)) as f64 / (5 * HOUR_MS) as f64;
    let expected_score = 0.17 / elapsed;
    let close = |value: &Value, expected: f64| {
        let value = value.as_f64().unwrap_or_else(|| panic!("a number: {value}"));
        assert!((value - expected).abs() < 1e-9, "{value} != {expected}");
    };
    close(&pacing["used_fraction"], 0.17);
    close(&pacing["expected_fraction"], elapsed);
    close(&pacing["score"], expected_score);
    assert!(pacing["depleted_window"].is_null());
    assert_eq!(pacing["nearest_reset_at_ms"], seeded + 4 * HOUR_MS);

    // claude:work-a: a light 5-hour window, but its weekly window is held at
    // its limit: depleted, no score (the +infinity of the order).
    let work_a = find(&list, "claude:work-a");
    assert_eq!(work_a["pacing"]["state"], "depleted", "{work_a}");
    assert!(work_a["pacing"]["score"].is_null());
    assert_eq!(work_a["pacing"]["depleted_window"], "weekly");
    close(&work_a["pacing"]["used_fraction"], 0.425);
    assert_eq!(
        work_a["pacing"]["nearest_reset_at_ms"],
        seeded + 3 * HOUR_MS,
        "the 5-hour reset comes before the weekly one"
    );

    // codex:quiet has a share but no reset time; claude:idle no window.
    for unknown in ["codex:quiet", "claude:idle", "gemini:api-key"] {
        let account = find(&list, unknown);
        assert_eq!(account["pacing"]["state"], "unknown", "{account}");
        assert!(account["pacing"]["score"].is_null());
    }
    close(&find(&list, "codex:quiet")["pacing"]["used_fraction"], 0.05);

    // The served value is the crate's rule over the served windows at the
    // list's clock, for every account.
    for account in list["accounts"].as_array().expect("accounts") {
        let read = ah_account_limits::pacing(&pacing_inputs(account), now);
        assert_eq!(account["pacing"]["state"], read.state.as_str(), "{account}");
        assert_eq!(account["pacing"]["score"].as_f64(), read.score, "{account}");
        assert_eq!(
            account["pacing"]["nearest_reset_at_ms"].as_i64(),
            read.nearest_reset_at_ms,
            "{account}"
        );
        // The registry's creation time, written when the fixture registry was.
        let created = account["created_at_ms"].as_i64().expect("created_at_ms");
        assert!(
            (started_ms - 1_000..=now).contains(&created),
            "{created} within the test: {account}"
        );
    }

    // The single-account route carries the same.
    let one = get_json(&http, &server.url("/codex%3Awork-b"), &auth).await;
    assert_eq!(one["pacing"]["state"], "paced", "{one}");
    assert!(one["created_at_ms"].is_i64());
}

/// Milestone AL44: each account carries the ETA to its 5-hour and weekly
/// limits beside its pacing, computed by `ah_account_limits::limit_etas`
/// over the windows as served at the list's `now_ms`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_al44_the_list_carries_each_accounts_limit_eta() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "al44_limit_eta");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());
    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    let now = list["now_ms"].as_i64().expect("now_ms");
    let seeded = server.seeded_at_ms;

    // claude:work-a: 42.5 % two hours into a 5-hour window that resets three
    // hours after seeding runs out before it resets; its weekly window is
    // held at its limit, limited until its reset.
    let work_a = find(&list, "claude:work-a");
    let eta = &work_a["limit_eta"];
    assert_eq!(eta["rolling_5h"]["state"], "exhausts_at", "{work_a}");
    let start = seeded + 3 * HOUR_MS - 5 * HOUR_MS;
    let projected = start + ((now - start) as f64 / 0.425).round() as i64;
    assert_eq!(eta["rolling_5h"]["at_ms"], projected, "{work_a}");
    assert_eq!(eta["weekly"]["state"], "limited", "{work_a}");
    assert!(eta["weekly"]["at_ms"].is_i64(), "{work_a}");

    // codex:quiet has a share but no reset time: unknown; claude:idle has no
    // window, so neither ETA is served.
    assert_eq!(
        find(&list, "codex:quiet")["limit_eta"]["rolling_5h"]["state"],
        "unknown"
    );
    let idle = &find(&list, "claude:idle")["limit_eta"];
    assert!(
        idle.get("rolling_5h").is_none() && idle.get("weekly").is_none(),
        "{idle}"
    );

    // The served value is the crate's rule over the served windows, for
    // every account.
    for account in list["accounts"].as_array().expect("accounts") {
        let read = ah_account_limits::limit_etas(&pacing_inputs(account), now);
        for (key, eta) in [("rolling_5h", read.rolling_5h), ("weekly", read.weekly)] {
            let served = &account["limit_eta"][key];
            match eta {
                None => assert!(served.is_null(), "{key}: {account}"),
                Some(eta) => {
                    assert_eq!(served["state"], eta.state.as_str(), "{key}: {account}");
                    assert_eq!(served["at_ms"].as_i64(), eta.at_ms, "{key}: {account}");
                }
            }
        }
    }

    // The single-account route carries the same.
    let one = get_json(&http, &server.url("/claude%3Awork-a"), &auth).await;
    assert_eq!(one["limit_eta"]["weekly"]["state"], "limited", "{one}");
}

/// One observation of `account_id`'s account-wide 5-hour window from `device`,
/// `minutes_ago` minutes before `base_ms`, as another device's collector would
/// have stored it (the second database connection).
async fn record_from(
    db: &Database,
    device: &str,
    account_id: &str,
    used_percent: f64,
    reset_at_ms: i64,
    base_ms: i64,
    minutes_ago: i64,
) {
    let observed_at_ms = base_ms - minutes_ago * MINUTE_MS;
    let mut observation = window_observation(&WindowSpec {
        account_id,
        agent: account_id.split(':').next().expect("agent"),
        provider: LimitProvider::Anthropic,
        kind: WindowKind::Rolling5h,
        status: WindowStatus::Ok,
        used_percent: Some(used_percent),
        reset_at_ms: Some(reset_at_ms),
        observed_at_ms,
    });
    observation.values.device_id = device.to_string();
    AccountLimitStore::new(db.pool())
        .record_observation(DEFAULT_TENANT_ID, &observation, None, now_ms())
        .await
        .expect("record an observation of the fleet");
}

/// AL-AREQ13: every account carries the runway its fleet's burn of the last 30
/// minutes gives, read from every device's merged observations, computed by
/// the server. The figures are worked out by hand from the observations the
/// test writes (not by the rule under test):
///
/// - `claude:idle`: the 5-hour window at 20 % twenty minutes ago (one device),
///   30 % ten minutes ago (another device) and 40 % now (the first again):
///   10 points per 10 minutes on any pair, so the fleet's rate is 1 point a
///   minute (60 an hour) whatever the weights, and the 60 points left take 60
///   minutes: it exhausts one hour after the response's `now_ms`.
/// - `gemini:api-key`: 50 % and 60 % (25 and 15 minutes ago), then the window
///   reset (2 % five minutes ago, 4 % now): only the new window counts, 2
///   points in 5 minutes, 24 an hour; 96 points left take 240 minutes, and
///   the window resets in 300.
/// - `codex:work-b` holds one observation: its rate is not known.
/// - `claude:work-a`'s weekly window is held at its limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_al_areq13_the_list_carries_the_fleets_runway() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "al_areq13_runway");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());
    let base = now_ms();
    let other_device = "dev-areq13-second-device";
    for (device, used, minutes_ago) in [
        (PROXY_DEVICE, 20.0, 20),
        (other_device, 30.0, 10),
        (PROXY_DEVICE, 40.0, 0),
    ] {
        record_from(
            &server.proxy_db,
            device,
            "claude:idle",
            used,
            base + 3 * HOUR_MS,
            base,
            minutes_ago,
        )
        .await;
    }
    for (used, minutes_ago) in [(50.0, 25), (60.0, 15), (2.0, 5), (4.0, 0)] {
        record_from(
            &server.proxy_db,
            PROXY_DEVICE,
            "gemini:api-key",
            used,
            base + 5 * HOUR_MS,
            base,
            minutes_ago,
        )
        .await;
    }

    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    let now = list["now_ms"].as_i64().expect("now_ms");

    let idle = &find(&list, "claude:idle")["runway"];
    assert_eq!(idle["rolling_5h"]["state"], "exhausts_at", "{idle}");
    assert_eq!(idle["rolling_5h"]["at_ms"], now + 60 * MINUTE_MS, "{idle}");
    let rate = idle["rolling_5h"]["rate_pct_per_hour"].as_f64().expect("a rate");
    assert!((rate - 60.0).abs() < 1e-6, "{idle}");
    assert_eq!(idle["binding"], "rolling_5h", "{idle}");
    assert!(idle.get("weekly").is_none(), "no weekly window: {idle}");

    let reset = &find(&list, "gemini:api-key")["runway"];
    assert_eq!(reset["rolling_5h"]["state"], "exhausts_at", "{reset}");
    assert_eq!(
        reset["rolling_5h"]["at_ms"],
        now + 240 * MINUTE_MS,
        "{reset}"
    );
    let rate = reset["rolling_5h"]["rate_pct_per_hour"].as_f64().expect("a rate");
    assert!((rate - 24.0).abs() < 1e-6, "{reset}");

    // One observation is no rate.
    let unknown = &find(&list, "codex:work-b")["runway"]["rolling_5h"];
    assert_eq!(unknown["state"], "unknown", "{unknown}");
    assert!(unknown["rate_pct_per_hour"].is_null(), "{unknown}");
    assert!(unknown["at_ms"].is_null(), "{unknown}");
    assert!(find(&list, "codex:work-b")["runway"]["binding"].is_null());

    // A window held at its limit is limited until its reset, whatever the rate.
    let work_a = &find(&list, "claude:work-a");
    assert_eq!(work_a["runway"]["weekly"]["state"], "limited", "{work_a}");
    assert_eq!(
        work_a["runway"]["weekly"]["at_ms"], work_a["limit_eta"]["weekly"]["at_ms"],
        "{work_a}"
    );

    // The single-account route serves the same figures.
    let one = get_json(&http, &server.url("/claude%3Aidle"), &auth).await;
    assert_eq!(one["runway"]["rolling_5h"]["state"], "exhausts_at", "{one}");
    assert_eq!(one["runway"]["binding"], "rolling_5h", "{one}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_rest_lists_last_variant() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "rest_lists_last_variant");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());
    // A second collector of the same account: drifted on an unknown variant.
    AccountLimitStore::for_database(&server.proxy_db)
        .upsert_collector_state(
            DEFAULT_TENANT_ID,
            &CollectorStateRow {
                account_id: "codex:work-b".into(),
                collector: "browser_page".into(),
                next_due_at_ms: None,
                last_attempt_at_ms: Some(server.seeded_at_ms),
                last_success_at_ms: None,
                consecutive_failures: 1,
                backoff_until_ms: None,
                last_outcome: Some(CollectorOutcome::Drift),
                last_error_code: Some("drift".into()),
                updated_at_ms: server.seeded_at_ms,
                refused_requests: Vec::new(),
                last_variant: Some("unknown".into()),
                exercise: Default::default(),
            },
        )
        .await
        .expect("seed the drifted collector");
    let variants = |account: &Value| -> Vec<(String, Value)> {
        let mut rows: Vec<(String, Value)> = account["collectors"]
            .as_array()
            .expect("collectors")
            .iter()
            .map(|collector| {
                assert!(
                    collector.as_object().is_some_and(|row| row.contains_key("last_variant")),
                    "every collector row names its variant: {collector}"
                );
                (
                    collector["collector"].as_str().expect("collector").to_string(),
                    collector["last_variant"].clone(),
                )
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    };
    let expected = vec![
        ("browser_page".to_string(), Value::from("unknown")),
        ("openai-chatgpt-usage".to_string(), Value::from("v1")),
    ];

    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    assert_eq!(variants(find(&list, "codex:work-b")), expected);
    let account = get_json(&http, &server.url("/codex%3Awork-b"), &auth).await;
    log.record(format_args!("account: {account:#}"));
    assert_eq!(variants(&account), expected);

    // The removed account's collector never parsed an answer: `null`.
    let removed = AccountLimitStore::for_database(&server.proxy_db)
        .collector_states(DEFAULT_TENANT_ID)
        .await
        .expect("collector states")
        .into_iter()
        .find(|row| row.account_id == REMOVED_ACCOUNT)
        .expect("the removed account's row");
    assert_eq!(removed.last_variant, None);

    // The TypeScript client's `AccountLimitCollector` declares the field.
    let types = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../js-libs/rest-client/src/types.ts"),
    )
    .expect("read the TypeScript client's types");
    let start = types
        .find("export interface AccountLimitCollector {")
        .expect("the TypeScript AccountLimitCollector type");
    let body = &types[start..start + types[start..].find("\n}").expect("the type's end")];
    assert!(
        body.contains("last_variant?: string | null;"),
        "the TypeScript type has last_variant: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_removed_from_the_registry_leaves_the_dashboard() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "removed_account");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    // The fixture's store-only account: its window, facts and collector row
    // are stored, and none of them is listed, filtered or fetchable.
    let store = AccountLimitStore::new(server.proxy_db.pool());
    let stored_windows = store.latest_windows(DEFAULT_TENANT_ID, None).await.expect("windows");
    assert!(
        stored_windows.iter().any(|row| row.values.account_id == REMOVED_ACCOUNT),
        "vacuity guard: the removed account has a stored window"
    );
    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    assert!(!account_ids(&list).contains(&REMOVED_ACCOUNT.to_string()));
    assert!(
        !list.to_string().contains(REMOVED_ACCOUNT),
        "no window, fact or collector of the removed account is served"
    );
    let codex = get_json(&http, &server.url("?agent=codex"), &auth).await;
    assert_eq!(account_ids(&codex), ["codex:work-b", "codex:quiet"]);
    let (status, body, _) = read(
        http.get(server.url("/codex%3Aremoved"))
            .header(header::AUTHORIZATION, &auth)
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Remove a listed account from the registry: it leaves the list, and its
    // rows stay in the store.
    let mut registry = ah_credentials::storage::load_registry(&server.credentials)
        .await
        .expect("load the registry");
    let work_b = registry
        .accounts
        .iter()
        .position(|account| account.name == "work-b")
        .map(|index| registry.accounts.remove(index))
        .expect("work-b is in the fixture registry");
    ah_credentials::storage::save_registry(&server.credentials, &registry)
        .await
        .expect("remove work-b");
    let without = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("without work-b: {without:#}"));
    assert!(!account_ids(&without).contains(&"codex:work-b".to_string()));
    assert_eq!(
        account_ids(&without).len(),
        account_ids(&list).len() - 1,
        "only work-b left"
    );
    let windows = store.latest_windows(DEFAULT_TENANT_ID, None).await.expect("windows");
    assert!(
        windows.iter().any(|row| row.values.account_id == "codex:work-b"),
        "the store keeps a removed account's rows"
    );

    // Added back, it is listed again with its stored window.
    registry.add_account(work_b);
    ah_credentials::storage::save_registry(&server.credentials, &registry)
        .await
        .expect("add work-b back");
    let again = get_json(&http, &server.url("/codex%3Awork-b"), &auth).await;
    assert_eq!(window(&again, "rolling_5h")["used_percent"], 17.0);

    // A reader that holds no registry (a server, or the CLI's offline reading
    // without one) lists every account the store has rows for.
    let unregistered = ah_rest_server::handlers::account_limits::read_account_limits_list(
        server.proxy_db.pool(),
        None,
        DEFAULT_TENANT_ID,
        &ah_rest_api_contract::AccountLimitsQuery::default(),
        now_ms(),
    )
    .await
    .expect("read without a registry");
    let ids: Vec<&str> = unregistered
        .accounts
        .iter()
        .map(|account| account.account_id.as_str())
        .collect();
    log.record(format_args!("without a registry: {ids:?}"));
    assert!(ids.contains(&REMOVED_ACCOUNT), "{ids:?}");
    assert!(ids.contains(&"codex:work-b"), "{ids:?}");
}

/// Every stream of an organization shares one read of the store per change
/// (`SharedStoreReads`): before, each open stream re-read the whole store on
/// every change notice, so a write cost as many reads as there were streams
/// (a daemon holds one per foreground wrapper). Here several streams see one
/// write, and the store is read at most once per notice that write sent,
/// never once per stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_streams_share_one_store_read_per_change() {
    use ah_rest_server::handlers::account_limits::SharedStoreReads;
    const STREAMS: usize = 6;
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "sse_shared_read");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());
    let mut streams = Vec::new();
    for _ in 0..STREAMS {
        let mut events = SseReader::open(&http, &server.url("/events"), &auth).await;
        let snapshot = events.next_event(Duration::from_secs(5)).await.expect("the snapshot");
        assert_eq!(snapshot.event.as_deref(), Some("snapshot"));
        streams.push(events);
    }
    let reads = SharedStoreReads::of(&server.server_db);
    let changes = server.server_db.account_limit_changes();
    let (reads_before, notices_before) = (reads.store_reads(), changes.generation());

    let observed = now_ms();
    record(
        &server.server_db,
        WindowSpec {
            account_id: "codex:work-b",
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Warning,
            used_percent: Some(61.0),
            reset_at_ms: Some(observed + 4 * HOUR_MS),
            observed_at_ms: observed,
        },
    )
    .await;
    for (index, events) in streams.iter_mut().enumerate() {
        let update = events
            .next_event(Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("stream {index}: window_updated"));
        assert_eq!(
            update.event.as_deref(),
            Some("window_updated"),
            "{}",
            update.raw
        );
        assert_eq!(frame_json(&update)["window"]["used_percent"], 61.0);
    }

    let store_reads = reads.store_reads() - reads_before;
    let notices = changes.generation() - notices_before;
    log.record(format_args!(
        "streams={STREAMS} notices={notices} store_reads={store_reads}"
    ));
    assert!(store_reads >= 1, "the change was read");
    assert!(
        store_reads <= notices,
        "at most one read per notice: {store_reads} reads for {notices} notices"
    );
    assert!(
        (store_reads as usize) < STREAMS,
        "the streams share their reads: {store_reads} reads for {STREAMS} streams"
    );
}

/// The first SSE frame is the snapshot. A window the daemon records (what the
/// proxy's ingest does since RA-M1b: the daemon commits and announces it)
/// arrives as `window_updated` within 3 s, and changed credential facts as
/// `credentials_updated`. An
/// idle stream gets the keep-alive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_sse_sees_writes_from_another_process() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "sse_cross_process");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());
    let mut events = SseReader::open(&http, &server.url("/events"), &auth).await;

    let snapshot = events.next_event(Duration::from_secs(5)).await.expect("the snapshot");
    log.record(format_args!("snapshot: {}", snapshot.raw));
    assert_eq!(snapshot.event.as_deref(), Some("snapshot"));
    let snapshot = frame_json(&snapshot);
    assert_eq!(account_ids(&snapshot).len(), 5);
    assert_eq!(
        window(find(&snapshot, "codex:work-b"), "rolling_5h")["used_percent"],
        17.0
    );

    // A reading of an account removed from the registry sends nothing: had
    // it, its `window_updated` would arrive before work-b's (an earlier
    // write, and an earlier account id).
    let observed = now_ms();
    record(
        &server.server_db,
        WindowSpec {
            account_id: REMOVED_ACCOUNT,
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Weekly,
            status: WindowStatus::Ok,
            used_percent: Some(12.0),
            reset_at_ms: Some(observed + DAY_MS),
            observed_at_ms: observed,
        },
    )
    .await;

    // The proxy records a new reading of codex:work-b.
    record(
        &server.server_db,
        WindowSpec {
            account_id: "codex:work-b",
            agent: "codex",
            provider: LimitProvider::OpenAiChatgpt,
            kind: WindowKind::Rolling5h,
            status: WindowStatus::Warning,
            used_percent: Some(83.0),
            reset_at_ms: Some(observed + 4 * HOUR_MS),
            observed_at_ms: observed,
        },
    )
    .await;
    let written = tokio::time::Instant::now();
    let update = events
        .next_event(Duration::from_secs(3))
        .await
        .expect("window_updated within 3 s of the other process's write");
    log.record(format_args!("update: {}", update.raw));
    assert!(written.elapsed() <= Duration::from_secs(3));
    assert_eq!(
        update.event.as_deref(),
        Some("window_updated"),
        "{}",
        update.raw
    );
    let update = frame_json(&update);
    assert_eq!(update["account_id"], "codex:work-b");
    assert_eq!(update["window"]["window_kind"], "rolling_5h");
    assert_eq!(update["window"]["used_percent"], 83.0);
    assert_eq!(update["window"]["status"], "warning");
    assert_eq!(update["window"]["observed_at_ms"], observed);
    assert_eq!(update["availability"]["state"], "now");

    // A brand-new account's first window.
    record(
        &server.server_db,
        WindowSpec {
            account_id: "claude:idle",
            agent: "claude",
            provider: LimitProvider::Anthropic,
            kind: WindowKind::Weekly,
            status: WindowStatus::Ok,
            used_percent: Some(3.0),
            reset_at_ms: Some(observed + 6 * DAY_MS),
            observed_at_ms: observed,
        },
    )
    .await;
    let update = frame_json(
        &events
            .next_event(Duration::from_secs(3))
            .await
            .expect("window_updated for a new window"),
    );
    assert_eq!(update["account_id"], "claude:idle");
    assert_eq!(update["window"]["window_kind"], "weekly");
    assert_eq!(update["availability"]["state"], "now");

    // Credential facts the daemon records.
    AccountLimitStore::for_database(&server.server_db)
        .upsert_credential_facts(
            DEFAULT_TENANT_ID,
            &CredentialFacts {
                account_id: "codex:work-b".into(),
                device_id: PROXY_DEVICE.into(),
                signed_in: SignedInState::SignedOut,
                credential_kind: None,
                access_expires_at_ms: None,
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some("plus".into()),
                last_verified_at_ms: None,
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: observed,
                source: LimitSource::ProviderApi,
                observation_id: ObservationId::generate(observed),
            },
            now_ms(),
        )
        .await
        .expect("facts from the proxy connection");
    let frame = events
        .next_event(Duration::from_secs(3))
        .await
        .expect("credentials_updated within 3 s");
    assert_eq!(
        frame.event.as_deref(),
        Some("credentials_updated"),
        "{}",
        frame.raw
    );
    let update = frame_json(&frame);
    assert_eq!(update["account_id"], "codex:work-b");
    assert_eq!(update["signed_in"], "signed_out");
    assert_eq!(update["plan_tier"], "plus");
    assert_eq!(
        update["availability"]["reason"], "signed_out",
        "a signed-out account's availability is unknown"
    );
    assert_eq!(update["credentials"][0]["device_id"], PROXY_DEVICE);

    // Idle: nothing changes, so the next block is the 15 s keep-alive.
    let idle = events
        .next(Duration::from_secs(18))
        .await
        .expect("a keep-alive on an idle stream");
    assert!(
        idle.comment,
        "only a comment arrives while idle: {}",
        idle.raw
    );
    assert_eq!(idle.raw.trim(), ": keep-alive");
}

/// No credential gives `401 data-auth-required`; a session token without
/// the `account-limits` grant gives `403`. The GUI token, the WebUI cookie,
/// a granted session token and a validated API key succeed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_endpoints_refuse_tenant_zero_and_session_tokens_without_grant() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "refusals");
    let http = client();
    // The history route (AL18) is a read like the others.
    let routes = [
        "",
        "/claude%3Awork-a",
        "/events",
        "/claude%3Awork-a/history?window_kind=weekly",
    ];

    for route in routes {
        let (status, body, problem) =
            read(http.get(server.url(route)).send().await.expect("request")).await;
        log.record(format_args!("unauthenticated {route}: {status} {body}"));
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{route}: {body}");
        assert_eq!(
            problem.as_deref(),
            Some("https://docs.example.com/errors/data-auth-required"),
            "{route}"
        );
        assert!(!body.contains("work-a\""), "{route}: no data in a refusal");
    }
    // A REST credential proves nothing on a daemon without REST
    // authentication.
    let (status, _, _) = read(
        http.get(server.url(""))
            .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "unverifiable API key");

    let session = |sources: &[&str]| format!("AhSessionToken {}", server.session_token(sources));
    for (label, sources) in [
        ("no grant", &[][..]),
        (
            "history grants only",
            &[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE][..],
        ),
    ] {
        for route in routes {
            let (status, body, problem) = read(
                http.get(server.url(route))
                    .header(header::AUTHORIZATION, session(sources))
                    .send()
                    .await
                    .expect("request"),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{label} {route}: {body}");
            assert_eq!(
                problem.as_deref(),
                Some("https://docs.example.com/errors/data-source-not-granted"),
                "{label} {route}"
            );
        }
    }

    let granted = session(&[ACCOUNT_LIMITS_SOURCE]);
    let gui = format!("AhUiToken {}", server.gui_token());
    for authorization in [&granted, &gui] {
        let list = get_json(&http, &server.url(""), authorization).await;
        assert_eq!(account_ids(&list).len(), 5);
        let one = get_json(&http, &server.url("/claude%3Awork-a"), authorization).await;
        assert_eq!(one["account_id"], "claude:work-a");
        let mut events = SseReader::open(&http, &server.url("/events"), authorization).await;
        let first = events.next_event(Duration::from_secs(5)).await.expect("snapshot");
        assert_eq!(first.event.as_deref(), Some("snapshot"));
    }

    // The WebUI's session cookie, on GET.
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("login code");
    let cookie_secret = server
        .ui_auth
        .exchange_login_code(&code)
        .await
        .expect("exchange")
        .expect("a WebUI session")
        .0;
    let cookie = format!("ah_ui_session={cookie_secret}");
    for route in ["", "/claude%3Awork-a"] {
        let (status, body, _) = read(
            http.get(server.url(route))
                .header(header::COOKIE, &cookie)
                .header("sec-fetch-site", "same-origin")
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cookie {route}: {body}");
    }
    let (status, _, _) = read(
        http.get(server.url(""))
            .header(header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-site")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the cookie from another loopback origin"
    );

    // A daemon with REST authentication: its API key is a data credential.
    let authenticated = start_server(Some(API_KEY)).await;
    let list = get_json(&http, &authenticated.url(""), &format!("ApiKey {API_KEY}")).await;
    assert_eq!(account_ids(&list).len(), 5);
    let (status, _, _) = read(
        http.get(authenticated.url(""))
            .header(header::AUTHORIZATION, "ApiKey al3-not-the-key")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a wrong API key");
    let (status, _, problem) =
        read(http.get(authenticated.url("")).send().await.expect("request")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential");
    assert_eq!(
        problem.as_deref(),
        Some("https://docs.example.com/errors/data-auth-required")
    );
}

/// The secret-bytes scan below relies on every write it makes becoming its
/// window's latest row, so that each one produces a `window_updated` frame.
/// That has to hold whatever the time of day: the merge key's window
/// instance is a 5-hour bucket of the reset time, so this walks the fixture's
/// seeding time across a whole bucket, minute by minute, and checks each
/// account's first reading replaces the seeded row and each later reading
/// (one write per frame, a few milliseconds apart) replaces the one before.
#[test]
fn secret_scan_writes_replace_the_latest_row_at_any_time_of_day() {
    const BUCKET_MS: i64 = 5 * HOUR_MS;
    // An invented instant, moved to the start of its 5-hour bucket.
    let bucket_start = 1_800_000_000_000_i64 - 1_800_000_000_000_i64.rem_euclid(BUCKET_MS);
    for offset_minutes in 0..(BUCKET_MS / MINUTE_MS) {
        let seeded_at = bucket_start + offset_minutes * MINUTE_MS;
        for account_id in ["claude:work-a", "codex:work-b", "claude:idle"] {
            let mut latest = seeded_rolling_5h(account_id, seeded_at)
                .map(|seeded| window_observation(&seeded).values);
            // The scan starts writing a few seconds after seeding.
            for reading in 0..20_i64 {
                let observed = seeded_at + 3_000 + reading;
                let incoming =
                    window_observation(&scan_write_spec(account_id, seeded_at, observed, 1.0))
                        .values;
                if let Some(current) = &latest {
                    assert!(
                        ah_account_limits::merge::replaces(current, &incoming),
                        "{account_id}: reading {reading} of a fixture seeded \
                         {offset_minutes} min into a 5-hour bucket is not the latest row"
                    );
                }
                latest = Some(incoming);
            }
        }
    }
}

/// With registry credentials seeded with marker secrets, every route's body
/// and the first 50 SSE frames are scanned: no marker appears, while the
/// seeded account names and window values do (so the scan is not vacuous).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_responses_contain_no_secret_bytes() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "no_secret_bytes");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    let mut scanned = String::new();
    for route in [
        "",
        "?sort=provider",
        "?provider=anthropic",
        "/claude%3Awork-a",
        "/codex%3Awork-b",
        "/gemini%3Aapi-key",
        "/claude%3Aidle",
        "/codex%3Aquiet",
    ] {
        let (status, body, _) = read(
            http.get(server.url(route))
                .header(header::AUTHORIZATION, &auth)
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{route}");
        assert_no_secret(route, &body);
        scanned.push_str(&body);
    }

    let mut events = SseReader::open(&http, &server.url("/events"), &auth).await;
    let mut frames = vec![events.next_event(Duration::from_secs(5)).await.expect("snapshot")];
    // Then one window update per write, until 50 frames. Most writes are this
    // process's (announced at once); every fifth goes through `record`, the
    // daemon's own notifying store, as the proxy's ingest does since RA-M1b.
    let accounts = ["claude:work-a", "codex:work-b", "claude:idle"];
    let mut used = 1.0_f64;
    let mut last_observed = server.seeded_at_ms;
    while frames.len() < 50 {
        let account_id = accounts[frames.len() % accounts.len()];
        // Strictly later than every earlier reading, so a reading never ties
        // an earlier one of its window on observation time, where the merge
        // would fall back to the random observation ids.
        let observed = now_ms().max(last_observed + 1);
        last_observed = observed;
        let spec = scan_write_spec(account_id, server.seeded_at_ms, observed, used);
        used += 1.0;
        if frames.len() % 5 == 0 {
            record(&server.server_db, spec).await;
        } else {
            AccountLimitStore::for_database(&server.server_db)
                .record_observation(
                    DEFAULT_TENANT_ID,
                    &window_observation(&spec),
                    None,
                    now_ms(),
                )
                .await
                .expect("record in the server's process");
        }
        let Some(frame) = events.next_event(Duration::from_secs(3)).await else {
            panic!("no SSE frame within 3 s after write {}", frames.len());
        };
        frames.push(frame);
    }
    for (index, frame) in frames.iter().enumerate() {
        log.record(format_args!("frame {index}: {}", frame.raw));
        assert_no_secret(&format!("SSE frame {index}"), &frame.raw);
        scanned.push_str(&frame.raw);
    }
    assert_eq!(frames[0].event.as_deref(), Some("snapshot"));
    assert!(
        frames[1..].iter().all(|frame| frame.event.as_deref() == Some("window_updated")),
        "every later frame is a window update"
    );

    // Vacuity guard: the scanned text is the dashboard's data.
    for expected in [
        "claude:work-a",
        "codex:work-b",
        "gemini:api-key",
        "claude:idle",
        "codex:quiet",
        "\"used_percent\":42.5",
        "\"used_percent\":17.0",
        "\"plan_tier\":\"max\"",
        "\"used_percent\":5.0",
    ] {
        assert!(
            scanned.contains(expected),
            "the scanned bodies contain {expected}"
        );
    }

    // An unreadable registry is 503 with a fixed message on every route. A
    // TOML diagnostic quotes the offending line, and `accounts.toml` can
    // hold a secret, so the line with the marker must not be echoed.
    drop(events);
    tokio::fs::write(
        &server.accounts_file,
        format!(
            "[[accounts]]\nname = \"broken\"\ntoken = \"{}\n",
            SECRET_MARKERS[0]
        ),
    )
    .await
    .expect("corrupt the registry");
    for route in ["", "/claude%3Awork-a", "/events"] {
        let (status, body, _) = read(
            http.get(server.url(route))
                .header(header::AUTHORIZATION, &auth)
                .send()
                .await
                .expect("request"),
        )
        .await;
        log.record(format_args!("unreadable registry {route}: {status} {body}"));
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{route}: {body}");
        assert!(
            body.contains("could not be loaded"),
            "{route}: the fixed message: {body}"
        );
        assert_no_secret(&format!("unreadable registry {route}"), &body);
    }
}

/// The WebUI e2e's control routes (`ah_rest_server::mock_account_limits`,
/// AL5) write account limits rows and **mint a WebUI login code** over plain
/// HTTP. They are mounted only when the application state carries the mock
/// control state, which only `MockServerDependencies` (the `mock_server`
/// binary) sets; `DefaultServerDependencies`, which the daemon and every real
/// server use, leaves it unset. This proves the real server does not answer
/// them, whoever asks, and that its rows survive a "reset". The seed carries
/// a refresh script (AL11b), which on the mock server writes a credential and
/// installs a refresh scheduler: on the real server the stored credential is
/// unchanged after the seed and the reset, and no scheduler answers its
/// refresh routes. The second half is the control: the same requests against
/// the mock server succeed (the script stores its credential and the reset
/// removes it), so the 404s are not an artefact of a misspelled path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_mock_account_limits_routes_are_absent_from_the_real_server() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "mock_routes_absent");
    let http = client();
    let gui = format!("AhUiToken {}", server.gui_token());
    let before = get_json(&http, &server.url(""), &gui).await;
    // The seed carries a refresh script (AL11b): on the mock server it writes
    // a credential into the registry and installs a refresh scheduler, so on
    // a real server it must reach neither.
    let seed = serde_json::json!({
        "windows": [],
        "credentials": [],
        "registry": [{ "agent": "claude", "name": "work-a" }],
        "refresh": {
            "answers": { "claude:work-a": [{ "outcome": "ok", "windows": [] }] },
        },
    });
    let work_a = account("work-a", AgentSoftware::Claude);
    let stored_before =
        ah_credentials::storage::read_account_credentials(&server.credentials, &work_a, None)
            .await
            .expect("the fixture credential");

    for authorization in [None, Some(gui.as_str())] {
        let requests = [
            (
                "POST /__mock__/ui-login-code",
                http.post(format!("{}/__mock__/ui-login-code", server.base)),
            ),
            (
                "POST /__mock__/account-limits",
                http.post(format!("{}/__mock__/account-limits", server.base)).json(&seed),
            ),
            (
                "DELETE /__mock__/account-limits",
                http.delete(format!("{}/__mock__/account-limits", server.base)),
            ),
        ];
        for (label, request) in requests {
            let request = match authorization {
                Some(value) => request.header(header::AUTHORIZATION, value),
                None => request,
            };
            let (status, body, _) = read(request.send().await.expect("request")).await;
            log.record(format_args!(
                "real server {label} (signed in: {}): {status}",
                authorization.is_some()
            ));
            // Neither message echoes the body: on a regression it would hold a
            // live login code.
            assert_eq!(status, StatusCode::NOT_FOUND, "{label} is mounted");
            assert!(
                !body.contains("\"code\""),
                "{label}: a login code was minted"
            );
        }
    }
    let after = get_json(&http, &server.url(""), &gui).await;
    assert_eq!(
        account_ids(&after),
        account_ids(&before),
        "the DELETE removed nothing"
    );
    assert_eq!(
        after["accounts"].to_string().matches("\"window_kind\"").count(),
        before["accounts"].to_string().matches("\"window_kind\"").count(),
        "every window is still there"
    );
    // Neither the seed nor the reset touched the stored credential. The
    // values are compared, never printed: they hold the secret markers.
    let stored_after =
        ah_credentials::storage::read_account_credentials(&server.credentials, &work_a, None)
            .await
            .expect("the fixture credential survives the reset");
    assert!(
        stored_after == stored_before,
        "the stored credential of claude:work-a changed"
    );
    // And no refresh scheduler was installed: this server runs none, so its
    // refresh routes still answer 503.
    for route in ["/claude%3Awork-a/refresh", "/refresh"] {
        let (status, _) = post_refresh(&http, &server.url(route), &gui).await;
        log.record(format_args!("real server POST {route}: {status}"));
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{route}: a refresh scheduler was installed"
        );
    }

    // Control: the mock server mounts the same routes, and the same seed
    // scripts a refresh there. Its registry is a temporary directory, as the
    // `mock_server` binary's is.
    let mock_registry_dir = tempfile::tempdir().expect("tempdir");
    let mock_registry = CredentialsConfig {
        storage_path: Some(mock_registry_dir.path().join("credentials")),
        ..CredentialsConfig::default()
    };
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        credential_registry: Some(mock_registry.clone()),
        ..ServerConfig::default()
    };
    let deps = ah_rest_server::mock_dependencies::MockServerDependencies::new(config.clone())
        .await
        .expect("mock dependencies");
    let mock = Server::with_state(config, deps.into_state()).await.expect("mock server");
    let bound = mock.bind().await.expect("bind the mock server");
    let mock_base = format!("http://{}", bound.local_addr());
    let mock_handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let (status, body, _) = read(
        http.post(format!("{mock_base}/__mock__/ui-login-code"))
            .send()
            .await
            .expect("mint request"),
    )
    .await;
    log.record(format_args!("mock server mint: {status}"));
    assert_eq!(status, StatusCode::OK, "the mock server mints");
    let code = serde_json::from_str::<Value>(&body).expect("JSON")["code"]
        .as_str()
        .map(str::to_string)
        .expect("a code");
    // The code is redeemed exactly as `ah webui --open`'s is (never logged).
    let redeemed = http
        .get(format!("{mock_base}/api/v1/auth/ui-login"))
        .query(&[("code", code.as_str())])
        .send()
        .await
        .expect("redeem request");
    log.record(format_args!("mock server redeem: {}", redeemed.status()));
    assert_eq!(redeemed.status(), StatusCode::SEE_OTHER);
    let (status, body, _) = read(
        http.post(format!("{mock_base}/__mock__/account-limits"))
            .json(&seed)
            .send()
            .await
            .expect("seed request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the mock server seeds");
    let seeded: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(
        seeded["refresh_accounts"], 1,
        "the mock server scripted the refresh"
    );
    assert!(
        ah_credentials::storage::read_account_credentials(&mock_registry, &work_a, None)
            .await
            .is_ok(),
        "the mock server stored the scripted credential"
    );
    let (status, _, _) = read(
        http.delete(format!("{mock_base}/__mock__/account-limits"))
            .send()
            .await
            .expect("reset request"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "the mock server resets");
    assert!(
        ah_credentials::storage::read_account_credentials(&mock_registry, &work_a, None)
            .await
            .is_err(),
        "the mock server's reset removed the scripted credential"
    );
    mock_handle.abort();
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "AL3 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("account-limits".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The device the AL6 server derives its registry's credential facts on.
const FACTS_DEVICE: &str = "dev-al6-daemon-fixture";

/// The credential facts of `account_id` on `device` in a list or snapshot.
fn device_facts<'a>(list: &'a Value, account_id: &str, device: &str) -> Option<&'a Value> {
    find(list, account_id)["credentials"]
        .as_array()
        .expect("credentials")
        .iter()
        .find(|facts| facts["device_id"] == device)
}

/// AL6: a server holding the registry derives its accounts' credential
/// facts at start, and rewriting a credential with a new expiry produces
/// `credentials_updated` on the SSE stream with the new
/// `access_expires_at_ms`, through the real file watcher and the notifying
/// store. Nothing secret appears in any frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_registry_change_updates_credential_facts_over_sse() {
    let server = start_server_with(None, Some(FACTS_DEVICE)).await;
    let mut log = FailureLog::new("account_limits_api", "al6_registry_change_sse");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    // The fixture's claude:idle states 2100-01-01 as its access expiry.
    const FIXTURE_EXPIRY_MS: i64 = 4_102_444_800_000;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let list = loop {
        let list = get_json(&http, &server.url(""), &auth).await;
        if device_facts(&list, "claude:idle", FACTS_DEVICE).is_some() {
            break list;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the facts are derived at start"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    log.record(format_args!("list: {list}"));
    assert_no_secret("list", &list.to_string());
    let idle = device_facts(&list, "claude:idle", FACTS_DEVICE).expect("derived facts");
    assert_eq!(idle["access_expires_at_ms"], FIXTURE_EXPIRY_MS);
    assert_eq!(idle["source"], "credential_metadata");
    let api_key = device_facts(&list, "gemini:api-key", FACTS_DEVICE).expect("derived facts");
    assert_eq!(api_key["credential_kind"], "static-key");
    assert_eq!(
        api_key["access_expires_at_ms"],
        Value::Null,
        "a key states no expiry"
    );
    // The AL3 fixture's facts of another device are kept beside the derived ones.
    let work_a = find(&list, "claude:work-a");
    assert_eq!(
        work_a["credentials"].as_array().expect("credentials").len(),
        2
    );

    let mut events = SseReader::open(&http, &server.url("/events"), &auth).await;
    let snapshot = events.next_event(Duration::from_secs(5)).await.expect("the snapshot");
    assert_eq!(snapshot.event.as_deref(), Some("snapshot"));
    assert_no_secret("snapshot", &snapshot.raw);

    // Re-login: the credential is rewritten with a new expiry.
    let new_expiry_ms = (now_ms() / 1000 + 5 * 3600) * 1000;
    let idle_account = Account::new("idle".to_string(), AgentSoftware::Claude);
    ah_credentials::storage::write_account_credentials(
        &server.credentials,
        &idle_account,
        &serde_json::json!({ "claudeAiOauth": {
            "accessToken": SECRET_MARKERS[4],
            "expiresAt": new_expiry_ms
        }}),
        None,
        None,
    )
    .await
    .expect("rewrite the credential");
    let written = tokio::time::Instant::now();

    let update = loop {
        let frame = events
            .next_event(Duration::from_secs(10).saturating_sub(written.elapsed()))
            .await
            .expect("credentials_updated within 10 s of the rewrite");
        log.record(format_args!("frame: {}", frame.raw));
        assert_no_secret("frame", &frame.raw);
        if frame.event.as_deref() != Some("credentials_updated") {
            continue;
        }
        let update = frame_json(&frame);
        if update["account_id"] == "claude:idle" {
            break update;
        }
    };
    let facts = update["credentials"]
        .as_array()
        .expect("credentials")
        .iter()
        .find(|facts| facts["device_id"] == FACTS_DEVICE)
        .expect("this device's facts");
    assert_eq!(facts["access_expires_at_ms"], new_expiry_ms);
    assert_eq!(facts["source"], "credential_metadata");
    assert!(written.elapsed() <= Duration::from_secs(10));
}

// ---------------------------------------------------------------------------
// Ingest: POST /api/v1/account-limits/observations:batch (milestone AL15)
// ---------------------------------------------------------------------------

/// The daemon's own device: the device a session token's observations are
/// stored under.
const INGEST_DAEMON_DEVICE: &str = "dev-al15-daemon-fixture";

/// One invented upload for `account_id`, numbered `local_seq`, observed at
/// `observed_at_raw_ms` with `used_percent`.
fn upload(
    account_id: &str,
    local_seq: i64,
    observed_at_raw_ms: i64,
    used_percent: f64,
) -> ah_rest_api_contract::AccountLimitObservationUpload {
    let agent = account_id.split_once(':').map(|(agent, _)| agent).unwrap_or_default();
    ah_rest_api_contract::AccountLimitObservationUpload {
        observation_id: ObservationId::generate(observed_at_raw_ms).as_str().to_string(),
        local_seq,
        account_id: account_id.to_string(),
        agent: agent.to_string(),
        limit_provider: "anthropic".to_string(),
        window_kind: "rolling_5h".to_string(),
        scope: String::new(),
        label: None,
        used_percent: Some(used_percent),
        used: None,
        limit_value: None,
        unit: None,
        status: "ok".to_string(),
        reset_at_ms: Some(observed_at_raw_ms + 3 * HOUR_MS),
        window_seconds: Some(18_000),
        observed_at_raw_ms,
        reset_basis: "absolute".to_string(),
        source: "proxy_header".to_string(),
        source_detail: Some("anthropic-ratelimit-unified".to_string()),
    }
}

/// [`upload`] of a later reading of `account_id`'s seeded 5-hour window, in a
/// fixture seeded at `seeded_at_ms`: it carries the seeded reset time, so it
/// is the same window instance as the seeded row and replaces it on
/// observation time alone (see [`scan_write_spec`]). A reset recomputed as
/// three hours after a reading observed up to a second before the seed would
/// fall in an earlier 5-hour bucket than the seeded `seeded_at + 3 h` when a
/// bucket boundary lies between the two, and the reading would never become
/// the latest row. An account seeded without a 5-hour window keeps
/// [`upload`]'s reset.
fn upload_to_seeded_window(
    account_id: &str,
    local_seq: i64,
    observed_at_raw_ms: i64,
    used_percent: f64,
    seeded_at_ms: i64,
) -> ah_rest_api_contract::AccountLimitObservationUpload {
    let mut reading = upload(account_id, local_seq, observed_at_raw_ms, used_percent);
    if let Some(seeded_reset) =
        seeded_rolling_5h(account_id, seeded_at_ms).and_then(|seeded| seeded.reset_at_ms)
    {
        reading.reset_at_ms = Some(seeded_reset);
    }
    reading
}

fn batch(
    sent_at_ms: i64,
    observations: Vec<ah_rest_api_contract::AccountLimitObservationUpload>,
) -> ah_rest_api_contract::AccountLimitObservationsBatch {
    ah_rest_api_contract::AccountLimitObservationsBatch {
        sent_at_ms,
        observations,
        refreshed: Vec::new(),
        facts: Vec::new(),
        roster: None,
        device_status: None,
        bindings: Vec::new(),
    }
}

/// POST `body` to the ingest route with `authorization` (none when empty).
async fn post_batch(
    server: &RunningServer,
    authorization: &str,
    body: &ah_rest_api_contract::AccountLimitObservationsBatch,
) -> (StatusCode, String, Option<String>) {
    let mut request = client().post(server.url("/observations:batch")).json(body);
    if !authorization.is_empty() {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    read(request.send().await.expect("post a batch")).await
}

fn ack(body: &str) -> ah_rest_api_contract::AccountLimitObservationsAck {
    serde_json::from_str(body).unwrap_or_else(|error| panic!("an ack: {error}: {body}"))
}

/// Store a proxy service token for `org_id` with `scopes`, as
/// `POST /api/v1/llm-proxy/service-tokens` does, and return its value and id.
async fn service_token(db: &Database, scopes: &str) -> (String, String) {
    use sha2::Digest as _;
    let value = format!(
        "ahps_al15-invented-service-token-{}",
        uuid::Uuid::new_v4().simple()
    );
    let digest = hex::encode(sha2::Sha256::digest(value.as_bytes()));
    let token_id = uuid::Uuid::now_v7().to_string();
    ah_local_db::LlmProxyStore::new(db.pool())
        .insert_service_token(&ah_local_db::NewProxyToken {
            token_id: &token_id,
            org_id: DEFAULT_TENANT_ID,
            kind: ah_local_db::ProxyTokenKind::Service,
            token_sha256: &digest,
            device_id: None,
            label: Some("al15-proxy"),
            user_id: None,
            created_at: now_ms(),
            expires_at: None,
            scopes,
        })
        .await
        .expect("store a service token");
    (value, token_id)
}

/// How many history rows `device_id` has.
async fn history_rows_of(db: &Database, device_id: &str) -> i64 {
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        "SELECT COUNT(*) AS n FROM account_limit_observations WHERE device_id = ?",
    )
    .await
    .expect("portable");
    use sqlx::Row as _;
    sqlx::query(&sql)
        .bind(device_id)
        .fetch_one(db.pool())
        .await
        .expect("count history rows")
        .try_get::<i64, _>("n")
        .expect("n")
}

/// AL15: a batch of 500 from a proxy (its service token carries
/// `account-limits:write`) is stored whole, under the device its credential
/// names (`proxy:<token id>`, never a payload field), and acknowledged after
/// commit with its last `local_seq` and the sender's clock skew; the
/// observation times are corrected by that skew. Replaying the batch adds no
/// row and is acknowledged alike. A batch of 501 is refused, and so is a
/// batch out of `local_seq` order, before anything is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_observations_batch_is_idempotent_and_acks_after_commit() {
    let server = start_server(None).await;
    let (token, token_id) = service_token(&server.proxy_db, "account-limits:write").await;
    let authorization = format!("Bearer {token}");
    let device = format!("proxy:{token_id}");
    // The sender's clock runs 30 s behind the server's.
    let behind_ms = 30_000;
    let sent_at = now_ms() - behind_ms;
    let observations: Vec<_> = (1..=500)
        .map(|seq| {
            upload(
                "claude:idle",
                seq,
                sent_at - 600_000 + seq,
                (seq % 100) as f64,
            )
        })
        .collect();
    let full = batch(sent_at, observations.clone());

    let (status, body, _) = post_batch(&server, &authorization, &full).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = ack(&body);
    assert_eq!(first.acked_through_seq, 500);
    assert!(
        (behind_ms..behind_ms + 15_000).contains(&first.clock_skew_ms),
        "the skew is the server's clock minus the sender's: {first:?}"
    );
    assert_eq!(history_rows_of(&server.proxy_db, &device).await, 500);
    // Times are corrected by the skew; the raw time is kept.
    let last = AccountLimitStore::new(server.proxy_db.pool())
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:idle"))
        .await
        .expect("read the window")
        .into_iter()
        .find(|row| row.values.window_kind == WindowKind::Rolling5h)
        .expect("the 5-hour window");
    assert_eq!(
        last.values.device_id, device,
        "the device comes from the credential"
    );
    assert_eq!(
        last.values.observed_at_ms,
        observations[499].observed_at_raw_ms + first.clock_skew_ms
    );

    // Replay: a no-op, acknowledged the same way.
    let (status, body, _) = post_batch(&server, &authorization, &full).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack(&body).acked_through_seq, 500);
    assert_eq!(history_rows_of(&server.proxy_db, &device).await, 500);

    // 501 are refused, and nothing of them is stored.
    let mut too_many = observations.clone();
    too_many.push(upload("claude:idle", 501, sent_at, 1.0));
    for (seq, element) in too_many.iter_mut().enumerate() {
        element.local_seq = 1_000 + seq as i64;
        element.observation_id = ObservationId::generate(sent_at).as_str().to_string();
    }
    let (status, body, _) = post_batch(&server, &authorization, &batch(now_ms(), too_many)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // Out of order is refused whole too.
    let unordered = vec![
        upload("claude:idle", 2_001, sent_at, 1.0),
        upload("claude:idle", 2_000, sent_at, 2.0),
    ];
    let (status, body, _) = post_batch(&server, &authorization, &batch(now_ms(), unordered)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(history_rows_of(&server.proxy_db, &device).await, 500);

    // The device's progress and smoothed skew are recorded.
    let progress = AccountLimitStore::new(server.proxy_db.pool())
        .device_ingest_progress(DEFAULT_TENANT_ID, &device)
        .await
        .expect("read the device's progress")
        .expect("the device has progress");
    assert_eq!(progress.last_ingested_local_seq, 500);
    assert!(progress.last_seen_at_ms.is_some());
}

/// Record that `session_id` was launched on `work-a` and failed over to
/// `work-b`, exactly as the proxy's ledger does
/// (`SessionAccountLedger::record_switch`: the row's binding and lineage, and
/// a durable `SessionAccountSwitched`).
async fn launch_on_work_a_and_fail_over_to_work_b(db: &Database, session_id: &str) {
    let tenant = ah_local_db::TenantContext::default();
    let sessions = ah_local_db::SessionStore::for_database(db, &tenant);
    let mut affinity = ah_domain_types::SessionAccountAffinity::default();
    affinity.bind(
        "work-a".to_string(),
        Some("anthropic".to_string()),
        ah_domain_types::AccountLineageReason::Initial,
        1_000,
    );
    assert!(
        sessions
            .record_account_affinity(session_id, &affinity)
            .await
            .expect("bind the launch account"),
        "the session row exists"
    );
    let previous = sessions
        .record_account_switch(
            session_id,
            "work-b",
            Some("anthropic"),
            ah_domain_types::AccountLineageReason::RateLimit,
            2_000,
        )
        .await
        .expect("switch to work-b");
    assert_eq!(previous.as_deref(), Some("work-a"));
    ah_local_db::SessionEventStore::for_database(db, DEFAULT_TENANT_ID)
        .append_account_event(
            ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC,
            session_id,
            &ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                from_account: previous,
                to_account: "work-b".to_string(),
                provider: Some("anthropic".to_string()),
                reason: ah_domain_types::AccountLineageReason::RateLimit,
            },
            2_000,
        )
        .await
        .expect("record SessionAccountSwitched");
}

/// AL15: a session token (one the executor mints, granting no data source)
/// may write observations for the accounts its session's ledger shows: the
/// launch account `work-a` and the failover account `work-b`
/// (`SessionAccountSwitched`). `work-c`, which the session never served, is
/// refused with `403`, and nothing of that batch is stored. The writes are
/// stored under the daemon's own device, not one the payload names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_session_token_writes_only_accounts_the_ledger_shows() {
    let server = start_server_with(None, Some(INGEST_DAEMON_DEVICE)).await;
    launch_on_work_a_and_fail_over_to_work_b(&server.proxy_db, &server.agent_session_id).await;
    let authorization = format!("AhSessionToken {}", server.session_token(&[]));
    let now = now_ms();

    for (seq, account) in [(1, "claude:work-a"), (2, "claude:work-b")] {
        let (status, body, _) = post_batch(
            &server,
            &authorization,
            &batch(now, vec![upload(account, seq, now, 50.0)]),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{account}: {body}");
        assert_eq!(ack(&body).acked_through_seq, seq);
        assert_eq!(
            ack(&body).clock_skew_ms,
            0,
            "the daemon's own device has no skew"
        );
        let rows = AccountLimitStore::new(server.proxy_db.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some(account))
            .await
            .expect("read the window");
        let row = rows
            .iter()
            .find(|row| row.values.window_kind == WindowKind::Rolling5h)
            .unwrap_or_else(|| panic!("{account} was written: {rows:#?}"));
        assert_eq!(row.values.device_id, INGEST_DAEMON_DEVICE);
        assert_eq!(
            row.values.observed_at_ms, now,
            "no skew correction for this device"
        );
    }

    let before = history_rows_of(&server.proxy_db, INGEST_DAEMON_DEVICE).await;
    let mixed = vec![
        upload("claude:work-a", 3, now, 51.0),
        upload("claude:work-c", 4, now, 10.0),
    ];
    let (status, body, _) = post_batch(&server, &authorization, &batch(now, mixed)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("claude:work-c"), "{body}");
    assert_eq!(
        history_rows_of(&server.proxy_db, INGEST_DAEMON_DEVICE).await,
        before,
        "a refused batch stores nothing"
    );
}

/// AL2c: a direct launch's capture wrapper holds a token the daemon minted
/// for a session it has no row for. Its `limit_accounts` claim is its
/// ledger: it writes `claude:work-a`, not `claude:work-b`, and, granting no
/// data source, it reads nothing. Bound to the launcher's control
/// connection, it is refused once its lease is released (the launch ended).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_limit_ingest_token_without_a_session_row_writes_only_its_named_accounts() {
    let server = start_server_with(None, Some(INGEST_DAEMON_DEVICE)).await;
    let grant = server
        .sdk_tokens
        .mint_limit_ingest_token(
            "agent-start-al2c-no-row",
            &["claude:work-a".to_string()],
            LimitIngestBinding::Connection,
        )
        .expect("mint a limit-ingest token");
    let lease = grant.lease.clone().expect("a connection-bound token has a lease");
    let authorization = format!("AhSessionToken {}", grant.token);
    let now = now_ms();
    let (status, body, _) = post_batch(
        &server,
        &authorization,
        &batch(now, vec![upload("claude:work-a", 1, now, 12.0)]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body, _) = post_batch(
        &server,
        &authorization,
        &batch(now, vec![upload("claude:work-b", 2, now, 12.0)]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body, _) = read(
        client()
            .get(server.url(""))
            .header(header::AUTHORIZATION, &authorization)
            .send()
            .await
            .expect("request"),
    )
    .await;
    // It reads nothing: a data read needs a granted source and a live
    // session row, and this token has neither.
    assert_eq!(status, StatusCode::UNAUTHORIZED, "it reads nothing: {body}");
    // Another daemon's token is not this daemon's.
    let foreign = SdkTokenIssuer::new_ephemeral()
        .mint_limit_ingest_token(
            "agent-start-al2c-no-row",
            &["claude:work-a".to_string()],
            LimitIngestBinding::Detached,
        )
        .expect("mint")
        .token;
    let (status, body, _) = post_batch(
        &server,
        &format!("AhSessionToken {foreign}"),
        &batch(now, vec![upload("claude:work-a", 3, now, 12.0)]),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");

    // The launch ended: the daemon released the token's lease as the
    // launcher's control connection closed (`ah_server::rpc::server`). The
    // same token is refused from then on, and stores nothing.
    let stored_before = history_rows_of(&server.proxy_db, INGEST_DAEMON_DEVICE).await;
    assert!(stored_before > 0, "the live token stored its observation");
    assert_eq!(server.sdk_tokens.release_limit_ingest_lease(&lease), 0);
    let (status, body, _) = post_batch(
        &server,
        &authorization,
        &batch(now, vec![upload("claude:work-a", 4, now + 1, 13.0)]),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(body.contains("launch has ended"), "{body}");
    assert_eq!(
        history_rows_of(&server.proxy_db, INGEST_DAEMON_DEVICE).await,
        stored_before
    );
}

/// AL15: the ingest admits only a session, proxy or device credential. A GUI
/// token (a human's read credential), a service token without
/// `account-limits:write`, and no credential at all are refused; a REST
/// credential is refused while no REST credential names a device (AL16), so
/// the device is never taken from the payload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_observations_batch_refuses_ui_unscoped_and_deviceless_credentials() {
    let server = start_server(Some(API_KEY)).await;
    let now = now_ms();
    let body = batch(now, vec![upload("claude:work-a", 1, now, 5.0)]);
    let (unscoped, _) = service_token(&server.proxy_db, "").await;
    for (label, authorization, expected) in [
        (
            "GUI token",
            format!("AhUiToken {}", server.gui_token()),
            StatusCode::FORBIDDEN,
        ),
        (
            "unscoped service token",
            format!("Bearer {unscoped}"),
            StatusCode::FORBIDDEN,
        ),
        (
            "unknown service token",
            "Bearer ahps_al15-not-issued".to_string(),
            StatusCode::UNAUTHORIZED,
        ),
        (
            "REST API key",
            format!("ApiKey {API_KEY}"),
            StatusCode::FORBIDDEN,
        ),
        ("no credential", String::new(), StatusCode::UNAUTHORIZED),
    ] {
        let (status, response, _) = post_batch(&server, &authorization, &body).await;
        assert_eq!(status, expected, "{label}: {response}");
    }
    let (status, response, _) = post_batch(&server, &format!("ApiKey {API_KEY}"), &body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(response.contains("device_identity_required"), "{response}");
    assert_eq!(
        AccountLimitStore::new(server.proxy_db.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
            .await
            .expect("read")
            .iter()
            .filter(|row| row.values.observed_at_ms == now)
            .count(),
        0,
        "nothing was written"
    );
}

/// Milestone AL16: a named per-client API key identifies a device. Its first
/// batch binds the device id the `X-AH-Device-Id` header names to the key's
/// client; the same id under another client's key is refused
/// (`device_bound_elsewhere`), as are a malformed or missing header and the
/// shared key (`device_identity_required`), and nothing they carry is
/// stored. The stored observations name the device, never a payload field.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_a_named_key_binds_its_device_and_no_other_client_posts_as_it() {
    const KEY_A: &str = "al16-invented-named-key-a-31d0";
    const KEY_B: &str = "al16-invented-named-key-b-7e2c";
    const DEVICE: &str = "a16000000000000000000000000000aa";
    let keys = ah_rest_server::auth::NamedApiKeys::new([
        ("workstation-a".to_string(), KEY_A.to_string()),
        ("workstation-b".to_string(), KEY_B.to_string()),
    ])
    .expect("named keys");
    let server = start_server_full(Some(API_KEY), None, None, Some(keys), None).await;
    let now = now_ms();
    let post = |authorization: String, device: Option<&'static str>, body| {
        let mut request = client()
            .post(server.url("/observations:batch"))
            .header(header::AUTHORIZATION, authorization)
            .json(&body);
        if let Some(device) = device {
            request = request.header(
                ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER,
                device,
            );
        }
        async move { read(request.send().await.expect("post a batch")).await }
    };

    let first = batch(
        now,
        vec![upload_to_seeded_window(
            "claude:work-a",
            1,
            now - 1_000,
            11.0,
            server.seeded_at_ms,
        )],
    );
    let (status, body, _) = post(format!("ApiKey {KEY_A}"), Some(DEVICE), first).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack(&body).acked_through_seq, 1);

    for (label, authorization, device, reason) in [
        (
            "another client's key",
            format!("ApiKey {KEY_B}"),
            Some(DEVICE),
            "device_bound_elsewhere",
        ),
        (
            "no device header",
            format!("ApiKey {KEY_A}"),
            None,
            "device_identity_required",
        ),
        (
            "a malformed device id",
            format!("ApiKey {KEY_A}"),
            Some("Not-A-Device"),
            "device_identity_required",
        ),
        (
            "the shared key",
            format!("ApiKey {API_KEY}"),
            Some(DEVICE),
            "device_identity_required",
        ),
    ] {
        let body = batch(now, vec![upload("claude:work-a", 2, now, 99.0)]);
        let (status, response, _) = post(authorization, device, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {response}");
        assert!(response.contains(reason), "{label}: {response}");
    }

    let store = AccountLimitStore::new(server.proxy_db.pool());
    let latest = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read");
    let posted: Vec<_> =
        latest.iter().filter(|row| row.values.observed_at_ms >= now - 1_000).collect();
    assert_eq!(posted.len(), 1, "only the bound client's batch was stored");
    assert_eq!(posted[0].values.device_id, DEVICE);
    assert_eq!(posted[0].values.used_percent, Some(11.0));
    let progress = store
        .device_ingest_progress(DEFAULT_TENANT_ID, DEVICE)
        .await
        .expect("read")
        .expect("progress");
    assert_eq!(progress.last_ingested_local_seq, 1);

    // The bound client posts on.
    let next = batch(now, vec![upload("claude:work-a", 2, now, 12.0)]);
    let (status, body, _) = post(format!("ApiKey {KEY_A}"), Some(DEVICE), next).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Milestone AL16 review: a named per-client key is one device's identity. A
/// key that bound a device id cannot bind a second one
/// (`client_bound_to_another_device`), so the holder of one key cannot post
/// as any number of devices, nor take the ids of devices that have not
/// posted yet. A session exchanged for the key (`ah login`) is the same
/// client: it posts as the key's device and as no other, and a session of
/// another key is refused the device (`device_bound_elsewhere`). Nothing a
/// refused batch carries is stored. As first implemented one key bound
/// every device id it named.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_a_named_key_binds_one_device_and_its_session_is_the_same_client() {
    const KEY_A: &str = "al16-invented-named-key-one-a-8b3f";
    const KEY_B: &str = "al16-invented-named-key-one-b-2d9c";
    const JWT_SECRET: &str = "al16-invented-session-secret-long-enough-for-hs256-0042";
    const DEVICE: &str = "a16000000000000000000000000000d1";
    const OTHER_DEVICE: &str = "a16000000000000000000000000000d2";
    let keys = ah_rest_server::auth::NamedApiKeys::new([
        ("workstation-a".to_string(), KEY_A.to_string()),
        ("workstation-b".to_string(), KEY_B.to_string()),
    ])
    .expect("named keys");
    let server = start_server_full(Some(API_KEY), None, None, Some(keys), Some(JWT_SECRET)).await;
    let base = server.base.clone();
    let exchange = |key: &'static str| {
        let request = client()
            .post(format!("{base}/api/v1/auth/api-key/session"))
            .header(header::AUTHORIZATION, format!("ApiKey {key}"))
            .json(&serde_json::json!({}));
        async move {
            let (status, body, _) = read(request.send().await.expect("exchange")).await;
            assert_eq!(status, StatusCode::OK, "the exchange: {body}");
            serde_json::from_str::<Value>(&body).expect("the session")["access_token"]
                .as_str()
                .expect("an access token")
                .to_string()
        }
    };
    let now = now_ms();
    let seeded_at_ms = server.seeded_at_ms;
    let post = |authorization: String, device: &'static str, used: f64, seq: i64| {
        let request = client()
            .post(server.url("/observations:batch"))
            .header(header::AUTHORIZATION, authorization)
            .header(
                ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER,
                device,
            )
            .json(&batch(
                now,
                vec![upload_to_seeded_window(
                    "claude:work-a",
                    seq,
                    now - 1_000 + seq * 100,
                    used,
                    seeded_at_ms,
                )],
            ));
        async move { read(request.send().await.expect("post a batch")).await }
    };

    let (status, body, _) = post(format!("ApiKey {KEY_A}"), DEVICE, 31.0, 1).await;
    assert_eq!(status, StatusCode::OK, "the key binds its device: {body}");

    let (status, body, _) = post(format!("ApiKey {KEY_A}"), OTHER_DEVICE, 99.0, 1).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "one key, one device: {body}");
    assert!(body.contains("client_bound_to_another_device"), "{body}");

    let session_a = exchange(KEY_A).await;
    let (status, body, _) = post(format!("Bearer {session_a}"), DEVICE, 32.0, 2).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the key's session posts as its device: {body}"
    );
    let (status, body, _) = post(format!("Bearer {session_a}"), OTHER_DEVICE, 98.0, 1).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("client_bound_to_another_device"), "{body}");

    let session_b = exchange(KEY_B).await;
    let (status, body, _) = post(format!("Bearer {session_b}"), DEVICE, 97.0, 3).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("device_bound_elsewhere"), "{body}");

    let store = AccountLimitStore::new(server.proxy_db.pool());
    assert_eq!(
        store
            .device_ingest_progress(DEFAULT_TENANT_ID, OTHER_DEVICE)
            .await
            .expect("read"),
        None,
        "the refused device id is not bound"
    );
    let posted: Vec<_> = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("read")
        .into_iter()
        .filter(|row| row.values.observed_at_ms >= now - 1_000)
        .collect();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].values.device_id, DEVICE);
    assert_eq!(
        posted[0].values.used_percent,
        Some(32.0),
        "only the bound client's readings"
    );
    let progress = store
        .device_ingest_progress(DEFAULT_TENANT_ID, DEVICE)
        .await
        .expect("read")
        .expect("progress");
    assert_eq!(progress.last_ingested_local_seq, 2);
}

/// Milestone AL16 review: a client cannot bind the server's own device id.
/// The server records its own proxies' observations and derives its
/// registry's credential facts under that id, so a client bound to it could
/// post as the server's own device, under numbers the server gives its own
/// observations. As first implemented the first client to name it got it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_no_client_binds_the_servers_own_device_id() {
    const KEY: &str = "al16-invented-named-key-own-4f7b";
    const SERVER_DEVICE: &str = "a16000000000000000000000000000ee";
    let keys =
        ah_rest_server::auth::NamedApiKeys::new([("workstation-own".to_string(), KEY.to_string())])
            .expect("named keys");
    let server =
        start_server_full(Some(API_KEY), Some(SERVER_DEVICE), None, Some(keys), None).await;
    let now = now_ms();
    let request = client()
        .post(server.url("/observations:batch"))
        .header(header::AUTHORIZATION, format!("ApiKey {KEY}"))
        .header(
            ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER,
            SERVER_DEVICE,
        )
        .json(&batch(
            now,
            vec![upload("claude:work-a", 1, now - 1_000, 77.0)],
        ));
    let (status, body, _) = read(request.send().await.expect("post a batch")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("device_identity_required"), "{body}");
    let store = AccountLimitStore::new(server.proxy_db.pool());
    assert_eq!(
        store
            .device_ingest_progress(DEFAULT_TENANT_ID, SERVER_DEVICE)
            .await
            .expect("read"),
        None,
        "the server's own id is bound to no client"
    );
    assert!(
        store
            .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
            .await
            .expect("read")
            .iter()
            .all(|row| row.values.used_percent != Some(77.0)),
        "nothing of the batch is stored"
    );
}

/// Milestone AL16 review: a device that lost its database numbers its
/// observations from 1 again. A batch reusing a number the server holds with
/// another observation is `409 local_seq_conflict` with the server's highest
/// number for the device, and stores nothing; a replay of the same
/// observation under its number is acknowledged, not a conflict; the batch
/// renumbered above the answer is stored. As first implemented the reused
/// number hit the unique `(org_id, device_id, local_seq)` on every attempt
/// (500), so the device could never push again.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_a_reused_local_seq_is_a_conflict_and_a_replay_is_not() {
    const KEY: &str = "al16-invented-named-key-seq-5a1e";
    const DEVICE: &str = "a16000000000000000000000000000cc";
    let keys =
        ah_rest_server::auth::NamedApiKeys::new([("workstation-seq".to_string(), KEY.to_string())])
            .expect("named keys");
    let server = start_server_full(Some(API_KEY), None, None, Some(keys), None).await;
    let now = now_ms();
    let post = |body: ah_rest_api_contract::AccountLimitObservationsBatch| {
        let request = client()
            .post(server.url("/observations:batch"))
            .header(header::AUTHORIZATION, format!("ApiKey {KEY}"))
            .header(
                ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER,
                DEVICE,
            )
            .json(&body);
        async move { read(request.send().await.expect("post a batch")).await }
    };

    // The device's first life: numbers 1 and 2.
    let first = upload("claude:work-a", 1, now - 3_000, 21.0);
    let second = upload("claude:work-a", 2, now - 2_000, 22.0);
    let (status, body, _) = post(batch(now, vec![first.clone(), second.clone()])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack(&body).acked_through_seq, 2);

    // A replay of the same observations is acknowledged again.
    let (status, body, _) = post(batch(now, vec![first.clone(), second.clone()])).await;
    assert_eq!(status, StatusCode::OK, "a replay is no conflict: {body}");

    // The device lost its database: a new observation numbered 1.
    let reborn = upload("claude:work-a", 1, now - 1_000, 23.0);
    let (status, body, _) = post(batch(now, vec![reborn.clone()])).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let conflict: ah_rest_api_contract::AccountLimitObservationsConflict =
        serde_json::from_str(&body).expect("the conflict body");
    assert_eq!(
        conflict.reason,
        ah_rest_api_contract::ACCOUNT_LIMIT_LOCAL_SEQ_CONFLICT
    );
    assert_eq!(conflict.resume_after_seq, 2, "the server's highest number");
    let store = AccountLimitStore::new(server.proxy_db.pool());
    let key = ah_local_db::WindowKey {
        account_id: "claude:work-a",
        window_kind: WindowKind::Rolling5h,
        scope: "",
    };
    let stored_ids = |rows: Vec<ah_local_db::LimitObservationRow>| {
        rows.into_iter()
            .filter(|row| row.observation.values.device_id == DEVICE)
            .map(|row| {
                (
                    row.local_seq,
                    row.observation.values.observation_id.as_str().to_string(),
                )
            })
            .collect::<Vec<_>>()
    };
    let history =
        stored_ids(store.history(DEFAULT_TENANT_ID, key, None, 100).await.expect("history"));
    assert!(
        history.iter().all(|(_, id)| *id != reborn.observation_id),
        "nothing of the refused batch is stored: {history:?}"
    );

    // Renumbered above the answer, it is stored.
    let mut renumbered = reborn.clone();
    renumbered.local_seq = conflict.resume_after_seq + 1;
    let (status, body, _) = post(batch(now, vec![renumbered])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack(&body).acked_through_seq, 3);
    let mut history =
        stored_ids(store.history(DEFAULT_TENANT_ID, key, None, 100).await.expect("history"));
    history.sort();
    assert_eq!(
        history,
        vec![
            (1, first.observation_id.clone()),
            (2, second.observation_id.clone()),
            (3, reborn.observation_id.clone()),
        ],
        "each observation once, under its own number"
    );
}

/// Milestone AL16: `GET /account-limits/sync/windows` serves the stored latest
/// rows (not the rendered ones) with each observation's `local_seq` in the
/// server's history, and `changed_since` leaves out rows written before it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_the_sync_pull_serves_stored_rows_changed_since_a_cursor() {
    let server = start_server(Some(API_KEY)).await;
    let (token, _) = service_token(&server.proxy_db, ah_local_db::ACCOUNT_LIMITS_WRITE_SCOPE).await;
    let now = now_ms();
    // A window that has rolled over: rendered as 0 % `unknown`, stored as 80 %.
    // An account no seeded row competes with (the pull serves every stored
    // row, not only the registry's).
    let mut rolled = upload("claude:al16-pull", 1, now - 6 * HOUR_MS, 80.0);
    rolled.reset_at_ms = Some(now - HOUR_MS);
    let (status, body, _) = post_batch(
        &server,
        &format!("Bearer {token}"),
        &batch(now, vec![rolled.clone()]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let pull = |since: Option<i64>| {
        let url = match since {
            Some(since) => format!("{}?changed_since={since}", server.url("/sync/windows")),
            None => server.url("/sync/windows"),
        };
        async move {
            let (status, body, _) = read(
                client()
                    .get(url)
                    .header(header::AUTHORIZATION, format!("ApiKey {API_KEY}"))
                    .send()
                    .await
                    .expect("pull"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<ah_rest_api_contract::AccountLimitsSyncWindows>(&body)
                .expect("the pull answer")
        }
    };
    let all = pull(None).await;
    let row = all
        .windows
        .iter()
        .find(|window| window.observation_id == rolled.observation_id)
        .expect("the posted row");
    assert_eq!(
        row.used_percent,
        Some(80.0),
        "the stored value, not the rendered 0 %"
    );
    assert_eq!(row.status, "ok");
    assert_eq!(row.local_seq, Some(1));
    assert!(row.device_id.starts_with("proxy:"), "{}", row.device_id);
    assert!(all.now_ms >= row.updated_at_ms);
    let later = pull(Some(all.now_ms)).await;
    assert!(
        later
            .windows
            .iter()
            .all(|window| window.observation_id != rolled.observation_id),
        "a row written before the cursor is left out"
    );
    let (status, _, _) =
        read(client().get(server.url("/sync/windows")).send().await.expect("pull")).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the pull is a data endpoint"
    );
}

// ---------------------------------------------------------------------------
// Account standing records (Account-Onboarding.md § Synchronised, ASC2)
// ---------------------------------------------------------------------------

/// Milestone ASC2 (`specs/Account-Onboarding.md` § "Where the record lives"):
/// `POST /account-limits/standings` is mounted on the real server, stores each
/// posted record in the `account_standings` table by the record's merge rule
/// (read back through a second, independent database handle, so nothing but
/// the rows can answer, `MAS-INV29`), answers every stored record, refuses a
/// secret-looking detail without storing anything, and is a data endpoint.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_the_hub_stores_account_standings_in_its_database() {
    use ah_domain_types::account_standing::{
        AccountStanding, AccountStandingRecord, AccountStandingsExchange, StandingSource,
        StandingState,
    };
    use ah_local_db::AccountStandingStore;

    let mut log = FailureLog::new("account_limits_api", "asc2_standings");
    let server = start_server(Some(API_KEY)).await;
    let record = |state: StandingState, detail: &str, since_ms: i64| AccountStandingRecord {
        account_id: "claude:asc2-standing".to_string(),
        standing: AccountStanding {
            state,
            detail: detail.to_string(),
            since_ms,
            source: Some(StandingSource::Operator),
            actor: "device-a/alice".to_string(),
        },
    };
    let post = |records: Vec<AccountStandingRecord>, authorization: Option<String>| {
        let mut request = client()
            .post(server.url("/standings"))
            .json(&AccountStandingsExchange { records });
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        async move { read(request.send().await.expect("post standings")).await }
    };
    let api_key = || Some(format!("ApiKey {API_KEY}"));
    let stored = || async {
        AccountStandingStore::new(server.proxy_db.pool())
            .list(ah_local_db::DEFAULT_TENANT_ID)
            .await
            .expect("read the hub's rows")
    };

    let expired = record(StandingState::PaymentExpired, "card expired", 1_000);
    let (status, body, _) = post(vec![expired.clone()], api_key()).await;
    log.record(format_args!("first post: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: AccountStandingsExchange = serde_json::from_str(&body).expect("the answer");
    assert_eq!(
        answer.records,
        vec![expired.clone()],
        "the answer is the stored rows"
    );
    assert_eq!(
        stored().await,
        vec![expired.clone()],
        "a row in the database"
    );

    // An equal-since active loses, a later one wins (the record's merge).
    let (status, body, _) = post(vec![record(StandingState::Active, "", 1_000)], api_key()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        stored().await,
        vec![expired.clone()],
        "equal since keeps the non-active state"
    );
    let enabled = record(StandingState::Active, "", 2_000);
    let (status, body, _) = post(vec![enabled.clone()], api_key()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        stored().await,
        vec![enabled.clone()],
        "the later since wins"
    );

    // A secret-looking detail is refused and nothing of the exchange is stored.
    let (status, body, _) = post(
        vec![
            record(StandingState::Suspended, "fine", 3_000),
            record(StandingState::Disabled, "password = hunter2now", 3_000),
        ],
        api_key(),
    )
    .await;
    log.record(format_args!("secret post: {status} {body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        !body.contains("hunter2"),
        "the refusal never echoes the detail"
    );
    assert_eq!(
        stored().await,
        vec![enabled],
        "a refused exchange stores nothing"
    );

    let (status, _, _) = post(vec![expired], None).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the exchange is a data endpoint"
    );
}

// ---------------------------------------------------------------------------
// Manual refresh (milestone AL11)
// ---------------------------------------------------------------------------

/// `ah-cred-test-server` as `api.anthropic.com`, on loopback.
struct UsageProvider {
    state: ah_cred_test_server::AppState,
    url: String,
    task: JoinHandle<()>,
}

impl UsageProvider {
    async fn start() -> Self {
        let state =
            ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
        let (address, task) = ah_cred_test_server::serve(
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            state.clone(),
        )
        .await
        .expect("serve the usage fixture");
        Self {
            state,
            url: format!("http://{address}"),
            task,
        }
    }

    fn calls(&self) -> u64 {
        self.state.usage_calls().get("anthropic").copied().unwrap_or(0)
    }

    /// Answer `/api/oauth/usage` with the fixture body, its resets moved so
    /// the windows are current (the stock body's resets are fixed dates,
    /// which a real clock passes): the 5-hour window to `five_hour_reset_ms`,
    /// the weekly windows to three days from now.
    ///
    /// The 5-hour reset must be the seeded proxy reading's (`seed_store`:
    /// `seeded_at_ms + 3 h`). The merge rule orders readings by window
    /// instance, `floor(reset_at / 5 h)`, before observation time, so a reset
    /// an hour earlier than the seeded one falls in the previous instance
    /// whenever a 5-hour boundary of the epoch lies between the two (one hour
    /// in five), and the older proxy reading then stays the latest.
    fn answer_with_current_windows(&self, five_hour_reset_ms: i64) {
        let mut body = ah_cred_test_server::usage::anthropic_usage_body();
        let five_hour_reset = chrono::DateTime::from_timestamp_millis(five_hour_reset_ms)
            .expect("a representable reset")
            .to_rfc3339();
        let in_three_days = (chrono::Utc::now() + chrono::Duration::days(3)).to_rfc3339();
        body["five_hour"]["resets_at"] = five_hour_reset.into();
        for key in ["seven_day", "seven_day_opus", "seven_day_sonnet"] {
            body[key]["resets_at"] = in_three_days.clone().into();
        }
        self.state
            .set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
                ah_cred_test_server::usage::UsageFixture::Anthropic,
                ah_cred_test_server::usage::UsageReply::json(body),
            ));
    }
}

impl Drop for UsageProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// `POST <url>` with `authorization` and an empty body.
async fn post_refresh(
    http: &reqwest::Client,
    url: &str,
    authorization: &str,
) -> (StatusCode, Value) {
    let (status, body, _) = read(
        http.post(url)
            .header(header::AUTHORIZATION, authorization)
            .send()
            .await
            .expect("request"),
    )
    .await;
    let json = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, json)
}

/// The next `refresh_finished` of `refresh_id` on `events`, after its
/// `refresh_started`.
async fn refresh_finished(events: &mut SseReader, refresh_id: &str, log: &mut FailureLog) -> Value {
    let mut started = false;
    loop {
        let frame = events
            .next_event(Duration::from_secs(30))
            .await
            .unwrap_or_else(|| panic!("no refresh_finished for {refresh_id}"));
        log.record(format_args!("{}", frame.raw));
        let data = || frame_json(&frame);
        match frame.event.as_deref() {
            Some("refresh_started") if data()["refresh_id"] == refresh_id => started = true,
            Some("refresh_finished") if data()["refresh_id"] == refresh_id => {
                assert!(started, "refresh_started precedes refresh_finished");
                return data();
            }
            _ => {}
        }
    }
}

/// With `refresh-enabled` off, a manual refresh over REST reaches the usage
/// fixture: `202 {refresh_id}`, then `refresh_started` and `refresh_finished`
/// on the event stream, and the account's windows are the provider's
/// (`provider_api`). A 429 with `Retry-After` backs the collector off, and a
/// refresh during the backoff answers `409 {reason: "backoff", until_ms}` and
/// calls nothing. An account no collector supports answers `409
/// no_collector`; the all-accounts POST lists every account it skipped with
/// its reason; a server with no scheduler answers `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_manual_refresh_over_rest() {
    let provider = UsageProvider::start().await;
    let server = start_server_with_refresh(&provider.url).await;
    let mut log = FailureLog::new("account_limits_api", "manual_refresh_over_rest");
    provider.answer_with_current_windows(server.seeded_at_ms + 3 * HOUR_MS);
    let http = client();
    let gui = format!("AhUiToken {}", server.gui_token());
    let mut events = SseReader::open(&http, &server.url("/events"), &gui).await;
    let snapshot = events.next_event(Duration::from_secs(10)).await.expect("snapshot");
    assert_eq!(snapshot.event.as_deref(), Some("snapshot"));

    // A refresh with unattended refresh off.
    let before = now_ms();
    let (status, accepted) =
        post_refresh(&http, &server.url("/claude%3Awork-a/refresh"), &gui).await;
    log.record(format_args!("first refresh: {status} {accepted}"));
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let refresh_id = accepted["refresh_id"].as_str().expect("refresh_id").to_string();
    assert_eq!(accepted["accounts"], serde_json::json!(["claude:work-a"]));
    let finished = refresh_finished(&mut events, &refresh_id, &mut log).await;
    assert_eq!(finished["account_id"], "claude:work-a");
    assert_eq!(finished["outcome"], "ok", "{finished}");
    assert_eq!(finished["collector"], "anthropic.oauth_usage");
    assert!(finished["windows"].as_u64().unwrap_or(0) >= 5, "{finished}");
    assert_eq!(provider.calls(), 1, "one call to the provider");

    let account = get_json(&http, &server.url("/claude%3Awork-a"), &gui).await;
    let five_hour = account["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|window| window["window_kind"] == "rolling_5h" && window["source"] == "provider_api")
        .unwrap_or_else(|| panic!("a provider_api 5-hour window: {account}"));
    assert_eq!(five_hour["used_percent"], 31.0);
    assert_eq!(five_hour["device_id"], REFRESH_DEVICE);
    assert!(five_hour["observed_at_ms"].as_i64().unwrap_or(0) >= before);
    let collector = account["collectors"]
        .as_array()
        .expect("collectors")
        .iter()
        .find(|collector| collector["collector"] == "anthropic.oauth_usage")
        .unwrap_or_else(|| panic!("the collector's row: {account}"));
    assert_eq!(collector["last_outcome"], "ok");
    // Milestone AL24: the production collector read the fixture's body
    // through its known variant, and the row says which.
    assert_eq!(collector["last_variant"], "v1");

    // The provider throttles: the refresh ends `throttled`, and backs off.
    provider
        .state
        .set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
            ah_cred_test_server::usage::UsageFixture::Anthropic,
            ah_cred_test_server::usage::UsageReply::throttled(300),
        ));
    let throttled_at = now_ms();
    let (status, accepted) =
        post_refresh(&http, &server.url("/claude%3Awork-a/refresh"), &gui).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let refresh_id = accepted["refresh_id"].as_str().expect("refresh_id").to_string();
    let finished = refresh_finished(&mut events, &refresh_id, &mut log).await;
    assert_eq!(finished["outcome"], "throttled", "{finished}");
    assert_eq!(
        provider.calls(),
        1,
        "the throttled call (counts reset by the script)"
    );

    // During the backoff: 409 with its end, and no call.
    let (status, refused) =
        post_refresh(&http, &server.url("/claude%3Awork-a/refresh"), &gui).await;
    log.record(format_args!("during backoff: {status} {refused}"));
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["reason"], "backoff");
    let until_ms = refused["until_ms"].as_i64().expect("until_ms");
    assert!(
        (throttled_at + 299_000..=now_ms() + 300_000).contains(&until_ms),
        "Retry-After 300 s from the throttled call: {until_ms}"
    );
    assert_eq!(provider.calls(), 1, "a refused refresh calls nothing");

    // No collector supports a Codex account yet (AL12b).
    let (status, refused) = post_refresh(&http, &server.url("/codex%3Awork-b/refresh"), &gui).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["reason"], "no_collector");
    let (status, _) = post_refresh(&http, &server.url("/claude%3Anobody/refresh"), &gui).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "an account not in the registry"
    );

    // All accounts: what cannot run now is listed with its reason.
    let (status, all) = post_refresh(&http, &server.url("/refresh"), &gui).await;
    log.record(format_args!("all: {status} {all}"));
    assert_eq!(status, StatusCode::ACCEPTED, "{all}");
    let skipped = |account_id: &str| {
        all["skipped"]
            .as_array()
            .expect("skipped")
            .iter()
            .find(|skipped| skipped["account_id"] == account_id)
            .cloned()
            .unwrap_or_else(|| panic!("{account_id} skipped: {all}"))
    };
    assert_eq!(skipped("claude:work-a")["reason"], "backoff");
    assert_eq!(skipped("claude:work-a")["until_ms"], until_ms);
    assert_eq!(skipped("codex:work-b")["reason"], "no_collector");
    assert_eq!(skipped("gemini:api-key")["reason"], "no_collector");
    assert_eq!(skipped("codex:quiet")["reason"], "credential_unavailable");
    assert_eq!(skipped("codex:quiet")["detail"], "credential_missing");
    let accounts: Vec<&str> = all["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!accounts.contains(&"claude:work-a"), "{all}");
    let refresh_id = all["refresh_id"].as_str().expect("refresh_id").to_string();
    for account_id in &accounts {
        // Each account the POST started finishes on the stream.
        let finished = refresh_finished(&mut events, &refresh_id, &mut log).await;
        assert!(accounts.contains(&finished["account_id"].as_str().unwrap_or("")));
        log.record(format_args!("{account_id}: {finished}"));
    }

    // A server runs no scheduler: 503.
    let plain = start_server(None).await;
    let gui = format!("AhUiToken {}", plain.gui_token());
    let (status, _) = post_refresh(&http, &plain.url("/claude%3Awork-a/refresh"), &gui).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = post_refresh(&http, &plain.url("/refresh"), &gui).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

/// The refresh POSTs' cookie rule (spec § Open Questions 1, Option A behind
/// `OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS`): the WebUI cookie is
/// accepted with `Sec-Fetch-Site: same-origin` and `X-AH-Requested-With:
/// webui`, and refused without either; a GUI token is accepted; the cookie
/// still cannot post to any other data endpoint route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_refresh_post_cookie_rule() {
    let provider = UsageProvider::start().await;
    let server = start_server_with_refresh(&provider.url).await;
    let mut log = FailureLog::new("account_limits_api", "refresh_post_cookie_rule");
    let http = client();
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("login code");
    let secret = server
        .ui_auth
        .exchange_login_code(&code)
        .await
        .expect("exchange")
        .expect("a WebUI session")
        .0;
    let cookie = format!("ah_ui_session={secret}");
    let url = server.url("/codex%3Awork-b/refresh");

    let attempt = |site: Option<&'static str>, requested_with: Option<&'static str>| {
        let mut request = http.post(&url).header(header::COOKIE, &cookie);
        if let Some(site) = site {
            request = request.header("sec-fetch-site", site);
        }
        if let Some(value) = requested_with {
            request = request.header("x-ah-requested-with", value);
        }
        request
    };
    // Accepted: the refresh is decided (Codex has no collector: 409), which
    // proves the request got past authentication.
    let (status, body, _) =
        read(attempt(Some("same-origin"), Some("webui")).send().await.expect("request")).await;
    log.record(format_args!("cookie with both: {status} {body}"));
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    for (site, requested_with, what) in [
        (Some("same-origin"), None, "without X-AH-Requested-With"),
        (None, Some("webui"), "without Sec-Fetch-Site"),
        (
            Some("same-site"),
            Some("webui"),
            "from another loopback origin",
        ),
        (Some("cross-site"), Some("webui"), "from another site"),
        (
            Some("same-origin"),
            Some("other"),
            "with another X-AH-Requested-With",
        ),
    ] {
        let (status, body, problem) =
            read(attempt(site, requested_with).send().await.expect("request")).await;
        log.record(format_args!("cookie {what}: {status} {body}"));
        // A request the browser marks cross-site or same-site is refused
        // before the route by the server's Origin check (`403`;
        // specs/REST-Service/API.md § Security and Tenancy); the others by
        // the route's cookie rule.
        let (want_status, want_problem) = if matches!(site, Some("same-site" | "cross-site")) {
            (
                StatusCode::FORBIDDEN,
                "https://docs.agent-harbor.dev/errors/cross-origin-request",
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                "https://docs.example.com/errors/data-auth-required",
            )
        };
        assert_eq!(status, want_status, "cookie {what}: {body}");
        assert_eq!(problem.as_deref(), Some(want_problem), "{what}");
    }
    // The all-accounts route follows the same rule.
    let (status, body, _) = read(
        http.post(server.url("/refresh"))
            .header(header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-origin")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "all accounts without the header: {body}"
    );
    let (status, body, _) = read(
        http.post(server.url("/refresh"))
            .header(header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-origin")
            .header("x-ah-requested-with", "webui")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "all accounts with both: {body}"
    );

    // The GUI token needs neither header.
    let gui = format!("AhUiToken {}", server.gui_token());
    let (status, body) = post_refresh(&http, &url, &gui).await;
    assert_eq!(status, StatusCode::CONFLICT, "GUI token: {body}");

    // The rule opens the refresh routes only: the ingest still refuses the
    // cookie with both headers.
    let (status, body, _) = read(
        http.post(server.url("/observations:batch"))
            .header(header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-origin")
            .header("x-ah-requested-with", "webui")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{\"observations\": []}")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert!(
        matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "the ingest refuses the cookie: {status} {body}"
    );
}

/// Milestone AL23 (spec § Collector health, "Fallback exercise"): two
/// disagreements of an exercised fallback leave its state plain; the third
/// makes `collectors[]` carry `disagrees_with` and the CLI single-account
/// view name the primary collector; an agreement clears it.
///
/// The server's registry account `claude:work-a` is refreshed by the
/// production scheduler and Anthropic usage collector against
/// `ah-cred-test-server`, writing the server's own database; its fallback is
/// the scripted agent-screen collector of `common/exercise_fixtures.rs`
/// (justified there: the real collector starts the AL19 fixture agent behind
/// the capture proxy, which this crate does not build).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_three_consecutive_disagreements_surface_on_the_dashboard() {
    use ah_rest_server::account_limits::scheduler::{ManualClock, SeededExerciseDraw};
    use exercise_fixtures::{FallbackScreen, ScriptedFallback, UsageProvider};

    // The account whose login may read the usage endpoint (`user:profile`).
    const ACCOUNT: &str = "claude:work-a";
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "three_consecutive_disagreements");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    // A day ahead of the seeded proxy readings, so that they are not fresh
    // and the primary is called (rule 5).
    let base = (now_ms() / MINUTE_MS) * MINUTE_MS + DAY_MS;
    let session_reset = base + 3 * HOUR_MS + 17 * MINUTE_MS;
    let week_reset = base + 4 * DAY_MS;
    let provider = UsageProvider::start().await;
    provider.answer(62.0, 55.0, session_reset, week_reset);
    let screen = |session: f64| FallbackScreen::Usage {
        session,
        week: 55.0,
        session_reset_ms: session_reset,
        week_reset_ms: week_reset,
    };
    let fallback = Arc::new(ScriptedFallback::new(
        "agent_screen",
        ah_account_limits::CollectorRank::AgentScreen,
        ACCOUNT,
        screen(80.0),
    ));
    let mut settings = AccountLimitsSettings {
        refresh_enabled: true,
        agent_screen_enabled: true,
        ..AccountLimitsSettings::default()
    };
    settings.fallback_exercise.ratio = 1.0;
    let clock = Arc::new(ManualClock::new(base));
    let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
        database: Arc::clone(&server.server_db),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: REFRESH_DEVICE.to_string(),
        settings: Arc::new(move || Ok(settings.clone())),
        accounts: Arc::new(RegistryAccountSource::new(server.credentials.clone())),
        sessions: Arc::new(DatabaseSessionActivity::new(
            Arc::clone(&server.server_db),
            DEFAULT_TENANT_ID,
        )),
        collectors: vec![
            Arc::new(AnthropicOauthUsageCollector::with_base_url(&provider.url)),
            fallback.clone(),
        ],
        clock: clock.clone(),
        jitter: Arc::new(FixedJitter(0.0)),
    })
    .with_exercise_draw(Arc::new(SeededExerciseDraw::new(23)));
    let store = AccountLimitStore::for_database(&server.server_db);
    // One scheduled refresh of the account: the clock moved to the primary's
    // due time, then a tick.
    let refresh = || async {
        if let Some(due) = store
            .collector_state(DEFAULT_TENANT_ID, ACCOUNT, "anthropic.oauth_usage")
            .await
            .expect("read the primary's state")
            .and_then(|row| row.next_due_at_ms)
        {
            clock.set(due.max(clock.now_ms()));
        }
        let report = scheduler.tick().await;
        let states = store.collector_states(DEFAULT_TENANT_ID).await.expect("states");
        assert_eq!(report.exercises, 1, "{report:?} {states:#?}");
    };
    use ah_rest_server::account_limits::scheduler::SchedulerClock as _;
    // The fallback's row of `collectors[]` over REST, and the CLI's
    // single-account view of the same list.
    let observe = || async {
        let list = get_json(&http, &server.url(""), &auth).await;
        let account = find(&list, ACCOUNT).clone();
        let row = account["collectors"]
            .as_array()
            .expect("collectors")
            .iter()
            .find(|row| row["collector"] == "agent_screen")
            .cloned()
            .expect("the fallback's row");
        let mut typed: ah_rest_api_contract::AccountLimitsList =
            serde_json::from_value(list).expect("the list's contract type");
        typed.accounts.retain(|candidate| candidate.account_id == ACCOUNT);
        let view = ah_cli::credentials::status::render_view(
            &typed,
            false,
            &ah_cli::credentials::status::HeldCells::default(),
            true,
        );
        (row, view)
    };
    let names_primary = |view: &str| {
        view.lines().any(|line| {
            let line = line.trim();
            line.starts_with("disagrees with") && line.ends_with("anthropic.oauth_usage")
        })
    };

    for exercise in 1..=2 {
        refresh().await;
        let (row, view) = observe().await;
        log.record(format_args!("exercise {exercise}: {row:#}\n{view}"));
        assert_eq!(row["last_outcome"], "ok", "{row}");
        assert_eq!(row["last_exercise_outcome"], "disagree", "{row}");
        assert!(row["last_exercise_at_ms"].is_i64(), "{row}");
        assert!(
            row.get("disagrees_with").is_none(),
            "plain after {exercise}: {row}"
        );
        assert!(!names_primary(&view), "{view}");
        assert!(view.contains("last exercise"), "{view}");
    }
    refresh().await;
    let (row, view) = observe().await;
    log.record(format_args!("exercise 3: {row:#}\n{view}"));
    assert_eq!(row["disagrees_with"], "anthropic.oauth_usage", "{row}");
    assert!(names_primary(&view), "the CLI names the primary:\n{view}");

    // An agreement clears it.
    fallback.show(screen(62.0));
    refresh().await;
    let (row, view) = observe().await;
    log.record(format_args!("agreement: {row:#}\n{view}"));
    assert_eq!(row["last_exercise_outcome"], "agree", "{row}");
    assert!(
        row.get("disagrees_with").is_none(),
        "an agreement clears it: {row}"
    );
    assert!(!names_primary(&view), "{view}");
    assert_eq!(fallback.launches(), 4);

    // The TypeScript client declares the fields.
    let types = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../js-libs/rest-client/src/types.ts"),
    )
    .expect("read the TypeScript client's types");
    for field in [
        "last_exercise_outcome?: string | null;",
        "last_exercise_at_ms?: number | null;",
        "disagrees_with?: string | null;",
    ] {
        assert!(
            types.contains(field),
            "the TypeScript type declares {field}"
        );
    }
}

/// Milestone AL17 review: an enrolled executor's observations are stored
/// under `executor:<executor id>`, never under the bare id. A named REST
/// client binds the device id its `X-AH-Device-Id` header names on first use
/// (AL16), and an executor id may be a well-formed REST device id (lowercase
/// hex); stored under the bare id, the executor and a client that bound that
/// id first would share one device: one numbering (the executor's first
/// report is refused `local_seq_conflict`), one skew estimate, and rows the
/// dashboard attributes to the same device. The prefix is not a REST device
/// id, so no client can bind it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_executor_and_a_named_key_naming_the_same_id_are_two_devices() {
    const KEY: &str = "al17-invented-named-key-c-58a1";
    // An executor id that is also a well-formed REST device id.
    const SHARED_ID: &str = "a17000000000000000000000000000cc";
    let keys =
        ah_rest_server::auth::NamedApiKeys::new([("workstation-c".to_string(), KEY.to_string())])
            .expect("named keys");
    let server = start_server_full(Some(API_KEY), None, None, Some(keys), None).await;
    let now = now_ms();
    let post = |body| {
        let request = client()
            .post(server.url("/observations:batch"))
            .header(header::AUTHORIZATION, format!("ApiKey {KEY}"))
            .header(
                ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER,
                SHARED_ID,
            )
            .json(&body);
        async move { read(request.send().await.expect("post a batch")).await }
    };

    // The REST client binds the id first and stores its observation 1.
    let (status, body, _) = post(batch(
        now,
        vec![upload("claude:work-a", 1, now - 2_000, 11.0)],
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The executor of the same id reports its own observation 1.
    let report = ah_executor_control_proto::ReportAccountLimitObservations {
        executor_id: SHARED_ID.to_string(),
        batch: serde_json::to_value(batch(
            now,
            vec![upload("claude:work-a", 1, now - 1_000, 22.0)],
        ))
        .expect("encode"),
    };
    let reported = ah_rest_server::enrollment::account_limits::report_executor_observations(
        Some(&server.proxy_db),
        SHARED_ID,
        DEFAULT_TENANT_ID,
        &report,
    )
    .await
    .expect("the executor's observation is its own device's");
    assert_eq!(reported.acked_through_seq, 1);

    let store = AccountLimitStore::new(server.proxy_db.pool());
    let executor_device = format!("executor:{SHARED_ID}");
    for (device, seq) in [(SHARED_ID, 1), (executor_device.as_str(), 1)] {
        let progress = store
            .device_ingest_progress(DEFAULT_TENANT_ID, device)
            .await
            .expect("read")
            .unwrap_or_else(|| panic!("{device}: progress"));
        assert_eq!(progress.last_ingested_local_seq, seq, "{device}");
    }
    let rows: Vec<(String, Option<f64>)> = store
        .history(
            DEFAULT_TENANT_ID,
            ah_local_db::WindowKey {
                account_id: "claude:work-a",
                window_kind: ah_account_limits::WindowKind::Rolling5h,
                scope: "",
            },
            None,
            1_000,
        )
        .await
        .expect("history")
        .into_iter()
        .filter(|row| row.observation.values.observed_at_ms >= now - 60_000)
        .map(|row| {
            (
                row.observation.values.device_id,
                row.observation.values.used_percent,
            )
        })
        .collect();
    assert!(
        rows.contains(&(SHARED_ID.to_string(), Some(11.0))),
        "{rows:?}"
    );
    assert!(
        rows.contains(&(executor_device.clone(), Some(22.0))),
        "{rows:?}"
    );
    assert_eq!(rows.len(), 2, "{rows:?}");

    // The client posts on under its own numbering, untouched by the executor.
    let (status, body, _) = post(batch(now, vec![upload("claude:work-a", 2, now, 12.0)])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack(&body).acked_through_seq, 2);
}

// ---------------------------------------------------------------------------
// The history route (milestone AL18)
// ---------------------------------------------------------------------------

/// `GET` of `route` with `authorization`, as `(status, body, problem type)`.
async fn get_with(
    http: &reqwest::Client,
    url: &str,
    authorization: Option<&str>,
) -> (StatusCode, String, Option<String>) {
    let mut request = http.get(url);
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    read(request.send().await.expect("request")).await
}

/// The observation times of a history answer, in order.
fn history_times(history: &Value) -> Vec<i64> {
    history["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["observed_at_ms"].as_i64().expect("observed_at_ms"))
        .collect()
}

/// `GET /api/v1/account-limits/{account_id}/history` (milestone AL18) against
/// the real server: it answers the stored rows of one window oldest first,
/// the newest `limit` of them with `truncated` (and the older page through
/// `until_ms`), narrowed by `since_ms`; it refuses a `limit` above 5000 (and
/// 0), a missing or unknown `window_kind` and an empty range with `400`, an
/// account the registry does not hold (one removed from it included) with
/// `404`, and a caller without a data credential or grant like the other
/// reads; and no answer carries a byte of a stored credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limit_history_route_bounds_validates_and_authorizes() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "history_route");
    let http = client();
    let now = server.seeded_at_ms;
    // Five more weekly readings of claude:work-a, each a different share, so
    // each is appended (the seed holds one, two hours old).
    let mut expected = vec![now - 2 * HOUR_MS];
    for step in 1..=5 {
        let at = now - 2 * HOUR_MS + step * 15 * MINUTE_MS;
        expected.push(at);
        record(
            &server.proxy_db,
            WindowSpec {
                account_id: "claude:work-a",
                agent: "claude",
                provider: LimitProvider::Anthropic,
                kind: WindowKind::Weekly,
                status: WindowStatus::Warning,
                used_percent: Some(80.0 + step as f64),
                reset_at_ms: Some(now + DAY_MS),
                observed_at_ms: at,
            },
        )
        .await;
    }
    let gui = format!("AhUiToken {}", server.gui_token());
    let history = |query: &str| server.url(&format!("/claude%3Awork-a/history?{query}"));

    let all = get_json(&http, &history("window_kind=weekly"), &gui).await;
    log.record(format_args!("all: {all}"));
    assert_eq!(history_times(&all), expected, "every row, oldest first");
    assert_eq!(all["account_id"], "claude:work-a");
    assert_eq!(all["window_kind"], "weekly");
    assert_eq!(all["scope"], "");
    assert_eq!(all["limit"], 1000, "the default limit");
    assert_eq!(all["truncated"], false);
    let first = &all["rows"][0];
    assert_eq!(first["status"], "limited", "rows are stored readings");
    assert_eq!(first["used_percent"], 100.0);
    assert_eq!(first["source"], "proxy_header");
    assert_eq!(first["source_detail"], "anthropic-ratelimit-unified");
    assert_eq!(first["device_id"], PROXY_DEVICE);
    assert_eq!(first["future_skew"], false);
    assert_no_secret("history", &all.to_string());

    let newest = get_json(&http, &history("window_kind=weekly&limit=2"), &gui).await;
    assert_eq!(
        history_times(&newest),
        expected[4..],
        "the newest two, oldest first"
    );
    assert_eq!(newest["truncated"], true, "older rows were left out");
    // The older page from the first row's time and id (the AL18 review: a
    // bound of the millisecond alone would skip a row sharing it).
    let older = get_json(
        &http,
        &history(&format!(
            "window_kind=weekly&limit=5000&until_ms={}&before_observation_id={}",
            expected[4],
            newest["rows"][0]["observation_id"].as_str().expect("observation_id"),
        )),
        &gui,
    )
    .await;
    assert_eq!(history_times(&older), expected[..4], "the older page");
    assert_eq!(older["truncated"], false);
    let since = get_json(
        &http,
        &history(&format!("window_kind=weekly&since_ms={}", expected[3])),
        &gui,
    )
    .await;
    assert_eq!(
        history_times(&since),
        expected[3..],
        "since_ms is inclusive"
    );
    let five_hour = get_json(&http, &history("window_kind=rolling_5h"), &gui).await;
    assert_eq!(
        five_hour["rows"].as_array().expect("rows").len(),
        1,
        "one window only"
    );
    let scoped = get_json(&http, &history("window_kind=weekly&scope=opus"), &gui).await;
    assert!(
        scoped["rows"].as_array().expect("rows").is_empty(),
        "another scope's rows"
    );

    for (query, why) in [
        ("window_kind=weekly&limit=5001", "a limit above 5000"),
        ("window_kind=weekly&limit=0", "a limit of 0"),
        ("limit=10", "no window_kind"),
        ("window_kind=fortnightly", "an unknown window_kind"),
        (
            "window_kind=weekly&since_ms=10&until_ms=10",
            "an empty range",
        ),
        (
            "window_kind=weekly&before_observation_id=01JAAAAAAAAAAAAAAAAAAAAAAA",
            "an observation id without until_ms",
        ),
        (
            "window_kind=weekly&until_ms=10&before_observation_id=not-an-id",
            "a malformed observation id",
        ),
    ] {
        let (status, body, _) = get_with(&http, &history(query), Some(&gui)).await;
        log.record(format_args!("{why}: {status} {body}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}: {body}");
        assert!(!body.contains("\"rows\""), "{why}: no rows in a refusal");
    }
    let (_, body, _) = get_with(&http, &history("window_kind=weekly&limit=5001"), Some(&gui)).await;
    assert!(body.contains("5000"), "the refusal names the bound: {body}");

    for account in ["claude%3Anobody", "codex%3Aremoved"] {
        let (status, body, _) = get_with(
            &http,
            &server.url(&format!("/{account}/history?window_kind=rolling_5h")),
            Some(&gui),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{account}: {body}");
        assert!(!body.contains("rows"), "{account}: nothing of its history");
    }

    // The same authorization as the other reads.
    let (status, body, problem) = get_with(&http, &history("window_kind=weekly"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential: {body}");
    assert_eq!(
        problem.as_deref(),
        Some("https://docs.example.com/errors/data-auth-required")
    );
    assert!(!body.contains("observed_at_ms"), "no data in a refusal");
    let session = |sources: &[&str]| format!("AhSessionToken {}", server.session_token(sources));
    let (status, _, problem) = get_with(
        &http,
        &history("window_kind=weekly"),
        Some(&session(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE])),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a session token without the grant"
    );
    assert_eq!(
        problem.as_deref(),
        Some("https://docs.example.com/errors/data-source-not-granted")
    );
    let (status, _, _) = get_with(
        &http,
        &history("window_kind=weekly"),
        Some("AhUiToken al18-not-a-minted-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "an unminted GUI token");
    let granted = get_json(
        &http,
        &history("window_kind=weekly"),
        &session(&[ACCOUNT_LIMITS_SOURCE]),
    )
    .await;
    assert_eq!(
        history_times(&granted),
        expected,
        "a granted session token reads it"
    );
}

/// Milestone AL26 (spec § "The fallback chain of an active refresh", "The
/// record of a refresh"): an operator's refresh whose usage API answers 503
/// is served by the browser page, and the account's `last_refresh` and
/// `last_fallback` say so on every surface: the `refresh_recorded` event
/// that follows the refresh's `refresh_finished`, the one-account route, the
/// list and a new stream's `snapshot`. The record holds identifiers,
/// outcomes, codes, counts and times only. Negative controls: before any
/// refresh the fields are absent, and a server (no scheduler) never has
/// them.
///
/// The page is `common/exercise_fixtures.rs`'s `PageFallback` (justified
/// there: the real browser collector drives Chromium through `ah-cli`'s
/// automation host); the primary is the production usage collector against
/// `ah-cred-test-server`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_account_limits_rest_and_sse_carry_the_last_refresh_and_fallback() {
    use exercise_fixtures::PageFallback;

    const ACCOUNT: &str = "claude:work-a";
    let provider = UsageProvider::start().await;
    provider
        .state
        .set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
            ah_cred_test_server::usage::UsageFixture::Anthropic,
            ah_cred_test_server::usage::UsageReply {
                status: 503,
                ..ah_cred_test_server::usage::UsageReply::json(serde_json::json!({
                    "error": {"type": "overloaded_error", "message": "Fixture unavailable."}
                }))
            },
        ));
    let page = Arc::new(PageFallback::new(&[ACCOUNT]));
    let server = start_server_full(
        None,
        None,
        Some(RefreshSetup {
            provider_url: &provider.url,
            fallbacks: vec![page.clone()],
            settings: AccountLimitsSettings {
                browser_enabled: true,
                ..AccountLimitsSettings::default()
            },
        }),
        None,
        None,
    )
    .await;
    let mut log = FailureLog::new("account_limits_api", "last_refresh_and_fallback");
    let http = client();
    let gui = format!("AhUiToken {}", server.gui_token());

    // Negative control: no refresh ran yet.
    let before = get_json(&http, &server.url("/claude%3Awork-a"), &gui).await;
    assert!(before.get("last_refresh").is_none(), "{before}");
    assert!(before.get("last_fallback").is_none(), "{before}");

    let mut events = SseReader::open(&http, &server.url("/events"), &gui).await;
    let snapshot = events.next_event(Duration::from_secs(10)).await.expect("snapshot");
    assert_eq!(snapshot.event.as_deref(), Some("snapshot"));
    let (status, accepted) =
        post_refresh(&http, &server.url("/claude%3Awork-a/refresh"), &gui).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let refresh_id = accepted["refresh_id"].as_str().expect("refresh_id").to_string();
    let finished = refresh_finished(&mut events, &refresh_id, &mut log).await;
    assert_eq!(finished["outcome"], "ok", "{finished}");
    assert_eq!(finished["collector"], "browser_page", "{finished}");
    assert_eq!(page.launches(), 1);

    // The record follows its refresh's `refresh_finished`.
    let recorded = loop {
        let frame = events
            .next_event(Duration::from_secs(30))
            .await
            .expect("a refresh_recorded event");
        log.record(format_args!("{}", frame.raw));
        if frame.event.as_deref() == Some("refresh_recorded") {
            break frame_json(&frame);
        }
    };
    assert_eq!(recorded["account_id"], ACCOUNT);
    let last = &recorded["last_refresh"];
    assert_eq!(last["trigger"], "manual", "{last}");
    assert_eq!(last["served_by"], "browser_page");
    assert_eq!(last["source"], "browser_page");
    assert_eq!(last["outcome"], "ok");
    assert_eq!(last["fell_back"], true);
    assert_eq!(
        last["attempts"],
        serde_json::json!([
            {"collector": "anthropic.oauth_usage", "source": "provider_api",
             "outcome": "error", "error_code": "status_5xx", "called": true},
            {"collector": "browser_page", "source": "browser_page",
             "outcome": "ok", "called": true}
        ])
    );
    assert_eq!(recorded["last_fallback"], *last);
    // Identifiers, outcomes, codes, counts and times only.
    let mut keys: Vec<&str> =
        last.as_object().expect("an object").keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "attempts",
            "fell_back",
            "finished_at_ms",
            "outcome",
            "served_by",
            "source",
            "trigger",
            "windows"
        ]
    );

    let account = get_json(&http, &server.url("/claude%3Awork-a"), &gui).await;
    assert_eq!(account["last_refresh"], *last, "{account}");
    assert_eq!(account["last_fallback"], *last);
    let list = get_json(&http, &server.url(""), &gui).await;
    let listed = list["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|account| account["account_id"] == ACCOUNT)
        .expect("listed");
    assert_eq!(listed["last_refresh"], *last);
    let mut fresh = SseReader::open(&http, &server.url("/events"), &gui).await;
    let snapshot = fresh.next_event(Duration::from_secs(10)).await.expect("snapshot");
    let snapshot = frame_json(&snapshot);
    let in_snapshot = snapshot["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|account| account["account_id"] == ACCOUNT)
        .expect("in the snapshot");
    assert_eq!(in_snapshot["last_refresh"], *last);
    // Other accounts were not refreshed: no record.
    assert!(
        list["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .filter(|account| account["account_id"] != ACCOUNT)
            .all(|account| account.get("last_refresh").is_none()),
        "{list}"
    );

    // Negative control: a server runs no scheduler and has no record.
    let plain = start_server(None).await;
    let gui = format!("AhUiToken {}", plain.gui_token());
    let account = get_json(&http, &plain.url("/claude%3Awork-a"), &gui).await;
    assert!(account.get("last_refresh").is_none(), "{account}");
}

// ---------------------------------------------------------------------------
// A refresh in flight does not hold the list (AL25, review R1)
// ---------------------------------------------------------------------------

/// A usage-API collector whose calls are held open until the test releases
/// them, for every account the Anthropic usage collector does not serve.
/// No fixture server can hold a call open deterministically, so it stands
/// in for a provider usage API here only (the in-flight test of
/// `account_limits_auto_refresh.rs` uses the same gate).
struct HeldCollector {
    gate: tokio::sync::Semaphore,
    entered: tokio::sync::mpsc::UnboundedSender<String>,
}

#[async_trait::async_trait]
impl ah_account_limits::AccountLimitCollector for HeldCollector {
    fn id(&self) -> ah_account_limits::CollectorId {
        ah_account_limits::CollectorId("fixture.held")
    }
    fn rank(&self) -> ah_account_limits::CollectorRank {
        ah_account_limits::CollectorRank::ProviderApi
    }
    fn supports(&self, account: &ah_account_limits::AccountRef) -> bool {
        account.limit_provider != LimitProvider::Anthropic
    }
    fn host(&self, _account: &ah_account_limits::AccountRef) -> String {
        "held.example.com".into()
    }
    async fn collect(
        &self,
        account: &ah_account_limits::AccountRef,
        _ctx: &ah_account_limits::CollectContext,
    ) -> Result<ah_account_limits::CollectedLimits, ah_account_limits::CollectError> {
        let _ = self.entered.send(account.account_id.clone());
        let _permit = self
            .gate
            .acquire()
            .await
            .map_err(|_| ah_account_limits::CollectError::transport("closed"))?;
        Err(ah_account_limits::CollectError::transport("fixture"))
    }
}

/// While a stale-triggered refresh is held open, `GET /api/v1/account-limits`
/// answers at once and marks the account `refreshing` (trigger `stale`, the
/// collector, a start time); once the refresh ends, the mark is gone. The
/// list never waits for a refresh: REST serves the refresh in flight as the
/// account's `refreshing` (spec § Staleness-triggered refresh and the
/// setup-token probe, "In-flight refreshes").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_the_list_answers_at_once_while_a_stale_refresh_is_held_open() {
    let provider = UsageProvider::start().await;
    let (entered, mut entered_accounts) = tokio::sync::mpsc::unbounded_channel();
    let held = Arc::new(HeldCollector {
        gate: tokio::sync::Semaphore::new(0),
        entered,
    });
    let server = start_server_full(
        None,
        None,
        Some(RefreshSetup {
            provider_url: &provider.url,
            fallbacks: vec![held.clone()],
            settings: AccountLimitsSettings::default(),
        }),
        None,
        None,
    )
    .await;
    let mut log = FailureLog::new("account_limits_api", "list_while_refresh_held");
    let scheduler = server.scheduler.clone().expect("a scheduler is installed");
    let tick = tokio::spawn(async move { scheduler.tick().await });
    let account_id = tokio::time::timeout(Duration::from_secs(60), entered_accounts.recv())
        .await
        .expect("a stale account's refresh reaches the held collector")
        .expect("the collector is alive");
    log.record(format_args!("held: {account_id}"));

    let http = client();
    let gui = format!("AhUiToken {}", server.gui_token());
    // Generous: the refresh is held until released below, so a list that
    // waited for it would never answer within any bound.
    let started = std::time::Instant::now();
    let list = tokio::time::timeout(
        Duration::from_secs(30),
        get_json(&http, &server.url(""), &gui),
    )
    .await
    .expect("the list answers while the refresh is held open");
    log.record(format_args!("list after {:?}: {list:#}", started.elapsed()));
    let refreshing = &find(&list, &account_id)["refreshing"];
    assert_eq!(refreshing["trigger"], "stale", "{list}");
    assert_eq!(refreshing["collector"], "fixture.held", "{list}");
    assert!(
        refreshing["started_at_ms"].as_i64().is_some_and(|at| at >= server.seeded_at_ms),
        "{list}"
    );
    // A fresh account is not marked (negative control).
    assert!(
        find(&list, "codex:work-b").get("refreshing").is_none(),
        "{list}"
    );

    held.gate.add_permits(64);
    let report = tokio::time::timeout(Duration::from_secs(60), tick)
        .await
        .expect("the tick ends once released")
        .expect("no panic");
    log.record(format_args!("tick: {report:?}"));
    assert!(report.stale_calls >= 1, "{report:?}");
    let after = get_json(&http, &server.url(""), &gui).await;
    assert!(
        find(&after, &account_id).get("refreshing").is_none(),
        "the mark ends with the refresh: {after}"
    );
}

// ---------------------------------------------------------------------------
// Milestone AL39: who may push facts, a roster and a device status
// ---------------------------------------------------------------------------

/// A batch carrying the members of milestone AL39 (with one window, unless
/// `with_window` is false), for `account_id`, observed at `at`.
fn members_batch(
    account_id: &str,
    at: i64,
    local_seq: i64,
    facts: bool,
    roster: bool,
    status: bool,
    with_window: bool,
) -> ah_rest_api_contract::AccountLimitObservationsBatch {
    use ah_rest_api_contract::{
        AccountCredentialFactsUpload, AccountLimitCollector, AccountLimitsDeviceCollector,
        AccountLimitsDeviceStatus, AccountLimitsRoster, AccountLimitsRosterAccount,
    };
    let mut body = batch(
        at,
        if with_window {
            vec![upload(account_id, local_seq, at, 41.0)]
        } else {
            Vec::new()
        },
    );
    if facts {
        body.facts = vec![AccountCredentialFactsUpload {
            account_id: account_id.to_string(),
            observation_id: ObservationId::generate(at).as_str().to_string(),
            signed_in: "signed_in".to_string(),
            credential_kind: Some("long-lived-issued-token".to_string()),
            access_expires_at_ms: None,
            refresh_expires_at_ms: None,
            issued_token_expires_at_ms: Some(at + 300 * DAY_MS),
            session_expires_at_ms: None,
            plan_tier: Some("max".to_string()),
            last_verified_at_ms: None,
            last_verify_result: None,
            refresh_urgency: None,
            factors: Vec::new(),
            observed_at_ms: at,
            source: "credential_metadata".to_string(),
        }];
    }
    if roster {
        body.roster = Some(AccountLimitsRoster {
            accounts: vec![
                AccountLimitsRosterAccount {
                    account_id: account_id.to_string(),
                    agent: "claude".to_string(),
                    name: account_id
                        .split_once(':')
                        .map(|(_, name)| name)
                        .unwrap_or_default()
                        .to_string(),
                    created_at_ms: Some(at - DAY_MS),
                },
                AccountLimitsRosterAccount {
                    account_id: "claude:al39-roster-only".to_string(),
                    agent: "claude".to_string(),
                    name: "al39-roster-only".to_string(),
                    created_at_ms: Some(at - 2 * DAY_MS),
                },
            ],
        });
    }
    if status {
        body.device_status = Some(AccountLimitsDeviceStatus {
            collectors: vec![AccountLimitsDeviceCollector {
                account_id: account_id.to_string(),
                collector: AccountLimitCollector {
                    collector: "anthropic.oauth_usage".to_string(),
                    last_outcome: Some("ok".to_string()),
                    last_success_at_ms: Some(at),
                    next_due_at_ms: None,
                    backoff_until_ms: None,
                    refused_requests: Vec::new(),
                    last_variant: Some("v1".to_string()),
                    last_exercise_outcome: None,
                    last_exercise_at_ms: None,
                    disagrees_with: None,
                    // A device id in the payload is ignored: the hub takes
                    // the device from the credential.
                    device_id: Some("a39f0000000000000000000000000099".to_string()),
                },
            }],
            refreshing: Vec::new(),
            last_refresh: Vec::new(),
        });
    }
    body
}

/// What the store holds of `device`'s AL39 members and of the window
/// observed at `at`: (facts rows, roster, status, window rows).
async fn stored_members(
    db: &Database,
    device: &str,
    at: i64,
) -> (
    usize,
    Option<Vec<ah_local_db::DeviceRosterAccount>>,
    usize,
    usize,
) {
    let store = AccountLimitStore::new(db.pool());
    let facts = store
        .credential_facts(DEFAULT_TENANT_ID, None)
        .await
        .expect("facts")
        .iter()
        .filter(|facts| facts.device_id == device)
        .count();
    let roster = store.device_roster(DEFAULT_TENANT_ID, device).await.expect("roster");
    let statuses = store
        .device_statuses(DEFAULT_TENANT_ID, now_ms())
        .await
        .expect("statuses")
        .iter()
        .filter(|status| status.device_id == device)
        .count();
    let windows = store
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("windows")
        .iter()
        .filter(|row| row.values.observed_at_ms == at)
        .count();
    (facts, roster, statuses, windows)
}

/// AL39 (spec § "Authorization and scope", "Who may push what"): a proxy
/// service token's batch carrying credential facts, a roster or a device
/// status is `403` and stores nothing, its window neither; a named key's is
/// stored under the device its header binds, and the acknowledgement names
/// the members; a GUI token and the WebUI cookie are refused as for windows.
#[tokio::test]
#[serial_test::parallel(env)]
async fn e2e_al39_only_a_device_credential_pushes_roster_facts_and_status() {
    const KEY: &str = "al39-invented-named-key-c4d1";
    const DEVICE: &str = "a39d0000000000000000000000000004";
    let keys = ah_rest_server::auth::NamedApiKeys::new([(
        "workstation-al39".to_string(),
        KEY.to_string(),
    )])
    .expect("named keys");
    let server = start_server_full(Some(API_KEY), None, None, Some(keys), None).await;
    let http = client();
    let now = now_ms();

    // A proxy service token with `account-limits:write`: windows yes,
    // members no; each member alone is refused, and so is all of them.
    let (token, token_id) = service_token(&server.proxy_db, "account-limits:write").await;
    let proxy_device = format!("proxy:{token_id}");
    let proxy = format!("Bearer {token}");
    for (label, facts, roster, status) in [
        ("facts", true, false, false),
        ("roster", false, true, false),
        ("device_status", false, false, true),
        ("every member", true, true, true),
    ] {
        let at = now - 10_000;
        let body = members_batch("claude:work-a", at, 1, facts, roster, status, true);
        let (code, response, _) = post_batch(&server, &proxy, &body).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{label}: {response}");
        assert_eq!(
            stored_members(&server.proxy_db, &proxy_device, at).await,
            (0, None, 0, 0),
            "{label}: nothing of the batch is stored, its window neither"
        );
    }
    assert_eq!(history_rows_of(&server.proxy_db, &proxy_device).await, 0);
    // The same token's windows-only batch is stored: the refusal is about
    // the members, not the credential.
    let windows_only = members_batch("claude:work-a", now - 9_000, 1, false, false, false, true);
    let (code, response, _) = post_batch(&server, &proxy, &windows_only).await;
    assert_eq!(code, StatusCode::OK, "{response}");
    assert!(ack(&response).accepted.is_empty(), "{response}");
    assert_eq!(history_rows_of(&server.proxy_db, &proxy_device).await, 1);

    // A GUI token and the WebUI cookie: refused as a windows-only batch is.
    let members = members_batch("claude:work-a", now - 8_000, 2, true, true, true, true);
    let gui = format!("AhUiToken {}", server.gui_token());
    let (windows_code, _, _) = post_batch(&server, &gui, &windows_only).await;
    let (members_code, response, _) = post_batch(&server, &gui, &members).await;
    assert_eq!(windows_code, StatusCode::FORBIDDEN);
    assert_eq!(members_code, windows_code, "GUI token: {response}");
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("login code");
    let cookie = format!(
        "ah_ui_session={}",
        server
            .ui_auth
            .exchange_login_code(&code)
            .await
            .expect("exchange")
            .expect("a session")
            .0
    );
    let post_with_cookie = |body: ah_rest_api_contract::AccountLimitObservationsBatch| {
        let request = http
            .post(server.url("/observations:batch"))
            .header(header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-origin")
            .json(&body);
        async move { read(request.send().await.expect("post")).await }
    };
    let (windows_code, _, _) = post_with_cookie(windows_only.clone()).await;
    let (members_code, response, _) = post_with_cookie(members.clone()).await;
    assert!(
        matches!(
            windows_code,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "{windows_code}"
    );
    assert_eq!(members_code, windows_code, "cookie: {response}");
    assert_eq!(
        stored_members(&server.proxy_db, DEVICE, now - 8_000).await,
        (0, None, 0, 0)
    );

    // A named key with its device header: stored under that device.
    let at = now - 7_000;
    let body = members_batch("claude:work-a", at, 1, true, true, true, true);
    let (code, response, _) = read(
        http.post(server.url("/observations:batch"))
            .header(header::AUTHORIZATION, format!("ApiKey {KEY}"))
            .header(
                ah_rest_api_contract::ACCOUNT_LIMITS_DEVICE_ID_HEADER,
                DEVICE,
            )
            .json(&body)
            .send()
            .await
            .expect("post"),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{response}");
    assert_eq!(
        ack(&response).accepted,
        ["facts", "roster", "device_status"],
        "the acknowledgement names every member it stored"
    );
    let (facts, roster, statuses, _) = stored_members(&server.proxy_db, DEVICE, at).await;
    assert_eq!((facts, statuses), (1, 1));
    assert_eq!(
        roster
            .expect("the device's roster")
            .iter()
            .map(|account| account.account_id.as_str())
            .collect::<Vec<_>>(),
        ["claude:work-a", "claude:al39-roster-only"]
    );
    // The hub's list serves them, each with the device its header bound
    // (never the one the payload named).
    let list = get_json(&http, &server.url(""), &format!("ApiKey {API_KEY}")).await;
    let work_a = find(&list, "claude:work-a");
    assert!(
        work_a["credentials"]
            .as_array()
            .expect("credentials")
            .iter()
            .any(|facts| facts["device_id"] == DEVICE
                && facts["credential_kind"] == "long-lived-issued-token"),
        "{work_a}"
    );
    let collector = work_a["collectors"]
        .as_array()
        .expect("collectors")
        .iter()
        .find(|collector| collector["collector"] == "anthropic.oauth_usage")
        .expect("the pushed collector");
    assert_eq!(collector["device_id"], DEVICE, "{collector}");
    let roster_only = find(&list, "claude:al39-roster-only");
    assert_eq!(roster_only["windows"].as_array().map(Vec::len), Some(0));
    assert_eq!(roster_only["created_at_ms"], at - 2 * DAY_MS);
}

/// AL39 (spec § "Push: every collection point to the hub", "As implemented",
/// "What each sender may push"): a session token is the daemon's own
/// proxies' credential (sink (b)), which report windows only. Its batch
/// carrying credential facts, a roster or a device status is `403` and stores
/// nothing, its window neither, although the account is one its session's
/// ledger shows; the same token's windows-only batch is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_al39_a_session_token_pushes_no_members() {
    let server = start_server_with(None, Some(INGEST_DAEMON_DEVICE)).await;
    launch_on_work_a_and_fail_over_to_work_b(&server.proxy_db, &server.agent_session_id).await;
    let authorization = format!("AhSessionToken {}", server.session_token(&[]));
    let now = now_ms();
    for (label, facts, roster, status) in [
        ("facts", true, false, false),
        ("roster", false, true, false),
        ("device_status", false, false, true),
        ("every member", true, true, true),
    ] {
        let at = now - 10_000;
        let body = members_batch("claude:work-a", at, 1, facts, roster, status, true);
        let (code, response, _) = post_batch(&server, &authorization, &body).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{label}: {response}");
        // The daemon derives facts of its own registry under this same
        // device, so the pushed facts are told apart by their expiry.
        let (_, roster, statuses, windows) =
            stored_members(&server.proxy_db, INGEST_DAEMON_DEVICE, at).await;
        assert_eq!(
            (roster, statuses, windows),
            (None, 0, 0),
            "{label}: nothing of the batch is stored, its window neither"
        );
        let pushed_expiry = Some(at + 300 * DAY_MS);
        assert!(
            AccountLimitStore::new(server.proxy_db.pool())
                .credential_facts(DEFAULT_TENANT_ID, None)
                .await
                .expect("facts")
                .iter()
                .all(|facts| facts.issued_token_expires_at_ms != pushed_expiry),
            "{label}: the pushed facts are not stored"
        );
    }
    assert_eq!(
        history_rows_of(&server.proxy_db, INGEST_DAEMON_DEVICE).await,
        0
    );
    let windows_only = members_batch("claude:work-a", now - 9_000, 1, false, false, false, true);
    let (code, response, _) = post_batch(&server, &authorization, &windows_only).await;
    assert_eq!(code, StatusCode::OK, "{response}");
    assert!(ack(&response).accepted.is_empty(), "{response}");
    assert_eq!(
        history_rows_of(&server.proxy_db, INGEST_DAEMON_DEVICE).await,
        1
    );
}

/// Record a usage-API 5-hour-limit marker (milestone AL48) for `account_id`
/// from the proxy connection, observed at `observed_at_ms`.
async fn record_five_hour_marker(
    db: &Database,
    account_id: &str,
    verdict: &str,
    observed_at_ms: i64,
) {
    let account = ah_account_limits::headers::ObservedAccount {
        account_id: account_id.into(),
        agent: "claude".into(),
        limit_provider: LimitProvider::Anthropic,
    };
    let verdict = ah_account_limits::FiveHourVerdict::parse(verdict).expect("a verdict");
    let marker = ah_account_limits::five_hour_marker_observation(
        &account,
        ah_account_limits::FiveHourSignal::UsageApi,
        verdict,
        LimitSource::ProxyBody,
        Some("/api/oauth/usage".into()),
        PROXY_DEVICE,
        observed_at_ms,
    );
    AccountLimitStore::for_database(db)
        .record_observation(DEFAULT_TENANT_ID, &marker, None, now_ms())
        .await
        .expect("record the marker from the proxy connection");
}

/// Milestone AL48 over REST and SSE: a usage-API marker that says `absent`,
/// newer than claude:work-a's seeded 5-hour reading, makes the account's
/// served `five_hour_limit` absent and verified, with its evidence. The
/// superseded 5-hour window is left out of `windows`, `pacing` (on the weekly
/// window) and `limit_eta`, and the marker is never a served window. The
/// stream carries the change on a `window_updated`. A newer 5-hour reading
/// flips the state back to present. Accounts without evidence are `unknown`
/// (Claude) or carry no `five_hour_limit` at all (Codex).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_al48_an_absent_five_hour_limit_is_served_and_streamed() {
    let server = start_server(None).await;
    let mut log = FailureLog::new("account_limits_api", "al48_no_five_hour_limit");
    let http = client();
    let auth = format!("AhUiToken {}", server.gui_token());

    // Before: the seeded 5-hour window is present.
    let list = get_json(&http, &server.url(""), &auth).await;
    let work_a = find(&list, "claude:work-a");
    assert_eq!(work_a["five_hour_limit"]["state"], "present", "{work_a}");
    assert_eq!(
        work_a["five_hour_limit"]["evidence"]["signal"], "window",
        "{work_a}"
    );
    assert_eq!(window(work_a, "rolling_5h")["used_percent"], 42.5);
    let idle = find(&list, "claude:idle");
    assert_eq!(idle["five_hour_limit"]["state"], "unknown", "{idle}");
    assert_eq!(idle["five_hour_limit"]["reason"], "no_evidence", "{idle}");
    assert!(find(&list, "codex:work-b").get("five_hour_limit").is_none());
    assert!(find(&list, "codex:work-b").get("plan").is_none());
    assert_eq!(work_a["plan"]["tier"], "unknown", "{work_a}");

    let mut events = SseReader::open(&http, &server.url("/events"), &auth).await;
    let snapshot = events.next_event(Duration::from_secs(5)).await.expect("the snapshot");
    assert_eq!(snapshot.event.as_deref(), Some("snapshot"));

    // The usage API says the 5-hour limit is gone. Written through the
    // server's own handle from here on, as a daemon's own collector writes:
    // announced, so the next list read sees it (the list is served from an
    // in-memory view, Hub Hot-Path Performance R4, which sees another
    // process's write only within its 10 s safety net).
    let observed = now_ms();
    record_five_hour_marker(&server.server_db, "claude:work-a", "absent", observed).await;
    let update = loop {
        let frame = events
            .next_event(Duration::from_secs(5))
            .await
            .expect("an event for the marker");
        log.record(format_args!("event: {}", frame.raw));
        if frame.event.as_deref() == Some("window_updated") {
            let update = frame_json(&frame);
            if update["account_id"] == "claude:work-a" {
                break update;
            }
        }
    };
    assert_eq!(update["five_hour_limit"]["state"], "absent", "{update}");
    assert_ne!(
        update["window"]["window_kind"], "other",
        "a marker is never a window"
    );
    assert_ne!(update["window"]["window_kind"], "rolling_5h", "{update}");

    let list = get_json(&http, &server.url(""), &auth).await;
    log.record(format_args!("list: {list:#}"));
    let work_a = find(&list, "claude:work-a");
    let limit = &work_a["five_hour_limit"];
    assert_eq!(limit["state"], "absent", "{work_a}");
    assert_eq!(limit["verified"], true, "{work_a}");
    assert_eq!(limit["evidence"]["signal"], "usage_api", "{work_a}");
    assert_eq!(limit["evidence"]["verdict"], "absent", "{work_a}");
    assert_eq!(limit["evidence"]["source"], "proxy_body", "{work_a}");
    assert_eq!(limit["evidence"]["observed_at_ms"], observed, "{work_a}");
    let kinds: Vec<&str> = work_a["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .map(|window| window["window_kind"].as_str().expect("kind"))
        .collect();
    assert!(
        !kinds.contains(&"rolling_5h"),
        "the superseded window: {kinds:?}"
    );
    assert!(
        !kinds.contains(&"other"),
        "the marker is not a window: {kinds:?}"
    );
    assert_eq!(work_a["pacing"]["basis"], "weekly", "{work_a}");
    assert_eq!(work_a["pacing"]["depleted_window"], "weekly", "{work_a}");
    assert!(work_a["limit_eta"].get("rolling_5h").is_none(), "{work_a}");
    assert_eq!(
        work_a["limit_eta"]["weekly"]["state"], "limited",
        "{work_a}"
    );
    // Every other account is served as before AL48.
    assert!(find(&list, "codex:work-b")["pacing"].get("basis").is_none());
    let one = get_json(&http, &server.url("/claude%3Awork-a"), &auth).await;
    assert_eq!(one["five_hour_limit"]["state"], "absent", "{one}");

    // A newer 5-hour reading from the unified headers (Open Question 25:
    // they may keep coming on a verified account's responses) does not flip
    // the usage API's verdict: the state stays absent, the row superseded.
    let seeded = server.seeded_at_ms;
    let five_hour = |used_percent: f64, status: WindowStatus, observed_at_ms: i64| WindowSpec {
        account_id: "claude:work-a",
        agent: "claude",
        provider: LimitProvider::Anthropic,
        kind: WindowKind::Rolling5h,
        status,
        used_percent: Some(used_percent),
        reset_at_ms: Some(seeded + 3 * HOUR_MS),
        observed_at_ms,
    };
    record(
        &server.server_db,
        five_hour(10.0, WindowStatus::Ok, observed + 1_000),
    )
    .await;
    let list = get_json(&http, &server.url(""), &auth).await;
    let work_a = find(&list, "claude:work-a");
    assert_eq!(work_a["five_hour_limit"]["state"], "absent", "{work_a}");
    assert!(
        !work_a["windows"]
            .as_array()
            .expect("windows")
            .iter()
            .any(|window| window["window_kind"] == "rolling_5h"),
        "a header reading is still superseded: {work_a}"
    );

    // A newer 5-hour reading from another source (a page meter: the cap is
    // back): present again.
    let mut meter = window_observation(&five_hour(12.0, WindowStatus::Ok, observed + 2_000));
    meter.values.source = LimitSource::BrowserPage;
    meter.values.source_detail = Some("claude.ai/settings/usage".into());
    AccountLimitStore::for_database(&server.server_db)
        .record_observation(DEFAULT_TENANT_ID, &meter, None, now_ms())
        .await
        .expect("record the page's 5-hour meter");
    let list = get_json(&http, &server.url(""), &auth).await;
    let work_a = find(&list, "claude:work-a");
    assert_eq!(work_a["five_hour_limit"]["state"], "present", "{work_a}");
    assert_eq!(
        work_a["five_hour_limit"]["evidence"]["signal"], "window",
        "{work_a}"
    );
    assert_eq!(window(work_a, "rolling_5h")["used_percent"], 12.0);
    assert!(work_a["pacing"].get("basis").is_none(), "{work_a}");

    // Absent again, then a header reading that the 5-hour window is
    // limited: a limit that refuses requests exists, so present.
    record_five_hour_marker(
        &server.server_db,
        "claude:work-a",
        "absent",
        observed + 3_000,
    )
    .await;
    let list = get_json(&http, &server.url(""), &auth).await;
    assert_eq!(
        find(&list, "claude:work-a")["five_hour_limit"]["state"],
        "absent"
    );
    record(
        &server.server_db,
        five_hour(100.0, WindowStatus::Limited, observed + 4_000),
    )
    .await;
    let list = get_json(&http, &server.url(""), &auth).await;
    let work_a = find(&list, "claude:work-a");
    assert_eq!(work_a["five_hour_limit"]["state"], "present", "{work_a}");
    assert_eq!(window(work_a, "rolling_5h")["status"], "limited");
}
