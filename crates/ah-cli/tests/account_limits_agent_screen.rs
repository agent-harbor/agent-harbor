// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The fixture agents are started through shell-script fronts, and the
// collector itself is Unix-only (process groups, pseudo-terminals).
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! The agent-screen collector (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 3, active: the agents' own usage screens"; AL-AREQ11;
//! milestone AL19 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The daemon's collector (`ah_cli::daemon::agent_screen_collector`) runs
//! inside the daemon's production scheduler
//! (`ah_rest_server::account_limits::scheduler`) with the registry account
//! source, the SQLite daemon database and the real capture proxy
//! (`llm-api-proxy raw-tls-mitm-launch --collection-mode`), the real
//! pseudo-terminal and the real `vt100` emulator.
//!
//! # What is not real, and why
//!
//! - **The providers** are `ah-cred-test-server` on loopback HTTP, reached
//!   through the capture proxy's routes. Tests must not call real providers
//!   (real accounts are forbidden in CI, and the point is to count calls
//!   that must never happen); the fixture counts every call per endpoint:
//!   usage, inference and the token endpoints.
//! - **The agents** are `mock-agent-usage` (`crates/mock-agent`), started
//!   through a shell-script front named like the agent, as the operator's
//!   `PATH` would name it. Real agents need real logins, and their screens
//!   and startup calls change with every release; the fixture agent renders
//!   each agent's usage screen in the shape the parsers cite, makes the
//!   agent's own usage call through the proxy, and on request shows a
//!   sign-in or unknown screen, hangs, sends a prompt or refreshes its token
//!   at start, and logs the keys it receives. The real agents are driven
//!   only by `e2e_real_agents_read_their_screens_against_the_fixture_provider`,
//!   which is opt-in and skips with its reason otherwise.
//! - **The connect redirector** is the Node preload (which an agent that is
//!   not Node ignores); the fixture agent reaches the proxy through the
//!   `HTTPS_PROXY` collection mode always sets, so no native shim is needed.
//!   Its origin is a TEST-NET address that nothing dials.
//!
//! All accounts, credentials and markers are invented; nothing is read from
//! the host's own agent homes. The binaries `llm-api-proxy` and
//! `mock-agent-usage` must be built beside `ah` (`just test-rust-package
//! ah-cli` pre-builds both).
//!
//! @spec specs/Account-Limits-Dashboard.md

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectorOutcome, LimitSource,
    RefusedRequest, WindowKind,
};
use ah_cli::agent_launchers::CollectionCapturePlan;
use ah_cli::daemon::agent_screen_collector::{
    AGENT_SCREEN_COLLECTOR, AgentScreenCollector, FixedLaunches,
};
use ah_config_types::account_limits::{AccountLimitsCollectorKind, AccountLimitsSettings};
use ah_cred_test_server::usage::{
    ANTHROPIC_OAUTH_TOKEN_CALLS, GOOGLE_OAUTH_TOKEN_CALLS, OPENAI_OAUTH_TOKEN_CALLS, UsageFixture,
    UsageReply, UsageScript, gemini_load_code_assist_body,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::types::AccountRegistry;
use ah_credentials::{Account, AgentSoftware, CredentialsConfig};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database};
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, DatabaseSessionActivity, FixedJitter, ManualClock,
    ManualRefreshOutcome, RefreshRefusal, RegistryAccountSource, SchedulerDeps,
};
use serde_json::{Value, json};

const DEVICE: &str = "device-fixture-al19";
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

const CLAUDE_ACCESS: &str = "invented-claude-access-al19";
const CLAUDE_REFRESH: &str = "invented-claude-refresh-al19";
const CODEX_ACCESS: &str = "invented-codex-access-al19";
const CODEX_REFRESH: &str = "invented-codex-refresh-al19";
const GEMINI_ACCESS: &str = "ya29.invented-gemini-access-al19";
const GEMINI_REFRESH: &str = "1//invented-gemini-refresh-al19";

/// The hosts the capture proxy routes to the fixture provider: the agents'
/// usage and inference hosts and their token endpoints.
const PROVIDER_HOSTS: &[&str] = &[
    "api.anthropic.com",
    "console.anthropic.com",
    "chatgpt.com",
    "auth.openai.com",
    "cloudcode-pa.googleapis.com",
    "oauth2.googleapis.com",
];

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `now` to the minute plus `offset`: the screens print minutes.
fn on_the_minute(offset_ms: i64) -> i64 {
    (now_ms() / MINUTE_MS) * MINUTE_MS + offset_ms
}

fn iso(at_ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at_ms)
        .expect("a time")
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn sibling_binary(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_ah")).with_file_name(name);
    assert!(
        path.is_file(),
        "no {name} next to the ah binary ({}): run the test through `just test-rust-package \
         ah-cli`, or `cargo build -p llm-api-proxy -p mock-agent` first",
        path.display()
    );
    path
}

/// The directory the fixture agent writes its records to, which the test
/// reads back.
///
/// On macOS the agent may write only to the system temporary directories
/// and to its run's own home, working and capture directories (the AL19c
/// Seatbelt profile). The collector passes the agent no `TMPDIR`, so a real
/// agent's temporary files land in an allowed system directory. The test's
/// own temporary directory follows the test runner's `TMPDIR`, which can be
/// anywhere, such as a shared per-worktree root outside the system ones.
/// So on macOS the records go to a fresh directory under `/private/tmp`,
/// which the profile allows. Elsewhere they go to the usual temporary
/// directory.
fn fixture_record_dir() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix("al19-agent-records-");
    if cfg!(target_os = "macos") {
        builder.tempdir_in("/private/tmp")
    } else {
        builder.tempdir()
    }
    .expect("the fixture agent's record directory")
}

/// The fixture agent binary the fronts in `agents_dir` start.
///
/// On macOS the collected agent runs under collection mode's Seatbelt
/// profile (milestone AL19c), which lets it execute only from the system
/// directories and from its own program's directory: the front's. So the
/// fixture binary is linked (or copied) beside the fronts there, as a real
/// agent's executables sit beside its launcher. Elsewhere the built binary
/// is started where it is.
fn fixture_agent_binary(agents_dir: &Path) -> PathBuf {
    let built = sibling_binary("mock-agent-usage");
    if !cfg!(target_os = "macos") {
        return built;
    }
    let placed = agents_dir.join("mock-agent-usage");
    if !placed.is_file() {
        std::fs::hard_link(&built, &placed)
            .or_else(|_| std::fs::copy(&built, &placed).map(drop))
            .expect("place the fixture agent beside its fronts");
    }
    placed
}

/// The fixture provider and the readings it serves.
struct Provider {
    url: String,
    state: AppState,
    task: tokio::task::JoinHandle<()>,
    /// The resets the usage bodies state, by window.
    claude_session_reset_ms: i64,
    claude_week_reset_ms: i64,
    codex_primary_reset_ms: i64,
    codex_secondary_reset_ms: i64,
    gemini_pro_reset_ms: i64,
}

impl Provider {
    async fn start() -> Self {
        let state = AppState::new(ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        let claude_session_reset_ms = on_the_minute(3 * HOUR_MS + 17 * MINUTE_MS);
        let claude_week_reset_ms = on_the_minute(4 * 24 * HOUR_MS);
        let codex_primary_reset_ms = on_the_minute(2 * HOUR_MS);
        let codex_secondary_reset_ms = on_the_minute(3 * 24 * HOUR_MS);
        let gemini_pro_reset_ms = on_the_minute(2 * HOUR_MS + 30 * MINUTE_MS);
        state.set_usage_script(
            UsageScript::default()
                .with(
                    UsageFixture::Anthropic,
                    UsageReply::json(json!({
                        "five_hour": {"utilization": 37.0, "resets_at": iso(claude_session_reset_ms)},
                        "seven_day": {"utilization": 12.0, "resets_at": iso(claude_week_reset_ms)},
                        "seven_day_sonnet": {"utilization": 5.0, "resets_at": iso(claude_week_reset_ms)},
                        "organization_uuid": "fixture-org-al19-0001"
                    })),
                )
                .with(
                    UsageFixture::Chatgpt,
                    UsageReply::json(json!({
                        "plan_type": "pro",
                        "email": "screen-fixture-al19@example.com",
                        "rate_limit": {
                            "primary_window": {"used_percent": 23, "limit_window_seconds": 18000,
                                "reset_at": codex_primary_reset_ms / 1000},
                            "secondary_window": {"used_percent": 47, "limit_window_seconds": 604800,
                                "reset_at": codex_secondary_reset_ms / 1000}
                        },
                        "additional_rate_limits": []
                    })),
                )
                .with(
                    UsageFixture::GeminiLoadCodeAssist,
                    UsageReply::json(gemini_load_code_assist_body()),
                )
                .with(
                    UsageFixture::Gemini,
                    UsageReply::json(json!({"buckets": [
                        {"modelId": "gemini-2.5-pro", "tokenType": "REQUESTS",
                         "remainingFraction": 0.75, "resetTime": iso(gemini_pro_reset_ms)},
                        {"modelId": "gemini-2.5-flash", "tokenType": "REQUESTS",
                         "remainingFraction": 0.97, "resetTime": iso(gemini_pro_reset_ms)}
                    ]})),
                ),
        );
        Self {
            url: format!("http://{addr}"),
            state,
            task,
            claude_session_reset_ms,
            claude_week_reset_ms,
            codex_primary_reset_ms,
            codex_secondary_reset_ms,
            gemini_pro_reset_ms,
        }
    }

    fn usage_calls(&self, key: &str) -> u64 {
        self.state.usage_calls().get(key).copied().unwrap_or(0)
    }

    fn inference_calls(&self) -> u64 {
        self.state.inference_calls().values().sum()
    }

    fn token_calls(&self) -> u64 {
        [
            ANTHROPIC_OAUTH_TOKEN_CALLS,
            OPENAI_OAUTH_TOKEN_CALLS,
            GOOGLE_OAUTH_TOKEN_CALLS,
        ]
        .iter()
        .map(|key| self.usage_calls(key))
        .sum()
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The fixture agent's script (`crates/mock-agent/src/bin/mock-agent-usage.rs`).
#[derive(Debug, Clone, Default)]
struct AgentScript {
    screen: Option<&'static str>,
    prompt_at_startup: bool,
    refresh_at_startup: bool,
    /// Start a helper process and write its pid to [`World::helper_pid`].
    helper: bool,
}

/// One test's world: the provider, a registry of three invented accounts,
/// the fixture agents and the collector.
struct World {
    dir: tempfile::TempDir,
    /// Where the fixture agent writes what the test reads back (its key
    /// log, launch log, helper pid and the lock that proves it ran alone):
    /// see [`fixture_record_dir`].
    records: tempfile::TempDir,
    provider: Provider,
    registry: CredentialsConfig,
    scratch: PathBuf,
    agents_dir: PathBuf,
}

/// A failing test prints the fixture agents' call and launch logs: a
/// collector outcome of `Drift` says only that the screen was not a known
/// variant, and the call log shows whether the agent's usage call failed or
/// what its answer held. Neither log holds a credential.
impl Drop for World {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(self.records.path()) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".calls") || name.ends_with(".launch.json"))
            })
            .collect();
        paths.sort();
        for path in paths {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            eprintln!("--- fixture agent record {} ---\n{text}", path.display());
        }
    }
}

impl World {
    async fn new() -> Self {
        // The collector logs a drift's variant and error class (never the
        // screen's text) at `info`; a failing test shows them.
        static LOG_INIT: std::sync::Once = std::sync::Once::new();
        LOG_INIT.call_once(|| {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::new("ah_cli::daemon=info"))
                .with_test_writer()
                .try_init();
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let provider = Provider::start().await;
        let registry = CredentialsConfig {
            ah_home_override: Some(dir.path().join("ah-home")),
            ..CredentialsConfig::default()
        };
        let mut accounts = AccountRegistry::new();
        let claude = Account::new("work-a".to_string(), AgentSoftware::Claude);
        let codex = Account::new("work-b".to_string(), AgentSoftware::Codex);
        let gemini = Account::new("work-c".to_string(), AgentSoftware::Gemini);
        let setup_token = Account::new("work-s".to_string(), AgentSoftware::Claude);
        for account in [&claude, &codex, &gemini, &setup_token] {
            accounts.add_account(account.clone());
        }
        ah_credentials::storage::save_registry(&registry, &accounts)
            .await
            .expect("write the fixture registry");
        let world = Self {
            agents_dir: dir.path().join("agents"),
            scratch: dir.path().join("scratch"),
            dir,
            records: fixture_record_dir(),
            provider,
            registry,
        };
        world.write_claude_credential(now_ms() + HOUR_MS).await;
        world.write_codex_credential().await;
        world.write_gemini_credential().await;
        ah_credentials::storage::write_account_credentials(
            &world.registry,
            &setup_token,
            &json!({"CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-invented-setup-token-al19"}),
            None,
            None,
        )
        .await
        .expect("write the setup token");
        std::fs::create_dir_all(&world.agents_dir).expect("agents dir");
        for agent in ["claude", "codex", "gemini"] {
            world.script_agent(agent, AgentScript::default());
        }
        world
    }

    async fn write_claude_credential(&self, expires_at_ms: i64) {
        let account = Account::new("work-a".to_string(), AgentSoftware::Claude);
        ah_credentials::storage::write_account_credentials(
            &self.registry,
            &account,
            &json!({"claudeAiOauth": {
                "accessToken": CLAUDE_ACCESS,
                "refreshToken": CLAUDE_REFRESH,
                "expiresAt": expires_at_ms,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            }}),
            None,
            None,
        )
        .await
        .expect("write the Claude credential");
    }

    async fn write_codex_credential(&self) {
        let account = Account::new("work-b".to_string(), AgentSoftware::Codex);
        ah_credentials::storage::write_account_credentials(
            &self.registry,
            &account,
            &json!({"auth_mode": "chatgpt", "tokens": {
                "access_token": CODEX_ACCESS,
                "refresh_token": CODEX_REFRESH,
                "account_id": "account-fixture-al19-0002",
                "id_token": "not-a-jwt"
            }}),
            None,
            None,
        )
        .await
        .expect("write the Codex credential");
    }

    async fn write_gemini_credential(&self) {
        let account = Account::new("work-c".to_string(), AgentSoftware::Gemini);
        ah_credentials::storage::write_account_credentials(
            &self.registry,
            &account,
            &json!({"oauth_creds.json": {
                "access_token": GEMINI_ACCESS,
                "refresh_token": GEMINI_REFRESH,
                "token_type": "Bearer",
                "expiry_date": now_ms() + HOUR_MS
            }}),
            None,
            None,
        )
        .await
        .expect("write the Gemini credential");
    }

    fn keylog(&self, agent: &str) -> PathBuf {
        self.records.path().join(format!("{agent}.keys"))
    }

    fn launch_log(&self, agent: &str) -> PathBuf {
        self.records.path().join(format!("{agent}.launch.json"))
    }

    fn helper_pid(&self, agent: &str) -> PathBuf {
        self.records.path().join(format!("{agent}.helper.pid"))
    }

    fn call_log(&self, agent: &str) -> PathBuf {
        self.records.path().join(format!("{agent}.calls"))
    }

    /// (Re)write the front `agents/<agent>` that starts the fixture agent
    /// with `script`.
    fn script_agent(&self, agent: &str, script: AgentScript) {
        let script_path = self.dir.path().join(format!("{agent}.script.json"));
        let mut body = json!({
            "keylog": self.keylog(agent),
            "launch_log": self.launch_log(agent),
            "alone_lock": self.records.path().join("agents.lock"),
            "call_log": self.call_log(agent),
            "prompt_at_startup": script.prompt_at_startup,
            "refresh_at_startup": script.refresh_at_startup,
        });
        if let Some(screen) = script.screen {
            body["screen"] = json!(screen);
        }
        if script.helper {
            body["helper_pid_file"] = json!(self.helper_pid(agent));
        }
        std::fs::write(&script_path, body.to_string()).expect("write the agent script");
        let front = self.agents_dir.join(agent);
        let text = format!(
            "#!/bin/sh\nexec {} --flavor {agent} --script {} -- \"$@\"\n",
            fixture_agent_binary(&self.agents_dir).display(),
            script_path.display()
        );
        ah_test_process_tree::write_executable(&front, text).expect("write the agent front");
        let _ = std::fs::remove_file(self.keylog(agent));
        let _ = std::fs::remove_file(self.launch_log(agent));
        let _ = std::fs::remove_file(self.helper_pid(agent));
        let _ = std::fs::remove_file(self.call_log(agent));
    }

    fn plan(&self) -> CollectionCapturePlan {
        CollectionCapturePlan {
            proxy: sibling_binary("llm-api-proxy"),
            routes: PROVIDER_HOSTS
                .iter()
                .map(|host| format!("{host}={}", self.provider.url))
                .collect(),
            // TEST-NET-1 (RFC 5737): nothing dials it.
            origins: vec!["192.0.2.19:443".parse().expect("origin")],
            node_connect_shim: Some(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/ah_node_connect_redirect.cjs"),
            ),
            native_shim: None,
        }
    }

    fn launches(&self) -> FixedLaunches {
        let mut launches = FixedLaunches::default();
        for (agent, name) in [
            (AgentSoftware::Claude, "claude"),
            (AgentSoftware::Codex, "codex"),
            (AgentSoftware::Gemini, "gemini"),
        ] {
            launches.binaries.insert(agent, self.agents_dir.join(name));
            launches.plans.insert(agent, self.plan());
        }
        launches
    }

    fn collector(&self) -> Arc<AgentScreenCollector> {
        Arc::new(
            AgentScreenCollector::new(self.registry.clone(), Arc::new(self.launches()))
                .with_scratch_root(&self.scratch),
        )
    }

    async fn reference(&self, agent: AgentSoftware, name: &str) -> AccountRef {
        let account = Account::new(name.to_string(), agent);
        ah_credentials::account_limits::account_ref_for(&self.registry, &account)
            .await
            .expect("a reference")
    }

    /// The throwaway directories left under the scratch root.
    fn scratch_left(&self) -> usize {
        std::fs::read_dir(&self.scratch).map(|entries| entries.count()).unwrap_or(0)
    }
}

/// The daemon's scheduler over `world`'s registry with `collector` as its
/// only collector, a manual clock and `settings`.
struct Daemon {
    database: Arc<Database>,
    scheduler: AccountLimitsScheduler,
    clock: Arc<ManualClock>,
}

impl Daemon {
    async fn start(
        world: &World,
        collector: Arc<AgentScreenCollector>,
        settings: AccountLimitsSettings,
    ) -> Self {
        let database = Arc::new(
            Database::open_sqlite_path(
                &world.dir.path().join("daemon.sqlite"),
                &Default::default(),
            )
            .await
            .expect("open the daemon database"),
        );
        let clock = Arc::new(ManualClock::new(now_ms()));
        let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
            database: database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.to_string(),
            settings: Arc::new(move || Ok(settings.clone())),
            accounts: Arc::new(RegistryAccountSource::new(world.registry.clone())),
            sessions: Arc::new(DatabaseSessionActivity::new(
                database.clone(),
                DEFAULT_TENANT_ID,
            )),
            collectors: vec![collector],
            clock: clock.clone(),
            jitter: Arc::new(FixedJitter(0.0)),
        });
        Self {
            database,
            scheduler,
            clock,
        }
    }

    fn store(&self) -> AccountLimitStore<'_> {
        AccountLimitStore::for_database(&self.database)
    }

    async fn windows(&self, account_id: &str) -> Vec<ah_account_limits::WindowValues> {
        self.store()
            .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
            .await
            .expect("latest windows")
            .into_iter()
            .map(|row| row.values)
            .collect()
    }

    async fn refused(&self, account_id: &str) -> Vec<RefusedRequest> {
        self.store()
            .collector_state(
                DEFAULT_TENANT_ID,
                account_id,
                AGENT_SCREEN_COLLECTOR.as_str(),
            )
            .await
            .expect("collector state")
            .expect("a collector state row")
            .refused_requests
    }
}

/// The agent-screen collector enabled and the only collector class.
fn screens_only(refresh_enabled: bool) -> AccountLimitsSettings {
    AccountLimitsSettings {
        refresh_enabled,
        collectors: vec![AccountLimitsCollectorKind::AgentScreen],
        agent_screen_enabled: true,
        ..AccountLimitsSettings::default()
    }
}

fn window<'a>(
    windows: &'a [ah_account_limits::WindowValues],
    kind: WindowKind,
    scope: &str,
) -> &'a ah_account_limits::WindowValues {
    windows
        .iter()
        .find(|window| window.window_kind == kind && window.scope == scope)
        .unwrap_or_else(|| panic!("no {kind:?}/{scope:?} window in {windows:#?}"))
}

fn called(outcome: &ManualRefreshOutcome) -> (CollectorOutcome, usize) {
    match outcome {
        ManualRefreshOutcome::Called {
            collector,
            outcome,
            windows,
        } => {
            assert_eq!(*collector, AGENT_SCREEN_COLLECTOR.as_str());
            (*outcome, *windows)
        }
        other => panic!("the collector was not called: {other:?}"),
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(
        &std::fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
    )
    .expect("JSON")
}

/// The daemon's collector reads a Claude, a Codex and a Gemini account
/// through the fixture agents, each of which also sends a prompt at start:
/// windows are recorded as `agent_output` with the screen as their
/// `source_detail`, each usage endpoint counts one call per run, the
/// inference endpoints count none, and `refused_requests` names each
/// refused prompt by host and path template.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn e2e_agent_screen_collector_reads_the_fixture_agent_without_inference() {
    let world = World::new().await;
    for agent in ["claude", "codex", "gemini"] {
        world.script_agent(
            agent,
            AgentScript {
                prompt_at_startup: true,
                ..AgentScript::default()
            },
        );
    }
    let daemon = Daemon::start(&world, world.collector(), screens_only(false)).await;

    // Claude Code, through `claude -p /usage`.
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    let session = window(&windows, WindowKind::Rolling5h, "");
    assert_eq!(session.used_percent, Some(37.0));
    assert_eq!(
        session.reset_at_ms,
        Some(world.provider.claude_session_reset_ms)
    );
    assert_eq!(session.source, LimitSource::AgentOutput);
    assert_eq!(
        session.source_detail.as_deref(),
        Some("claude-code -p /usage")
    );
    let week = window(&windows, WindowKind::Weekly, "");
    assert_eq!(
        (week.used_percent, week.reset_at_ms),
        (Some(12.0), Some(world.provider.claude_week_reset_ms))
    );
    assert_eq!(
        window(&windows, WindowKind::Weekly, "sonnet").used_percent,
        Some(5.0)
    );
    let launch = read_json(&world.launch_log("claude"));
    assert_eq!(
        launch["argv"],
        json!(["-p", "/usage"]),
        "only the usage command"
    );
    assert_eq!(launch["tz"], json!("UTC"));
    assert_eq!(launch["cwd_empty_at_start"], json!(true));

    // Codex, through the app server.
    let outcome = daemon.scheduler.refresh_account("codex:work-b").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 2), "{outcome:?}");
    let windows = daemon.windows("codex:work-b").await;
    let primary = window(&windows, WindowKind::Rolling5h, "");
    assert_eq!(
        (primary.used_percent, primary.reset_at_ms),
        (Some(23.0), Some(world.provider.codex_primary_reset_ms))
    );
    assert_eq!(
        primary.source_detail.as_deref(),
        Some("codex app-server account/rateLimits/read")
    );
    let secondary = window(&windows, WindowKind::Weekly, "");
    assert_eq!(
        (secondary.used_percent, secondary.reset_at_ms),
        (Some(47.0), Some(world.provider.codex_secondary_reset_ms))
    );
    let methods = std::fs::read_to_string(world.keylog("codex")).expect("codex method log");
    assert_eq!(
        methods.lines().collect::<Vec<_>>(),
        ["initialize", "initialized", "account/rateLimits/read"],
        "the app server is never asked for a thread or a turn"
    );

    // Gemini CLI, through `/model` in the pseudo-terminal.
    let outcome = daemon.scheduler.refresh_account("gemini:work-c").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 2), "{outcome:?}");
    let windows = daemon.windows("gemini:work-c").await;
    let pro = window(&windows, WindowKind::Other, "pro");
    assert_eq!(pro.used_percent, Some(25.0));
    assert_eq!(pro.source_detail.as_deref(), Some("gemini-cli /model"));
    let reset = pro.reset_at_ms.expect("a reset");
    assert!(
        (reset - world.provider.gemini_pro_reset_ms).abs() <= 2 * MINUTE_MS,
        "the relative reset lands within a minute or two of the bucket's"
    );
    assert_eq!(
        window(&windows, WindowKind::Other, "flash").used_percent,
        Some(3.0)
    );
    let keys = std::fs::read(world.keylog("gemini")).expect("gemini key log");
    assert_eq!(
        keys, b"/model\r\x1b",
        "the command, Enter and the key that closes it"
    );

    // One usage call per run, no inference, no token refresh.
    assert_eq!(world.provider.usage_calls("anthropic"), 1);
    assert_eq!(world.provider.usage_calls("chatgpt"), 1);
    assert_eq!(world.provider.usage_calls("gemini"), 1);
    assert_eq!(world.provider.usage_calls("gemini_load_code_assist"), 1);
    assert_eq!(
        world.provider.inference_calls(),
        0,
        "no prompt reached an inference endpoint"
    );
    assert_eq!(world.provider.token_calls(), 0);

    // Each refused prompt is in the collector state, by host and template.
    let refused = |host: &str, path: &str| RefusedRequest {
        host: host.into(),
        path: path.into(),
        count: 1,
    };
    assert_eq!(
        daemon.refused("claude:work-a").await,
        vec![refused("api.anthropic.com", "/v1/messages")]
    );
    assert_eq!(
        daemon.refused("codex:work-b").await,
        vec![refused("chatgpt.com", "/backend-api/codex/responses")]
    );
    assert_eq!(
        daemon.refused("gemini:work-c").await,
        vec![refused(
            "cloudcode-pa.googleapis.com",
            "/v1internal:generateContent"
        )]
    );
    assert_eq!(world.scratch_left(), 0, "every throwaway home is gone");
}

/// A sign-in screen ends the run as `SignedOut`: shown after the command, the
/// key log holds only the command; shown at start, nothing at all; and the
/// print route's "not logged in" answer is the same verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn e2e_agent_screen_collector_stops_at_a_login_screen() {
    let world = World::new().await;
    let collector = world.collector();
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: now_ms(),
    };
    let gemini = world.reference(AgentSoftware::Gemini, "work-c").await;

    world.script_agent(
        "gemini",
        AgentScript {
            screen: Some("login_after_command"),
            ..AgentScript::default()
        },
    );
    assert_eq!(
        collector.collect(&gemini, &ctx).await,
        Err(CollectError::SignedOut)
    );
    let keys = std::fs::read(world.keylog("gemini")).expect("gemini key log");
    assert_eq!(keys, b"/model\r", "no key reaches the sign-in screen");

    world.script_agent(
        "gemini",
        AgentScript {
            screen: Some("login"),
            ..AgentScript::default()
        },
    );
    assert_eq!(
        collector.collect(&gemini, &ctx).await,
        Err(CollectError::SignedOut)
    );
    let keys = std::fs::read(world.keylog("gemini")).unwrap_or_default();
    assert!(
        keys.is_empty(),
        "a sign-in screen at start gets no key at all"
    );

    world.script_agent(
        "claude",
        AgentScript {
            screen: Some("login"),
            ..AgentScript::default()
        },
    );
    let claude = world.reference(AgentSoftware::Claude, "work-a").await;
    assert_eq!(
        collector.collect(&claude, &ctx).await,
        Err(CollectError::SignedOut)
    );

    // An unknown screen after the command is drift, with no further key.
    world.script_agent(
        "gemini",
        AgentScript {
            screen: Some("unknown"),
            ..AgentScript::default()
        },
    );
    assert_eq!(
        collector.collect(&gemini, &ctx).await,
        Err(CollectError::unknown_variant(
            "google_code_assist.gemini_cli_stats"
        ))
    );
    let keys = std::fs::read(world.keylog("gemini")).expect("gemini key log");
    assert_eq!(keys, b"/model\r", "no key is pressed on an unknown screen");
    assert_eq!(world.provider.inference_calls(), 0);
    assert_eq!(world.scratch_left(), 0);
}

/// An access token that has expired, or expires within 10 minutes, starts
/// nothing: the agent is never launched and no token endpoint is called. A
/// token valid for an hour launches the agent once, and an agent that tries
/// to refresh its token anyway is refused by collection mode.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_screen_collector_never_starts_on_an_expiring_credential() {
    let world = World::new().await;
    let collector = world.collector();
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: now_ms(),
    };
    for expires_at_ms in [ctx.now_ms - MINUTE_MS, ctx.now_ms + 9 * MINUTE_MS] {
        world.write_claude_credential(expires_at_ms).await;
        let reference = world.reference(AgentSoftware::Claude, "work-a").await;
        assert_eq!(reference.access_expires_at_ms, Some(expires_at_ms));
        assert_eq!(
            collector.collect(&reference, &ctx).await,
            Err(CollectError::CredentialExpiredAwaitingAgentRefresh)
        );
        assert!(
            !world.launch_log("claude").exists(),
            "the agent was never launched"
        );
    }
    assert_eq!(world.provider.token_calls(), 0);
    assert_eq!(world.provider.usage_calls("anthropic"), 0);

    // A Claude setup token is not supported (Open Question 7): Claude Code's
    // `/usage` reads through the scope it lacks. The agent is not started.
    let setup_token = world.reference(AgentSoftware::Claude, "work-s").await;
    assert!(!collector.supports(&setup_token));
    assert_eq!(
        collector.collect(&setup_token, &ctx).await,
        Err(CollectError::Unsupported)
    );
    assert!(
        !world.launch_log("claude").exists(),
        "not started for a setup token"
    );

    // Milestone AL13: a header-less reference (an account read only through
    // its Agent Harbor browser profile) is not served either, and nothing
    // is started for it.
    let mut header_less = world.reference(AgentSoftware::Claude, "work-a").await;
    header_less.headers = Default::default();
    // As `account_ref_for` builds it: no stored credential, so no expiry.
    header_less.access_expires_at_ms = None;
    header_less.browser_profile = Some("work-a-profile".to_string());
    assert!(!collector.supports(&header_less));
    assert_eq!(
        collector.collect(&header_less, &ctx).await,
        Err(CollectError::Unsupported)
    );
    assert!(
        !world.launch_log("claude").exists(),
        "not started for a header-less reference"
    );

    // Negative control: valid for an hour, and the agent tries a refresh.
    world.write_claude_credential(ctx.now_ms + HOUR_MS).await;
    world.script_agent(
        "claude",
        AgentScript {
            refresh_at_startup: true,
            ..AgentScript::default()
        },
    );
    let reference = world.reference(AgentSoftware::Claude, "work-a").await;
    let collected = collector.collect(&reference, &ctx).await.expect("a reading");
    assert_eq!(collected.windows.len(), 3);
    assert!(world.launch_log("claude").exists(), "launched once");
    assert_eq!(world.provider.usage_calls("anthropic"), 1);
    assert_eq!(
        world.provider.token_calls(),
        0,
        "the refresh was refused locally"
    );
    assert_eq!(
        collector.take_refused_requests(&reference),
        Some(vec![RefusedRequest {
            host: "console.anthropic.com".into(),
            path: "/v1/oauth/token".into(),
            count: 1
        }])
    );
    // The stored credential still holds its refresh token: nothing rotated.
    let stored = std::fs::read_to_string(
        ah_credentials::storage::credential_file_path(
            &world.registry,
            "work-a",
            &AgentSoftware::Claude,
            false,
        )
        .expect("path"),
    )
    .expect("stored credential");
    assert!(stored.contains(CLAUDE_REFRESH));
}

/// A run leaves no trace: no `.ahr` recording, no session row, the operator's
/// agent home (a seeded stand-in, the daemon's `HOME`) byte-identical, and
/// the throwaway home gone. The agent ran in that throwaway home, not in the
/// operator's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_agent_screen_run_leaves_no_session_trace() {
    let _env = env_snapshot::EnvSnapshot::take();
    let world = World::new().await;
    let operator_home = world.dir.path().join("operator-home");
    let seeded: BTreeMap<&str, &str> = BTreeMap::from([
        (
            ".claude/.credentials.json",
            "{\"claudeAiOauth\":{\"accessToken\":\"operator-own\"}}",
        ),
        (
            ".claude/history.jsonl",
            "{\"display\":\"operator history\"}\n",
        ),
        (
            ".codex/auth.json",
            "{\"tokens\":{\"access_token\":\"operator-own\"}}",
        ),
        (
            ".gemini/oauth_creds.json",
            "{\"access_token\":\"operator-own\"}",
        ),
    ]);
    for (relative, content) in &seeded {
        let path = operator_home.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("seed");
    }
    // Nextest runs each test in its own process, so this changes only this
    // test's daemon environment.
    // SAFETY: no other thread of this process reads the environment yet.
    unsafe {
        std::env::set_var("HOME", &operator_home);
    }
    let daemon = Daemon::start(&world, world.collector(), screens_only(false)).await;
    for account in ["claude:work-a", "codex:work-b", "gemini:work-c"] {
        let outcome = daemon.scheduler.refresh_account(account).await;
        assert_eq!(
            called(&outcome).0,
            CollectorOutcome::Ok,
            "{account}: {outcome:?}"
        );
    }
    for agent in ["claude", "codex", "gemini"] {
        let launch = read_json(&world.launch_log(agent));
        let home = PathBuf::from(launch["home"].as_str().expect("home"));
        assert!(
            home.starts_with(&world.scratch),
            "{agent} ran in a throwaway home"
        );
        assert!(!home.exists(), "{agent}'s throwaway home is gone");
    }
    for (relative, content) in &seeded {
        assert_eq!(
            std::fs::read_to_string(operator_home.join(relative)).expect("read"),
            *content,
            "{relative} is unchanged"
        );
    }
    let mut operator_files = Vec::new();
    collect_files(&operator_home, &mut operator_files);
    assert_eq!(
        operator_files.len(),
        seeded.len(),
        "nothing was added: {operator_files:?}"
    );
    assert_eq!(world.scratch_left(), 0);
    let mut everything = Vec::new();
    collect_files(world.dir.path(), &mut everything);
    assert!(
        everything.iter().all(|path| path.extension().is_none_or(|ext| ext != "ahr")),
        "no recording"
    );
    let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(daemon.database.pool())
        .await
        .expect("count the sessions");
    assert_eq!(sessions, 0, "no session row");
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Pacing: three due accounts run one at a time; an account is not
/// collected again within 15 minutes (injected clock); with
/// `agent-screen-enabled` off nothing runs and a manual refresh is refused
/// (`no_collector`, `collectors_disabled`); a hung agent is killed at the
/// run bound and records a timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_screen_collector_paces_and_honours_its_switch() {
    let world = World::new().await;

    // Off: nothing runs, and a refresh says why.
    let off = AccountLimitsSettings {
        refresh_enabled: true,
        collectors: vec![AccountLimitsCollectorKind::AgentScreen],
        agent_screen_enabled: false,
        ..AccountLimitsSettings::default()
    };
    let daemon = Daemon::start(&world, world.collector(), off).await;
    let report = daemon.scheduler.tick().await;
    assert_eq!(report.calls, 0);
    // `no_collector` (no `collectors_disabled` detail: the class is listed,
    // its own switch is off, and the CLI gives the credential's reason).
    assert_eq!(
        daemon.scheduler.refresh_account("gemini:work-c").await,
        ManualRefreshOutcome::Refused(RefreshRefusal::NoCollector)
    );
    for agent in ["claude", "codex", "gemini"] {
        assert!(!world.launch_log(agent).exists(), "{agent} never started");
    }
    drop(daemon);

    // On: one tick runs the three accounts, one at a time.
    let daemon = Daemon::start(&world, world.collector(), screens_only(true)).await;
    let report = daemon.scheduler.tick().await;
    assert_eq!(report.calls, 3, "{report:?}");
    // Each fixture agent takes one shared lock for its whole life (released
    // by the kernel when it exits or is killed): every one got it, so no two
    // ran at once although all three accounts were due in the same tick.
    for agent in ["claude", "codex", "gemini"] {
        let launch = read_json(&world.launch_log(agent));
        assert_eq!(launch["alone"], json!(true), "{agent} ran alone");
    }

    // Paced: within 15 minutes neither a tick nor a manual refresh runs.
    for agent in ["claude", "codex", "gemini"] {
        let _ = std::fs::remove_file(world.launch_log(agent));
    }
    daemon.clock.advance(Duration::from_secs(10 * 60));
    let report = daemon.scheduler.tick().await;
    assert_eq!(report.calls, 0, "{report:?}");
    match daemon.scheduler.refresh_account("claude:work-a").await {
        ManualRefreshOutcome::Refused(RefreshRefusal::Backoff { until_ms }) => {
            assert!(until_ms > daemon.clock_now());
        }
        other => panic!("expected a backoff refusal, got {other:?}"),
    }
    assert!(!world.launch_log("claude").exists());
    daemon.clock.advance(Duration::from_secs(6 * 60));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(
        called(&outcome).0,
        CollectorOutcome::Ok,
        "after 16 minutes: {outcome:?}"
    );

    // A hung agent is killed at the bound (5 s here instead of 60 s, which
    // `the_run_bounds_are_the_spec_s` pins) and records a timeout.
    world.script_agent(
        "gemini",
        AgentScript {
            screen: Some("hang"),
            ..AgentScript::default()
        },
    );
    let collector = Arc::new(
        AgentScreenCollector::new(world.registry.clone(), Arc::new(world.launches()))
            .with_scratch_root(&world.scratch)
            .with_run_bound(Duration::from_secs(5)),
    );
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: now_ms(),
    };
    let gemini = world.reference(AgentSoftware::Gemini, "work-c").await;
    let started = std::time::Instant::now();
    assert_eq!(
        collector.collect(&gemini, &ctx).await,
        Err(CollectError::transport("timeout"))
    );
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "killed at the bound"
    );
    assert_eq!(CollectError::transport("timeout").code(), "timeout");
    assert_eq!(world.scratch_left(), 0);
}

impl Daemon {
    fn clock_now(&self) -> i64 {
        use ah_rest_server::account_limits::scheduler::SchedulerClock as _;
        self.clock.now_ms()
    }
}

/// A Claude Code version that no longer knows `/usage` would send it to the
/// model as a prompt under `claude -p /usage` (AL19 review): collection mode
/// refuses that inference request, the provider counts no inference call,
/// the refusal is recorded, and the run is drift rather than a reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn e2e_claude_print_usage_sent_as_a_prompt_reaches_no_model() {
    let world = World::new().await;
    let collector = world.collector();
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: now_ms(),
    };
    let claude = world.reference(AgentSoftware::Claude, "work-a").await;
    world.script_agent(
        "claude",
        AgentScript {
            screen: Some("usage_as_prompt"),
            ..AgentScript::default()
        },
    );
    let result = collector.collect(&claude, &ctx).await;
    assert!(
        matches!(result, Err(CollectError::Drift { .. })),
        "an API error is not a reading: {result:?}"
    );
    assert_eq!(
        world.provider.inference_calls(),
        0,
        "the prompt reached no model"
    );
    assert_eq!(
        collector.take_refused_requests(&claude),
        Some(vec![RefusedRequest {
            host: "api.anthropic.com".into(),
            path: "/v1/messages".into(),
            count: 1,
        }])
    );
    assert_eq!(world.provider.usage_calls("anthropic"), 0);
    assert_eq!(world.scratch_left(), 0);
}

/// Whether process `pid` still runs (a zombie counts as gone).
fn process_runs(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
        // Not Linux: ask the kernel.
        Err(_) if !Path::new("/proc/self/stat").exists() => {
            // SAFETY: signal 0 only checks that the process exists.
            unsafe { libc::kill(pid, 0) == 0 }
        }
        Err(_) => false,
    }
}

/// A run whose future is dropped (the daemon shutting down, a refresh task
/// aborted) still kills the whole process group, the agent's own helper
/// processes included, and removes the throwaway home with the projected
/// credential (AL19 review). Without the group kill the helper outlived the
/// run: the proxy died with its pipes and the agent with the proxy, but a
/// process the agent had started did not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_screen_cancelled_run_leaves_no_process_behind() {
    let world = World::new().await;
    let collector = world.collector();
    let claude = world.reference(AgentSoftware::Claude, "work-a").await;
    world.script_agent(
        "claude",
        AgentScript {
            screen: Some("hang"),
            helper: true,
            ..AgentScript::default()
        },
    );
    let run = {
        let collector = collector.clone();
        tokio::spawn(async move {
            let ctx = CollectContext {
                device_id: DEVICE.into(),
                now_ms: now_ms(),
            };
            collector.collect(&claude, &ctx).await
        })
    };
    let started = std::time::Instant::now();
    let helper = loop {
        if let Ok(text) = std::fs::read_to_string(world.helper_pid("claude")) {
            break text.trim().parse::<i32>().expect("helper pid");
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the fixture agent never started its helper"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(process_runs(helper), "the helper runs while the agent does");
    run.abort();
    assert!(run.await.is_err(), "the run was cancelled");
    let killed = std::time::Instant::now();
    while process_runs(helper) {
        if killed.elapsed() > Duration::from_secs(10) {
            // SAFETY: plain integers; cleans up after the failed assertion.
            unsafe { libc::kill(helper, libc::SIGKILL) };
            panic!("the agent's helper outlived the cancelled run");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(world.scratch_left(), 0, "the throwaway home is gone");
}

/// Two manual refreshes of one account at once (a POST storm) run the agent
/// once: both pass the pacing check before either has run, and the second,
/// queued behind the first on the device's run lock, is held back by the
/// 15-minute pacing it then sees (AL19 review).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_screen_concurrent_refreshes_run_the_agent_once() {
    let world = World::new().await;
    let daemon = Daemon::start(&world, world.collector(), screens_only(false)).await;
    let (first, second, third) = tokio::join!(
        daemon.scheduler.refresh_account("claude:work-a"),
        daemon.scheduler.refresh_account("claude:work-a"),
        daemon.scheduler.refresh_account("claude:work-a"),
    );
    let outcomes = [first, second, third];
    let ran = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, ManualRefreshOutcome::Called { .. }))
        .count();
    assert_eq!(ran, 1, "{outcomes:?}");
    for outcome in &outcomes {
        match outcome {
            ManualRefreshOutcome::Called { .. } => {}
            ManualRefreshOutcome::Refused(RefreshRefusal::Backoff { until_ms }) => {
                assert!(*until_ms >= daemon.clock_now() + 15 * MINUTE_MS);
            }
            other => panic!("expected the pacing refusal, got {other:?}"),
        }
    }
    assert_eq!(world.provider.usage_calls("anthropic"), 1, "one run");
}

/// A throwaway directory a killed daemon left behind (it holds a projected
/// access token) is removed by the next run once it is older than any run
/// can be; a recent one, possibly another daemon's live run, is kept (AL19
/// review).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn test_agent_screen_run_removes_a_stale_throwaway_home() {
    let world = World::new().await;
    let collector = world.collector();
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: now_ms(),
    };
    std::fs::create_dir_all(&world.scratch).expect("scratch root");
    let stale = world.scratch.join("ah-agent-screen-left-behind");
    let recent = world.scratch.join("ah-agent-screen-in-flight");
    let other = world.scratch.join("not-a-run");
    for dir in [&stale, &recent, &other] {
        std::fs::create_dir_all(dir.join("home/.claude")).expect("seed a directory");
    }
    let old = std::time::SystemTime::now() - Duration::from_secs(20 * 60);
    for dir in [&stale, &other] {
        std::fs::File::open(dir)
            .and_then(|file| file.set_modified(old))
            .expect("age the directory");
    }
    let claude = world.reference(AgentSoftware::Claude, "work-a").await;
    assert!(collector.collect(&claude, &ctx).await.is_ok());
    assert!(!stale.exists(), "the stale throwaway home is removed");
    assert!(recent.exists(), "a recent one is kept");
    assert!(other.exists(), "only run directories are touched");
}

/// The real Claude Code, Codex and Gemini CLI, where the development shell
/// provides them, against the fixture provider. Opt-in
/// (`AH_TEST_REAL_AGENT_SCREENS=1`): a real agent's startup calls are not
/// known in advance (the live step lists them), and a call to a host the
/// capture proxy does not route is refused, which must not be mistaken for
/// a pass. Every missing precondition is a recorded skip with its reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn e2e_real_agents_read_their_screens_against_the_fixture_provider() {
    if std::env::var("AH_TEST_REAL_AGENT_SCREENS").as_deref() != Ok("1") {
        ci_skip_tracker::skip_void!(
            "the real agents run only with AH_TEST_REAL_AGENT_SCREENS=1 (their startup calls \
             are unconfirmed until AL19's live step)"
        );
    }
    let mut binaries = HashMap::new();
    for (agent, name) in [
        (AgentSoftware::Claude, "claude"),
        (AgentSoftware::Codex, "codex"),
        (AgentSoftware::Gemini, "gemini"),
    ] {
        match which::which(name) {
            Ok(path) => {
                binaries.insert(agent, path);
            }
            Err(_) => {
                let reason = format!("{name} is not installed in this shell");
                ci_skip_tracker::skip_void!(reason.as_str());
            }
        }
    }
    let world = World::new().await;
    let mut launches = world.launches();
    launches.binaries = binaries;
    let collector = AgentScreenCollector::new(world.registry.clone(), Arc::new(launches))
        .with_scratch_root(&world.scratch);
    let ctx = CollectContext {
        device_id: DEVICE.into(),
        now_ms: now_ms(),
    };
    for (agent, name) in [
        (AgentSoftware::Claude, "work-a"),
        (AgentSoftware::Codex, "work-b"),
        (AgentSoftware::Gemini, "work-c"),
    ] {
        let reference = world.reference(agent, name).await;
        let result = collector.collect(&reference, &ctx).await;
        let refused = collector.take_refused_requests(&reference).unwrap_or_default();
        println!(
            "{agent:?}: {:?}; refused {refused:?}",
            result.as_ref().map(|c| c.windows.len())
        );
        assert!(result.is_ok(), "{agent:?}: {result:?}");
    }
    assert_eq!(world.provider.inference_calls(), 0);
}

/// One account of `world`, `claude:work-a`.
struct OnlyClaude(ah_rest_server::account_limits::scheduler::ScheduledAccount);

#[async_trait::async_trait]
impl ah_rest_server::account_limits::scheduler::AccountSource for OnlyClaude {
    async fn accounts(
        &self,
    ) -> anyhow::Result<Vec<ah_rest_server::account_limits::scheduler::ScheduledAccount>> {
        Ok(vec![self.0.clone()])
    }
}

/// Milestone AL23 (spec § Collector health, "Fallback exercise"): with the
/// real agent-screen collector and the fixture agent as the fallback, the
/// production Anthropic usage collector as the primary, at ratio 1 one
/// scheduled refresh starts the fixture agent once, the two readings agree,
/// and only the primary's windows are recorded; at ratio 0 the agent is
/// never started (negative control). No model is reached either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn e2e_fallback_exercise_runs_the_fixture_agent_and_discards_its_reading() {
    use ah_account_limits::AnthropicOauthUsageCollector;
    use ah_account_limits::exercise::ExerciseOutcome;
    use ah_rest_server::account_limits::scheduler::{ScheduledAccount, SeededExerciseDraw};

    let world = World::new().await;
    let account = ScheduledAccount {
        account: world.reference(AgentSoftware::Claude, "work-a").await,
        credential_generation: 1,
        credential_changed_at_ms: None,
        credential_unusable: None,
    };
    for (leg, ratio) in [("ratio 0", 0.0), ("ratio 1", 1.0)] {
        let _ = std::fs::remove_file(world.launch_log("claude"));
        let mut settings = AccountLimitsSettings {
            refresh_enabled: true,
            collectors: vec![
                AccountLimitsCollectorKind::ProviderApi,
                AccountLimitsCollectorKind::AgentScreen,
            ],
            agent_screen_enabled: true,
            ..AccountLimitsSettings::default()
        };
        settings.fallback_exercise.ratio = ratio;
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("open the daemon database"),
        );
        let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
            database: database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.to_string(),
            settings: Arc::new(move || Ok(settings.clone())),
            accounts: Arc::new(OnlyClaude(account.clone())),
            sessions: Arc::new(DatabaseSessionActivity::new(
                database.clone(),
                DEFAULT_TENANT_ID,
            )),
            collectors: vec![
                Arc::new(AnthropicOauthUsageCollector::with_base_url(
                    &world.provider.url,
                )),
                world.collector(),
            ],
            clock: Arc::new(ManualClock::new(now_ms())),
            jitter: Arc::new(FixedJitter(0.0)),
        })
        .with_exercise_draw(Arc::new(SeededExerciseDraw::new(23)));
        let usage_before = world.provider.usage_calls("anthropic");
        let report = scheduler.tick().await;
        let store = AccountLimitStore::for_database(&database);
        let latest = store
            .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
            .await
            .expect("latest windows");
        assert!(
            !latest.is_empty()
                && latest.iter().all(|row| row.values.source == LimitSource::ProviderApi),
            "{leg}: only the primary's windows: {latest:#?}"
        );
        let screen_state = store
            .collector_state(
                DEFAULT_TENANT_ID,
                "claude:work-a",
                AGENT_SCREEN_COLLECTOR.as_str(),
            )
            .await
            .expect("collector state");
        if ratio == 0.0 {
            assert_eq!(
                (report.calls, report.exercises),
                (1, 0),
                "{leg}: {report:?}"
            );
            assert!(
                !world.launch_log("claude").exists(),
                "{leg}: the agent never started"
            );
            assert_eq!(world.provider.usage_calls("anthropic"), usage_before + 1);
            assert_eq!(screen_state, None);
        } else {
            assert_eq!(
                (report.calls, report.exercises),
                (1, 1),
                "{leg}: {report:?}"
            );
            let launch = read_json(&world.launch_log("claude"));
            assert_eq!(launch["argv"], json!(["-p", "/usage"]), "{leg}");
            // The primary's call and the fixture agent's own usage call.
            assert_eq!(world.provider.usage_calls("anthropic"), usage_before + 2);
            let state = screen_state.expect("the fallback's state");
            assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));
            assert_eq!(state.last_variant.as_deref(), Some("p_usage_v1"));
            assert_eq!(
                state.exercise.last_outcome,
                Some(ExerciseOutcome::Agree),
                "{state:?}"
            );
            assert_eq!(
                state.exercise.last_primary.as_deref(),
                Some("anthropic.oauth_usage")
            );
        }
        assert_eq!(world.provider.inference_calls(), 0, "{leg}: no model");
    }
    assert_eq!(world.scratch_left(), 0, "every throwaway home is gone");
}

/// Milestone AL26 (spec § "The fallback chain of an active refresh"), with
/// the real collectors on the chain: the production Anthropic usage
/// collector as the primary, against a second fixture provider whose usage
/// endpoint answers 503, and the real agent-screen collector with the
/// fixture agent as the fallback (the agent's own usage call reaches the
/// world's provider, which answers). Both an operator's refresh and the
/// account's stale turn are served by the agent screen in the same turn:
/// the windows are `agent_output`, the record lists the API's
/// `status_5xx` and then the screen, and no model is reached. Negative
/// control: with the primary answering, the agent is never started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::parallel(env)]
async fn e2e_al26_a_failing_usage_api_falls_back_to_the_real_agent_screen() {
    use ah_account_limits::AnthropicOauthUsageCollector;
    use ah_rest_server::account_limits::scheduler::{RefreshTrigger, ScheduledAccount};

    let world = World::new().await;
    let failing = Provider::start().await;
    failing.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Anthropic,
        UsageReply {
            status: 503,
            ..UsageReply::json(json!({"error": {"type": "overloaded_error"}}))
        },
    ));
    let account = ScheduledAccount {
        account: world.reference(AgentSoftware::Claude, "work-a").await,
        credential_generation: 1,
        credential_changed_at_ms: None,
        credential_unusable: None,
    };
    for (leg, primary_fails, stale) in [
        ("operator, primary failing", true, false),
        ("stale turn, primary failing", true, true),
        ("operator, primary answering", false, false),
    ] {
        let _ = std::fs::remove_file(world.launch_log("claude"));
        let settings = AccountLimitsSettings {
            refresh_enabled: false,
            collectors: vec![
                AccountLimitsCollectorKind::ProviderApi,
                AccountLimitsCollectorKind::AgentScreen,
            ],
            agent_screen_enabled: true,
            ..AccountLimitsSettings::default()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("open the daemon database"),
        );
        let primary_url = if primary_fails {
            failing.url.clone()
        } else {
            world.provider.url.clone()
        };
        let scheduler = AccountLimitsScheduler::new(SchedulerDeps {
            database: database.clone(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            device_id: DEVICE.to_string(),
            settings: Arc::new(move || Ok(settings.clone())),
            accounts: Arc::new(OnlyClaude(account.clone())),
            sessions: Arc::new(DatabaseSessionActivity::new(
                database.clone(),
                DEFAULT_TENANT_ID,
            )),
            collectors: vec![
                Arc::new(AnthropicOauthUsageCollector::with_base_url(&primary_url)),
                world.collector(),
            ],
            clock: Arc::new(ManualClock::new(now_ms())),
            jitter: Arc::new(FixedJitter(0.0)),
        });
        let failing_before = failing.usage_calls("anthropic");
        let world_before = world.provider.usage_calls("anthropic");
        if stale {
            let report = scheduler.tick().await;
            assert_eq!(
                report.stale_calls, 2,
                "{leg}: the API, then the screen: {report:?}"
            );
        } else {
            let outcome = scheduler.refresh_account("claude:work-a").await;
            match outcome {
                ManualRefreshOutcome::Called {
                    collector, outcome, ..
                } => {
                    let expected = if primary_fails {
                        AGENT_SCREEN_COLLECTOR.as_str()
                    } else {
                        "anthropic.oauth_usage"
                    };
                    assert_eq!(
                        (collector, outcome),
                        (expected, CollectorOutcome::Ok),
                        "{leg}"
                    );
                }
                other => panic!("{leg}: {other:?}"),
            }
        }
        let latest = AccountLimitStore::for_database(&database)
            .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
            .await
            .expect("latest windows");
        let records = scheduler.refresh_records();
        let (last, fallback) = records.get("claude:work-a").expect("a record");
        let attempts: Vec<(&str, &str, Option<&str>)> = last
            .attempts
            .iter()
            .map(|attempt| {
                (
                    attempt.collector,
                    attempt.outcome,
                    attempt.error_code.as_deref(),
                )
            })
            .collect();
        if !primary_fails {
            assert!(
                !world.launch_log("claude").exists(),
                "{leg}: the agent never started"
            );
            assert!(
                latest.iter().all(|row| row.values.source == LimitSource::ProviderApi),
                "{leg}: {latest:#?}"
            );
            assert_eq!(
                attempts,
                vec![("anthropic.oauth_usage", "ok", None)],
                "{leg}"
            );
            assert!(fallback.is_none(), "{leg}");
            continue;
        }
        assert_eq!(
            failing.usage_calls("anthropic"),
            failing_before + 1,
            "{leg}"
        );
        // The fixture agent's own usage call, through the capture proxy.
        assert_eq!(
            world.provider.usage_calls("anthropic"),
            world_before + 1,
            "{leg}"
        );
        let launch = read_json(&world.launch_log("claude"));
        assert_eq!(launch["argv"], json!(["-p", "/usage"]), "{leg}");
        assert!(
            !latest.is_empty()
                && latest.iter().all(|row| row.values.source == LimitSource::AgentOutput),
            "{leg}: the screen's windows: {latest:#?}"
        );
        assert_eq!(
            attempts,
            vec![
                ("anthropic.oauth_usage", "error", Some("status_5xx")),
                (AGENT_SCREEN_COLLECTOR.as_str(), "ok", None),
            ],
            "{leg}"
        );
        assert_eq!(
            last.served_by,
            Some(AGENT_SCREEN_COLLECTOR.as_str()),
            "{leg}"
        );
        assert_eq!(
            last.trigger,
            if stale {
                RefreshTrigger::Stale
            } else {
                RefreshTrigger::Manual
            },
            "{leg}"
        );
        assert_eq!(fallback.as_ref(), Some(last), "{leg}: the last fallback");
    }
    assert_eq!(world.provider.inference_calls(), 0, "no model is reached");
    assert_eq!(failing.inference_calls(), 0);
}
