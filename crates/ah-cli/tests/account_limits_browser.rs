// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The collector's runs lead their own process groups and the profile lock
// names live processes: Unix only, like the collector's process handling.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! The browser collector (`specs/Account-Limits-Dashboard.md` § Collectors,
//! "Rank 4: browser pages"; AL-AREQ7; milestone AL13 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The daemon's collector (`ah_cli::daemon::browser_page_collector`) runs
//! inside the daemon's production scheduler
//! (`ah_rest_server::account_limits::scheduler`) with the registry account
//! source and the SQLite daemon database, and drives the real `ah` binary
//! (`ah browser instance new`, `ah browser run-script`, `ah browser instance
//! kill`) through the real Electron automation host and its Chromium,
//! headless, with the real usage runtime (`browser_usage_runtime.js`).
//!
//! # What is not real, and why
//!
//! - **The providers' pages** are the `ah-cred-test-server` browser fixtures
//!   on loopback HTTP (`ah_cred_test_server::browser_usage`), selected
//!   through `AH_BROWSER_USAGE_BASE_URL`. Tests must not load claude.ai,
//!   chatgpt.com, cursor.com or grok.com: real accounts are forbidden in
//!   tests, and an automated session against a real account risks that
//!   provider's anti-abuse response. The fixture serves each page's JSON
//!   route and DOM meters in the shapes the parsers cite, and on request a
//!   login redirect, an unknown layout or a throttle; it counts page loads
//!   and JSON calls and records every input event on its login page.
//! - **The profiles** are invented Agent Browser Profiles under a temporary
//!   profile root (`AGENT_BROWSER_PROFILES_DIR`); the automation-session
//!   registry is a temporary directory too. Nothing of the host's own
//!   browsers or Agent Harbor profiles is read.
//! - **The pacing test's runner** wraps the real runner to count runs in
//!   flight (a decorator: every run still goes through the real browser).
//!
//! The Electron automation host must be findable: a development checkout
//! with `electron-app/dist-electron/index.js` built (`yarn workspace
//! agent-harbor-gui run build:dev`), or an installed app. Without one each
//! test records a skip with its reason and asserts nothing.
//!
//! @spec specs/Account-Limits-Dashboard.md

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_account_limits::browser_pages::BrowserService;
use ah_account_limits::{
    CollectorOutcome, FIVE_HOUR_LIMIT_API_SCOPE, FIVE_HOUR_LIMIT_PAGE_SCOPE, LimitSource,
    WindowKind, WindowValues, is_five_hour_limit_marker,
};
use ah_cli::daemon::browser_page_collector::{
    AhBrowserRunner, BROWSER_PAGE_COLLECTOR, BrowserPacing, BrowserPageCollector, BrowserRunError,
    BrowserRunner,
};
use ah_config_types::account_limits::{AccountLimitsCollectorKind, AccountLimitsSettings};
use ah_cred_test_server::browser_usage::{
    BROWSER_PAGE_MARKERS, BrowserSite, BrowserUsageReport, BrowserUsageScript,
    CHATGPT_SESSION_ACCESS_TOKEN, CURSOR_CYCLE_END, FIVE_HOUR_RESET, PageMode, WEEK_RESET,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::types::AccountRegistry;
use ah_credentials::{Account, AgentSoftware, CredentialsConfig};
use ah_local_db::chat_history::{
    BackfillSweepState, BrowserProfileThrottle, EncryptedChatHistoryStore, SymmetricKey,
};
use ah_local_db::{AccountLimitStore, CollectorStateRow, DEFAULT_TENANT_ID, Database};
use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, DatabaseSessionActivity, FixedJitter, ManualClock,
    ManualRefreshOutcome, RefreshRefusal, RegistryAccountSource, SchedulerDeps,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row as _;

const DEVICE: &str = "device-fixture-al13";
const MINUTE_MS: i64 = 60_000;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn ms(raw: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(raw).expect("a time").timestamp_millis()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

/// Whether the Electron automation host can be started from this checkout;
/// the reason when not.
fn automation_host_unavailable() -> Option<String> {
    let previous = std::env::current_dir().ok();
    let _ = std::env::set_current_dir(repo_root());
    let found = ah_core::nodejs_interpreter::find_electron_for_automation();
    if let Some(previous) = previous {
        let _ = std::env::set_current_dir(previous);
    }
    found.err().map(|error| error.to_string())
}

/// Skip the calling test, with its reason, when the automation host is not
/// there. Never a pass in disguise: the reason is printed, and nothing is
/// asserted.
macro_rules! require_automation_host {
    ($test:expr) => {
        if let Some(reason) = automation_host_unavailable() {
            eprintln!(
                "SKIP {}: the Electron automation host is unavailable ({reason}); build \
                 electron-app (yarn workspace agent-harbor-gui run build:dev)",
                $test
            );
            return;
        }
    };
}

/// One test's world: the fixture pages, a registry of invented accounts each
/// with its own Agent Harbor browser profile, the daemon database.
struct World {
    dir: tempfile::TempDir,
    url: String,
    state: AppState,
    task: tokio::task::JoinHandle<()>,
    registry: CredentialsConfig,
    database: Arc<Database>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl World {
    /// `accounts` are `(agent, account name, profile name)`; no account
    /// stores a credential: each is read through its browser profile alone.
    async fn new(accounts: &[(AgentSoftware, &str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new(ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture pages");
        let registry = CredentialsConfig {
            ah_home_override: Some(dir.path().join("ah-home")),
            ..CredentialsConfig::default()
        };
        let mut entries = AccountRegistry::new();
        for (agent, name, profile) in accounts {
            let mut account = Account::new((*name).to_string(), *agent);
            account.browser_profile = Some((*profile).to_string());
            entries.add_account(account);
            create_profile(&dir.path().join("profiles"), profile);
        }
        ah_credentials::storage::save_registry(&registry, &entries)
            .await
            .expect("write the fixture registry");
        std::fs::create_dir_all(dir.path().join("sessions")).expect("sessions dir");
        let database = Arc::new(
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &Default::default())
                .await
                .expect("open the daemon database"),
        );
        Self {
            url: format!("http://{addr}/browser-usage/"),
            dir,
            state,
            task,
            registry,
            database,
        }
    }

    fn profiles_root(&self) -> PathBuf {
        self.dir.path().join("profiles")
    }

    /// The real runner, against the fixture pages.
    fn runner(&self) -> AhBrowserRunner {
        AhBrowserRunner::new(env!("CARGO_BIN_EXE_ah"))
            .with_profiles_root(self.profiles_root())
            .with_env(
                "AH_AUTOMATION_SESSIONS_DIR",
                self.dir.path().join("sessions"),
            )
            .with_env("AH_BROWSER_USAGE_BASE_URL", &self.url)
            // The Electron automation host, whatever the caller's shell says.
            .with_env("AH_BROWSER_SCRIPT_BACKEND", "electron")
            .with_current_dir(repo_root())
    }

    fn collector(&self, runner: Arc<dyn BrowserRunner>) -> Arc<BrowserPageCollector> {
        Arc::new(
            BrowserPageCollector::new(self.database.clone(), runner)
                .with_pacing(BrowserPacing::none()),
        )
    }

    fn script(&self, script: BrowserUsageScript) {
        self.state.set_browser_usage_script(script);
    }

    fn report(&self) -> BrowserUsageReport {
        self.state.browser_usage_report()
    }

    /// Hold `profile`'s lock as a live process would (this test process).
    fn hold_profile(&self, profile: &str) -> PathBuf {
        let pid = std::process::id();
        let info = ah_automation_sessions::read_process_info(pid)
            .expect("process info")
            .expect("this process");
        let path = self.profiles_root().join(profile).join(".ah-browser.lock");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({
                "instance_id": "b-held-by-the-test",
                "pid": pid,
                "pid_start_time": info.start_time,
                "profile": profile,
            }))
            .expect("lock json"),
        )
        .expect("write the lock");
        path
    }

    /// No instance of the run is left in the automation-session registry.
    fn instances_left(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("sessions").join("browser-entities"))
            .map(|entries| entries.count())
            .unwrap_or(0)
    }
}

/// An invented Agent Browser Profile, as `ah browser` creates one.
fn create_profile(root: &Path, name: &str) {
    let profile_dir = root.join(name);
    std::fs::create_dir_all(profile_dir.join("browsers/chromium/Default")).expect("profile dir");
    let now = chrono::Utc::now().to_rfc3339();
    std::fs::write(
        profile_dir.join("metadata.json"),
        serde_json::to_vec_pretty(&json!({
            "schemaVersion": 1,
            "profileName": name,
            "description": null,
            "createdAt": now,
            "updatedAt": now,
            "createdBy": ["ah-cli-test"],
            "loginExpectations": []
        }))
        .expect("metadata"),
    )
    .expect("write metadata");
}

/// The daemon's scheduler over `world`'s registry with `collector` as its
/// only collector, a manual clock and the browser collector enabled.
struct Daemon {
    database: Arc<Database>,
    scheduler: AccountLimitsScheduler,
    clock: Arc<ManualClock>,
}

impl Daemon {
    fn start(world: &World, collector: Arc<BrowserPageCollector>, refresh_enabled: bool) -> Self {
        let settings = AccountLimitsSettings {
            refresh_enabled,
            collectors: vec![AccountLimitsCollectorKind::BrowserPage],
            browser_enabled: true,
            ..AccountLimitsSettings::default()
        };
        let clock = Arc::new(ManualClock::new(now_ms()));
        let database = world.database.clone();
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

    async fn windows(&self, account_id: &str) -> Vec<WindowValues> {
        self.store()
            .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
            .await
            .expect("latest windows")
            .into_iter()
            .map(|row| row.values)
            .collect()
    }

    async fn state(&self, account_id: &str) -> CollectorStateRow {
        self.store()
            .collector_state(
                DEFAULT_TENANT_ID,
                account_id,
                BROWSER_PAGE_COLLECTOR.as_str(),
            )
            .await
            .expect("collector state")
            .expect("a collector state row")
    }
}

fn called(outcome: &ManualRefreshOutcome) -> (CollectorOutcome, usize) {
    match outcome {
        ManualRefreshOutcome::Called {
            collector,
            outcome,
            windows,
        } => {
            assert_eq!(*collector, BROWSER_PAGE_COLLECTOR.as_str());
            (*outcome, *windows)
        }
        other => panic!("the collector was not called: {other:?}"),
    }
}

/// `(kind, scope, used percent ×100, reset)` of every browser window, sorted;
/// the 5-hour-limit markers (milestone AL48) left out ([`five_hour_markers`]).
fn summary(windows: &[WindowValues]) -> Vec<(WindowKind, String, Option<i64>, Option<i64>)> {
    let mut rows: Vec<_> = windows
        .iter()
        .inspect(|window| assert_eq!(window.source, LimitSource::BrowserPage, "{window:?}"))
        .filter(|window| !is_five_hour_limit_marker(window.window_kind, &window.scope))
        .map(|window| {
            (
                window.window_kind,
                window.scope.clone(),
                window.used_percent.map(|percent| (percent * 100.0).round() as i64),
                window.reset_at_ms,
            )
        })
        .collect();
    rows.sort_by(|a, b| (a.0.as_str(), &a.1).cmp(&(b.0.as_str(), &b.1)));
    rows
}

/// `(scope, verdict)` of every 5-hour-limit marker (milestone AL48), sorted.
fn five_hour_markers(windows: &[WindowValues]) -> Vec<(String, String)> {
    let mut markers: Vec<(String, String)> = windows
        .iter()
        .filter(|window| is_five_hour_limit_marker(window.window_kind, &window.scope))
        .map(|window| {
            (
                window.scope.clone(),
                window.label.clone().unwrap_or_default(),
            )
        })
        .collect();
    markers.sort();
    markers
}

fn source_details(windows: &[WindowValues]) -> Vec<String> {
    let mut details: Vec<String> =
        windows.iter().filter_map(|window| window.source_detail.clone()).collect();
    details.sort();
    details.dedup();
    details
}

/// Real Chromium through the automation host on the Claude fixture page:
/// the 5-hour, weekly and per-model weekly windows are recorded apart, none
/// summed, through the page's JSON and, with the JSON route removed, through
/// the DOM meters; the run's instance is gone afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_browser_collector_reads_claude_usage_page_windows() {
    require_automation_host!("e2e_browser_collector_reads_claude_usage_page_windows");
    let world = World::new(&[(AgentSoftware::Claude, "work-a", "work-a-profile")]).await;
    let daemon = Daemon::start(&world, world.collector(Arc::new(world.runner())), false);
    let expected = vec![
        (
            WindowKind::Rolling5h,
            String::new(),
            Some(3700),
            Some(ms(FIVE_HOUR_RESET)),
        ),
        (
            WindowKind::Weekly,
            String::new(),
            Some(1200),
            Some(ms(WEEK_RESET)),
        ),
        (
            WindowKind::Weekly,
            "opus".to_string(),
            Some(500),
            Some(ms(WEEK_RESET)),
        ),
    ];

    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    // Three windows; the 5-hour-limit marker (AL48) is recorded with them
    // but is no window, so the refresh does not count it.
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    assert_eq!(summary(&windows), expected);
    assert_eq!(
        five_hour_markers(&windows),
        vec![(FIVE_HOUR_LIMIT_API_SCOPE.to_string(), "present".to_string())],
        "the page's JSON shows the 5-hour limit"
    );
    assert_eq!(
        source_details(&windows),
        vec!["/api/organizations/{org}/usage".to_string()]
    );
    let report = world.report();
    assert_eq!(report.page_loads.get("claude"), Some(&1));
    assert_eq!(
        report.json_calls.get("claude"),
        Some(&2),
        "the org lookup, then the usage JSON"
    );
    assert_eq!(world.instances_left(), 0, "the run's instance was killed");

    // The DOM fallback, 16 minutes later (the account's spacing).
    world.script(BrowserUsageScript::default().with(BrowserSite::Claude, PageMode::NoJson));
    daemon.clock.advance(Duration::from_secs(16 * 60));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    // Three windows; the 5-hour-limit marker (AL48) is recorded with them
    // but is no window, so the refresh does not count it.
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    assert_eq!(
        summary(&windows),
        expected,
        "the DOM meters read the same windows"
    );
    assert!(
        five_hour_markers(&windows).contains(&(
            FIVE_HOUR_LIMIT_PAGE_SCOPE.to_string(),
            "present".to_string()
        )),
        "the page draws its Current session bar"
    );
    // Every window the DOM read, its marker included, names the page; the
    // JSON route's marker of the first run stays under its own signal.
    let dom: Vec<WindowValues> = windows
        .iter()
        .filter(|window| window.scope != FIVE_HOUR_LIMIT_API_SCOPE)
        .cloned()
        .collect();
    assert_eq!(source_details(&dom), vec!["/settings/usage".to_string()]);
    for window in &windows {
        let text = format!("{window:?}");
        for marker in BROWSER_PAGE_MARKERS {
            assert!(
                !text.contains(marker),
                "a page identifier reached the store"
            );
        }
    }
}

/// Milestone AL48: the browser collector recognises a verified Claude
/// account (the "live check" of the usage page, here against the invented
/// fixture page; NEEDS-LIVE for a real one). Through the page's JSON, a body
/// with no `five_hour` and no `session` entry in `limits[]` records the
/// usage-API marker `absent` beside the weekly windows; through the DOM
/// fallback, a page without its "Current session" bar records the page
/// marker `absent`. No 5-hour window is invented by either route; a later
/// normal page flips the API marker back to `present`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al48_browser_collector_reads_a_verified_claude_page_as_no_five_hour_limit() {
    require_automation_host!(
        "e2e_al48_browser_collector_reads_a_verified_claude_page_as_no_five_hour_limit"
    );
    let world = World::new(&[(AgentSoftware::Claude, "work-a", "work-a-profile")]).await;
    let daemon = Daemon::start(&world, world.collector(Arc::new(world.runner())), false);
    let weekly = vec![
        (
            WindowKind::Weekly,
            String::new(),
            Some(1200),
            Some(ms(WEEK_RESET)),
        ),
        (
            WindowKind::Weekly,
            "opus".to_string(),
            Some(500),
            Some(ms(WEEK_RESET)),
        ),
    ];

    world.script(BrowserUsageScript::default().with(BrowserSite::Claude, PageMode::Verified));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    // The two weekly windows; the marker is recorded but not counted.
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 2), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    assert_eq!(
        summary(&windows),
        weekly,
        "the weekly windows, no 5-hour window"
    );
    assert_eq!(
        five_hour_markers(&windows),
        vec![(FIVE_HOUR_LIMIT_API_SCOPE.to_string(), "absent".to_string())]
    );

    // The DOM fallback of the same page, 16 minutes later.
    world.script(BrowserUsageScript::default().with(BrowserSite::Claude, PageMode::VerifiedNoJson));
    daemon.clock.advance(Duration::from_secs(16 * 60));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 2), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    assert_eq!(summary(&windows), weekly);
    assert_eq!(
        five_hour_markers(&windows),
        vec![
            (FIVE_HOUR_LIMIT_API_SCOPE.to_string(), "absent".to_string()),
            (FIVE_HOUR_LIMIT_PAGE_SCOPE.to_string(), "absent".to_string()),
        ]
    );

    // The page shows its Current session bar again: the API marker flips
    // back to `present`, and the 5-hour window is recorded.
    world.script(BrowserUsageScript::default());
    daemon.clock.advance(Duration::from_secs(16 * 60));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    assert!(
        five_hour_markers(&windows)
            .contains(&(FIVE_HOUR_LIMIT_API_SCOPE.to_string(), "present".to_string()))
    );
    assert!(summary(&windows).iter().any(|(kind, ..)| *kind == WindowKind::Rolling5h));
    assert_eq!(world.instances_left(), 0, "every run's instance was killed");
}

/// Milestone AL50: real Chromium through the automation host on the Claude
/// fixture page whose JSON carries its windows only in `limits[]`
/// (`PageMode::LimitsOnly`, invented): the page variant `claude_json_v2`
/// stores the 5-hour, weekly and per-model weekly windows with the JSON
/// route as their `source_detail` and the usage-API marker `present`; the
/// unknown kind adds nothing. With an empty `limits[]`
/// (`PageMode::LimitsEmpty`) the run ends `ok` and stores nothing: the
/// earlier rows stay, and nothing drifts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al50_browser_collector_records_a_limits_only_claude_page() {
    require_automation_host!("e2e_al50_browser_collector_records_a_limits_only_claude_page");
    let world = World::new(&[(AgentSoftware::Claude, "work-a", "work-a-profile")]).await;
    let daemon = Daemon::start(&world, world.collector(Arc::new(world.runner())), false);

    world.script(BrowserUsageScript::default().with(BrowserSite::Claude, PageMode::LimitsOnly));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    let windows = daemon.windows("claude:work-a").await;
    assert_eq!(
        summary(&windows),
        vec![
            (
                WindowKind::Rolling5h,
                String::new(),
                Some(3700),
                Some(ms(FIVE_HOUR_RESET)),
            ),
            (
                WindowKind::Weekly,
                String::new(),
                Some(1200),
                Some(ms(WEEK_RESET)),
            ),
            (
                WindowKind::Weekly,
                "opus".to_string(),
                Some(500),
                Some(ms(WEEK_RESET)),
            ),
        ]
    );
    assert_eq!(
        five_hour_markers(&windows),
        vec![(FIVE_HOUR_LIMIT_API_SCOPE.to_string(), "present".to_string())]
    );
    assert_eq!(
        source_details(&windows),
        vec!["/api/organizations/{org}/usage".to_string()]
    );
    let state = daemon.state("claude:work-a").await;
    assert_eq!(state.last_variant.as_deref(), Some("claude_json_v2"));

    // An empty `limits[]`, 16 minutes later (the account's spacing): no
    // subscription windows.
    world.script(BrowserUsageScript::default().with(BrowserSite::Claude, PageMode::LimitsEmpty));
    daemon.clock.advance(Duration::from_secs(16 * 60));
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 0), "{outcome:?}");
    assert_eq!(
        daemon.windows("claude:work-a").await,
        windows,
        "the earlier rows are unchanged"
    );
    let state = daemon.state("claude:work-a").await;
    assert_eq!(state.last_outcome, Some(CollectorOutcome::Ok));
    assert_eq!(state.last_error_code, None, "nothing drifted");
    assert_eq!(state.last_variant.as_deref(), Some("claude_json_v2"));
    assert_eq!(world.instances_left(), 0, "every run's instance was killed");
}

/// The ChatGPT, Cursor and Grok fixture pages yield their windows through
/// the in-page JSON. With the JSON route removed, the ChatGPT and Cursor DOM
/// fallbacks yield the same windows, and Grok yields no window and no error.
/// An unknown page layout is drift, with no window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_browser_collector_reads_chatgpt_cursor_and_grok_usage() {
    require_automation_host!("e2e_browser_collector_reads_chatgpt_cursor_and_grok_usage");
    let world = World::new(&[
        (AgentSoftware::Codex, "work-b", "work-b-profile"),
        (AgentSoftware::CursorCli, "work-c", "work-c-profile"),
        (AgentSoftware::Grok, "work-d", "work-d-profile"),
        (AgentSoftware::Claude, "work-e", "work-e-profile"),
    ])
    .await;
    // Every capture the real runner answers is kept, to show what leaves the
    // page.
    let runner = Arc::new(RecordingRunner {
        inner: world.runner(),
        payloads: std::sync::Mutex::new(Vec::new()),
    });
    let daemon = Daemon::start(&world, world.collector(runner.clone()), false);
    let chatgpt = vec![
        (
            WindowKind::Rolling5h,
            String::new(),
            Some(2300),
            Some(ms(FIVE_HOUR_RESET)),
        ),
        (
            WindowKind::Weekly,
            String::new(),
            Some(4700),
            Some(ms(WEEK_RESET)),
        ),
    ];
    let cursor = vec![
        (
            WindowKind::Monthly,
            "gpt_3_5_turbo".to_string(),
            None,
            Some(ms(CURSOR_CYCLE_END)),
        ),
        (
            WindowKind::Monthly,
            "gpt_4".to_string(),
            Some(2400),
            Some(ms(CURSOR_CYCLE_END)),
        ),
    ];

    for (account, windows) in [
        ("codex:work-b", 2),
        ("cursor-cli:work-c", 2),
        ("grok:work-d", 1),
    ] {
        let outcome = daemon.scheduler.refresh_account(account).await;
        assert_eq!(
            called(&outcome),
            (CollectorOutcome::Ok, windows),
            "{account}: {outcome:?}"
        );
    }
    assert_eq!(summary(&daemon.windows("codex:work-b").await), chatgpt);
    assert_eq!(summary(&daemon.windows("cursor-cli:work-c").await), cursor);
    let grok = daemon.windows("grok:work-d").await;
    assert_eq!(
        summary(&grok),
        vec![(WindowKind::Other, String::new(), Some(2500), None)]
    );
    assert_eq!(grok[0].window_seconds, Some(7_200));
    let report = world.report();
    assert_eq!(
        report.json_calls.get("chatgpt"),
        Some(&2),
        "the session, then the usage"
    );
    assert_eq!(report.json_calls.get("grok"), Some(&1));
    // The ChatGPT web session's access token (the fixture's usage route
    // accepted it as the bearer, so the page did fetch and use it) stays in
    // the page: it is in no capture the daemon received, nor in the daemon
    // database or the automation-session registry the runs wrote.
    let payloads = runner.payloads.lock().expect("payloads").clone();
    assert_eq!(payloads.len(), 3);
    for payload in &payloads {
        assert!(
            !payload.to_string().contains(CHATGPT_SESSION_ACCESS_TOKEN),
            "a capture carried the session token"
        );
    }
    assert!(
        !tree_contains(world.dir.path(), CHATGPT_SESSION_ACCESS_TOKEN.as_bytes()),
        "the session token reached the daemon's files"
    );

    // The JSON routes gone: the DOM, and Grok's absence of a source.
    world.script(
        BrowserUsageScript::default()
            .with(BrowserSite::Chatgpt, PageMode::NoJson)
            .with(BrowserSite::Cursor, PageMode::NoJson)
            .with(BrowserSite::Grok, PageMode::NoJson)
            .with(BrowserSite::Claude, PageMode::Drifted),
    );
    daemon.clock.advance(Duration::from_secs(16 * 60));
    for (account, windows) in [
        ("codex:work-b", 2),
        ("cursor-cli:work-c", 2),
        ("grok:work-d", 0),
    ] {
        let outcome = daemon.scheduler.refresh_account(account).await;
        assert_eq!(
            called(&outcome),
            (CollectorOutcome::Ok, windows),
            "{account}: {outcome:?}"
        );
    }
    let dom = daemon.windows("codex:work-b").await;
    assert_eq!(summary(&dom), chatgpt);
    assert_eq!(
        source_details(&dom),
        vec!["/codex/settings/usage".to_string()]
    );
    let dom = daemon.windows("cursor-cli:work-c").await;
    assert_eq!(summary(&dom), cursor);
    assert_eq!(source_details(&dom), vec!["/dashboard".to_string()]);
    let grok_state = daemon.state("grok:work-d").await;
    assert_eq!(grok_state.last_outcome, Some(CollectorOutcome::Ok));
    assert_eq!(
        grok_state.last_error_code, None,
        "no limit source is not an error"
    );

    // Milestone AL24: each account's collector state names the variant its
    // last page read through, the DOM fallback a variant of its own.
    for (account, variant) in [
        ("codex:work-b", "chatgpt_dom_meters_v1"),
        ("cursor-cli:work-c", "cursor_dom_meters_v1"),
    ] {
        assert_eq!(
            daemon.state(account).await.last_variant.as_deref(),
            Some(variant),
            "{account}"
        );
    }

    // An unknown layout: drift, no window, an unknown variant.
    let outcome = daemon.scheduler.refresh_account("claude:work-e").await;
    assert_eq!(
        called(&outcome),
        (CollectorOutcome::Drift, 0),
        "{outcome:?}"
    );
    assert!(daemon.windows("claude:work-e").await.is_empty());
    assert_eq!(
        daemon.state("claude:work-e").await.last_variant.as_deref(),
        Some("unknown")
    );
    assert_eq!(world.instances_left(), 0);
}

/// Milestone AL24 (spec § Collector health, "Variant recognition"): real
/// Chromium through the automation host on an unknown-variant fixture page
/// yields `Drift` with `unknown_variant`, writes no window and sets
/// `last_variant` to `unknown`; the known-variant page in the same run
/// records its windows and its variant id. The unknown pages: claude.ai's
/// organization lookup answering an unknown JSON shape (the runtime answers
/// `unknown_variant` rather than falling back to the DOM) and grok.com's
/// usage JSON of an unknown shape (the daemon's variants refuse it). A page
/// of an unknown layout (the DOM leg) is
/// `e2e_browser_collector_reads_chatgpt_cursor_and_grok_usage`'s last step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_browser_collector_refuses_an_unknown_page_variant() {
    require_automation_host!("e2e_browser_collector_refuses_an_unknown_page_variant");
    let world = World::new(&[
        (AgentSoftware::Claude, "work-a", "work-a-profile"),
        (AgentSoftware::Claude, "work-e", "work-e-profile"),
        (AgentSoftware::Grok, "work-d", "work-d-profile"),
    ])
    .await;
    let daemon = Daemon::start(&world, world.collector(Arc::new(world.runner())), false);

    // The known variant: the page's usage JSON: three windows counted, and
    // four rows stored with the 5-hour-limit marker (AL48).
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    assert_eq!(daemon.windows("claude:work-a").await.len(), 4);
    assert_eq!(
        daemon.state("claude:work-a").await.last_variant.as_deref(),
        Some("claude_json_v1")
    );

    // claude.ai's unknown lookup JSON, then Grok's unknown usage JSON:
    // drift, no window, `unknown`.
    for (site, account, mode) in [
        (BrowserSite::Claude, "claude:work-e", PageMode::DriftedJson),
        (BrowserSite::Grok, "grok:work-d", PageMode::DriftedJson),
    ] {
        world.script(BrowserUsageScript::default().with(site, mode));
        daemon.clock.advance(Duration::from_secs(16 * 60));
        let outcome = daemon.scheduler.refresh_account(account).await;
        assert_eq!(
            called(&outcome),
            (CollectorOutcome::Drift, 0),
            "{mode:?}: {outcome:?}"
        );
        assert!(
            daemon.windows(account).await.is_empty(),
            "{mode:?}: no window"
        );
        let state = daemon.state(account).await;
        assert_eq!(
            state.last_outcome,
            Some(CollectorOutcome::Drift),
            "{mode:?}"
        );
        assert_eq!(state.last_error_code.as_deref(), Some("drift"), "{mode:?}");
        assert_eq!(state.last_variant.as_deref(), Some("unknown"), "{mode:?}");
        // The drifted account's state is its own: `work-a` keeps its variant.
        assert_eq!(
            daemon.state("claude:work-a").await.last_variant.as_deref(),
            Some("claude_json_v1"),
            "{mode:?}"
        );
    }
    assert_eq!(world.instances_left(), 0);
}
/// A fixture that redirects to a login page yields `SignedOut`. The login
/// page records no input event and no form submission.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_browser_collector_reports_signed_out_without_touching_login_form() {
    require_automation_host!(
        "e2e_browser_collector_reports_signed_out_without_touching_login_form"
    );
    let world = World::new(&[
        (AgentSoftware::Claude, "work-a", "work-a-profile"),
        (AgentSoftware::Codex, "work-b", "work-b-profile"),
    ])
    .await;
    world.script(
        BrowserUsageScript::default()
            .with(BrowserSite::Claude, PageMode::SignedOut)
            .with(BrowserSite::Chatgpt, PageMode::SignedOut),
    );
    let daemon = Daemon::start(&world, world.collector(Arc::new(world.runner())), false);
    // A manual refresh that ends signed out reports the stop (a costlier
    // collector could have served; there is none), and the collector's
    // state says how its run ended.
    let stopped = ManualRefreshOutcome::Refused(RefreshRefusal::Stopped {
        outcome: CollectorOutcome::SignedOut,
    });
    for account in ["claude:work-a", "codex:work-b"] {
        let outcome = daemon.scheduler.refresh_account(account).await;
        assert_eq!(outcome, stopped, "{account}");
        let state = daemon.state(account).await;
        assert_eq!(
            state.last_outcome,
            Some(CollectorOutcome::SignedOut),
            "{account}"
        );
        assert_eq!(state.last_error_code.as_deref(), Some("signed_out"));
        assert!(daemon.windows(account).await.is_empty());
    }
    let report = world.report();
    assert_eq!(
        report.login_page_loads, 2,
        "both pages landed on the login page: {report:?}"
    );
    assert_eq!(
        report.login_events,
        Vec::<String>::new(),
        "no input reached the login page"
    );
    assert_eq!(report.login_submissions, 0, "no form was submitted");
    assert_eq!(
        report.json_calls.get("claude"),
        None,
        "a login page ends the run"
    );
    // A signed-out stop: no further run (no page load) until the
    // credential changes.
    let again = daemon.scheduler.refresh_account("claude:work-a").await;
    assert_eq!(again, stopped);
    assert_eq!(
        world.report().page_loads,
        report.page_loads,
        "the stop loads no page"
    );
}

/// Keeps every capture the real runner answers (a decorator: every run still
/// goes through the real browser).
struct RecordingRunner {
    inner: AhBrowserRunner,
    payloads: std::sync::Mutex<Vec<Value>>,
}

#[async_trait]
impl BrowserRunner for RecordingRunner {
    fn profile_dir(&self, profile: &str) -> Option<PathBuf> {
        self.inner.profile_dir(profile)
    }

    async fn capture(
        &self,
        profile: &str,
        service: BrowserService,
    ) -> Result<Value, BrowserRunError> {
        let result = self.inner.capture(profile, service).await;
        if let Ok(payload) = &result {
            self.payloads.lock().expect("payloads").push(payload.clone());
        }
        result
    }
}

/// Whether any regular file under `dir`, except the browser profiles (where
/// the page's session legitimately lives, in its browser data), contains
/// `needle`.
fn tree_contains(dir: &Path, needle: &[u8]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                path.file_name().is_none_or(|name| name != "profiles")
                    && tree_contains(&path, needle)
            }
            Ok(kind) if kind.is_file() => std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle)),
            _ => false,
        }
    })
}

/// Counts the runs of the real runner in flight.
struct CountingRunner {
    inner: AhBrowserRunner,
    in_flight: AtomicUsize,
    most_in_flight: AtomicUsize,
    runs: AtomicUsize,
}

#[async_trait]
impl BrowserRunner for CountingRunner {
    fn profile_dir(&self, profile: &str) -> Option<PathBuf> {
        self.inner.profile_dir(profile)
    }

    async fn capture(
        &self,
        profile: &str,
        service: BrowserService,
    ) -> Result<Value, BrowserRunError> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_in_flight.fetch_max(now, Ordering::SeqCst);
        self.runs.fetch_add(1, Ordering::SeqCst);
        let result = self.inner.capture(profile, service).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

/// Three accounts due at once run one at a time. The same account is not
/// collected again within 15 minutes (injected clock). A locked profile
/// reschedules without loading a page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_browser_collector_paces_runs_per_device_and_account() {
    require_automation_host!("test_browser_collector_paces_runs_per_device_and_account");
    let world = World::new(&[
        (AgentSoftware::Claude, "work-a", "work-a-profile"),
        (AgentSoftware::Codex, "work-b", "work-b-profile"),
        (AgentSoftware::CursorCli, "work-c", "work-c-profile"),
    ])
    .await;
    let runner = Arc::new(CountingRunner {
        inner: world.runner(),
        in_flight: AtomicUsize::new(0),
        most_in_flight: AtomicUsize::new(0),
        runs: AtomicUsize::new(0),
    });
    let daemon = Daemon::start(&world, world.collector(runner.clone()), true);

    let report = daemon.scheduler.tick().await;
    assert_eq!(report.calls, 3, "{report:?}");
    assert_eq!(runner.runs.load(Ordering::SeqCst), 3);
    assert_eq!(
        runner.most_in_flight.load(Ordering::SeqCst),
        1,
        "one browser run at a time"
    );
    let first_attempt = daemon.state("claude:work-a").await.last_attempt_at_ms.expect("attempt");

    // Ten minutes on, nothing runs: not unattended, not on request.
    daemon.clock.advance(Duration::from_secs(10 * 60));
    let report = daemon.scheduler.tick().await;
    assert_eq!(report.calls, 0, "{report:?}");
    match daemon.scheduler.refresh_account("claude:work-a").await {
        ManualRefreshOutcome::Refused(RefreshRefusal::Backoff { until_ms }) => {
            assert_eq!(until_ms, first_attempt + 15 * MINUTE_MS);
        }
        other => panic!("expected the 15-minute spacing, got {other:?}"),
    }
    assert_eq!(runner.runs.load(Ordering::SeqCst), 3);

    // Sixteen minutes on, the account runs again; a locked profile does not.
    daemon.clock.advance(Duration::from_secs(6 * 60));
    let lock = world.hold_profile("work-c-profile");
    let cursor_pages = world.report().page_loads.get("cursor").copied();
    let outcome = daemon.scheduler.refresh_account("cursor-cli:work-c").await;
    assert_eq!(
        called(&outcome),
        (CollectorOutcome::Error, 0),
        "{outcome:?}"
    );
    let state = daemon.state("cursor-cli:work-c").await;
    assert_eq!(state.last_error_code.as_deref(), Some("profile_locked"));
    assert!(
        state.backoff_until_ms.is_some_and(|until| until > daemon.clock_now()),
        "a locked profile reschedules: {state:?}"
    );
    assert_eq!(
        world.report().page_loads.get("cursor").copied(),
        cursor_pages,
        "no page loaded"
    );
    assert_eq!(
        runner.runs.load(Ordering::SeqCst),
        3,
        "the lock is checked before any run"
    );
    std::fs::remove_file(lock).expect("release the lock");
    let outcome = daemon.scheduler.refresh_account("claude:work-a").await;
    // Three windows; the 5-hour-limit marker (AL48) is recorded with them
    // but is no window, so the refresh does not count it.
    assert_eq!(called(&outcome), (CollectorOutcome::Ok, 3), "{outcome:?}");
    assert_eq!(world.instances_left(), 0);
}

impl Daemon {
    fn clock_now(&self) -> i64 {
        use ah_rest_server::account_limits::scheduler::SchedulerClock as _;
        self.clock.now_ms()
    }
}

/// With `chat_backfill_cursors.throttled_until` open for (chatgpt,
/// work-a-profile), the collector loads no page and reschedules to its end.
/// When the fixture throttles the collector with `Retry-After: 600`,
/// `throttled_until` for the pair becomes at least now + 600 s, and the
/// backfill's `open_throttle_window` then returns it; the cursor columns,
/// `last_outcome` and `deferred_count` are unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_browser_collector_and_backfill_share_profile_throttle() {
    require_automation_host!("test_browser_collector_and_backfill_share_profile_throttle");
    let world = World::new(&[(AgentSoftware::Codex, "work-a", "work-a-profile")]).await;
    let daemon = Daemon::start(&world, world.collector(Arc::new(world.runner())), false);
    let start_ms = daemon.clock_now();

    // The backfill's own throttle stop, written the way the backfill writes
    // it, and its cursor.
    let store = EncryptedChatHistoryStore::open_with_master_key(
        world.database.pool().clone(),
        SymmetricKey::generate(),
    )
    .await
    .expect("the chat-history store");
    let window_end =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(start_ms + 5 * MINUTE_MS)
            .expect("a time")
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    store
        .record_backfill_sweep_outcome(
            "chatgpt",
            "work-a-profile",
            &BackfillSweepState {
                throttled_until: Some(window_end.clone()),
                last_outcome: Some("throttled".to_string()),
                deferred_count: 3,
            },
        )
        .await
        .expect("the backfill's throttle stop");
    sqlx::query(
        "UPDATE chat_backfill_cursors SET high_watermark_conv_id = 'conv-fixture-al13-hw', \
         oldest_backfilled_conv_id = 'conv-fixture-al13-old', total_synced_conversations = 12, \
         backfill_complete = 1 WHERE provider = 'chatgpt' AND profile_name = 'work-a-profile'",
    )
    .execute(world.database.pool())
    .await
    .expect("the cursor");
    let cursor_columns = || async {
        let row = sqlx::query(
            "SELECT high_watermark_conv_id, oldest_backfilled_conv_id, \
             total_synced_conversations, backfill_complete FROM chat_backfill_cursors \
             WHERE provider = 'chatgpt' AND profile_name = 'work-a-profile'",
        )
        .fetch_one(world.database.pool())
        .await
        .expect("the cursor row");
        (
            row.try_get::<Option<String>, _>("high_watermark_conv_id").expect("hw"),
            row.try_get::<Option<String>, _>("oldest_backfilled_conv_id").expect("old"),
            row.try_get::<i64, _>("total_synced_conversations").expect("total"),
            row.try_get::<i64, _>("backfill_complete").expect("complete"),
        )
    };
    let cursor_before = cursor_columns().await;

    // The open window: no page, rescheduled to its end.
    let outcome = daemon.scheduler.refresh_account("codex:work-a").await;
    assert_eq!(
        called(&outcome),
        (CollectorOutcome::Throttled, 0),
        "{outcome:?}"
    );
    let report = world.report();
    assert_eq!(
        report.page_loads.get("chatgpt"),
        None,
        "no page loaded: {report:?}"
    );
    assert_eq!(report.json_calls.get("chatgpt"), None);
    let state = daemon.state("codex:work-a").await;
    assert_eq!(
        state.backoff_until_ms,
        Some(ms(&window_end)),
        "rescheduled to the window's end"
    );

    // The window over (and the account's spacing), the provider throttles
    // the collector itself.
    world.script(BrowserUsageScript::default().with(
        BrowserSite::Chatgpt,
        PageMode::Throttled {
            retry_after_secs: 600,
        },
    ));
    daemon.clock.advance(Duration::from_secs(16 * 60));
    let throttled_at = daemon.clock_now();
    let outcome = daemon.scheduler.refresh_account("codex:work-a").await;
    assert_eq!(
        called(&outcome),
        (CollectorOutcome::Throttled, 0),
        "{outcome:?}"
    );
    assert_eq!(world.report().page_loads.get("chatgpt"), Some(&1));
    let until = BrowserProfileThrottle::new(world.database.pool())
        .throttled_until("chatgpt", "work-a-profile")
        .await
        .expect("read")
        .expect("a window");
    assert!(
        until.timestamp_millis() >= throttled_at + 600_000,
        "the window covers the Retry-After: {until} vs {throttled_at}"
    );
    let state = daemon.state("codex:work-a").await;
    assert_eq!(state.backoff_until_ms, Some(throttled_at + 600_000));

    // The backfill sees it and does not start; its own columns are as it
    // left them.
    let sweep = store
        .get_backfill_sweep_state("chatgpt", "work-a-profile")
        .await
        .expect("state");
    assert!(
        ah_cli::chat_history_cmd::open_throttle_window(&sweep, chrono::Utc::now()).is_some(),
        "the next backfill sweep waits: {sweep:?}"
    );
    assert_eq!(sweep.last_outcome.as_deref(), Some("throttled"));
    assert_eq!(sweep.deferred_count, 3);
    assert_eq!(cursor_columns().await, cursor_before);
    assert_eq!(world.instances_left(), 0);
}
