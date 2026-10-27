// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures of the fallback exercise tests (milestone AL23), shared by
//! `account_limits_scheduler.rs`, `account_limits_api.rs` and
//! `account_limits_breakage.rs` through `#[path]`.
//!
//! # Mocks
//!
//! - [`ScriptedFallback`] stands in for the agent-screen and browser
//!   collectors of `ah-cli` (`agent_screen_collector.rs`,
//!   `browser_page_collector.rs`). Their real runs start the AL19 fixture
//!   agent behind the capture proxy, or Chromium through the Electron
//!   automation host, which these daemon-path tests do not build; those runs
//!   are `ah-cli`'s e2e tests (AL13, AL19), and
//!   `crates/ah-cli/tests/account_limits_agent_screen.rs` exercises the real
//!   collector with the fixture agent at ratio 1. The scripted fallback
//!   renders the screen the AL19 fixture agent prints for `claude -p /usage`
//!   (`crates/mock-agent/src/bin/mock-agent-usage.rs`, `claude_print`) and
//!   reads it through the production screen parser (`read_screen`), so the
//!   variant, the windows and a drift are the parser's own, and it counts its
//!   launches as the fixture agent's launch log does.
//! - [`PageFallback`] (milestone AL26) stands in for the browser collector the
//!   same way, reading the `ah-cred-test-server` claude.ai usage body
//!   through the production page parser (`read_page`).
//! - [`UsageProvider`] is `ah-cred-test-server` replacing
//!   `api.anthropic.com` (no real accounts in CI, external determinism),
//!   called by the production Anthropic usage collector: the primary.
//!
//! Every value is invented.

#![allow(dead_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_account_limits::browser_pages::{BrowserService, PageReading, read_page};
use ah_account_limits::screens::{
    ScreenClock, ScreenInput, ScreenRoute, ScreenState, drift_detail, read_screen,
};
use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// What a [`ScriptedFallback`] shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FallbackScreen {
    /// The `claude -p /usage` lines for these shares and resets.
    Usage {
        /// The session window's share.
        session: f64,
        /// The weekly window's share.
        week: f64,
        /// The session window's reset, Unix milliseconds.
        session_reset_ms: i64,
        /// The weekly window's reset, Unix milliseconds.
        week_reset_ms: i64,
    },
    /// A screen no variant knows (the fixture agent's `"unknown"` script).
    Unknown,
}

/// A scripted fallback collector (module docs, "Mocks").
pub struct ScriptedFallback {
    id: &'static str,
    rank: CollectorRank,
    account_id: String,
    spacing: Option<Duration>,
    observed_after_ms: i64,
    run_time: Duration,
    screen: Mutex<FallbackScreen>,
    launches: AtomicUsize,
}

impl ScriptedFallback {
    /// A fallback `id` of `rank` for the account `account_id` only, showing
    /// `screen`.
    pub fn new(
        id: &'static str,
        rank: CollectorRank,
        account_id: &str,
        screen: FallbackScreen,
    ) -> Self {
        Self {
            id,
            rank,
            account_id: account_id.to_string(),
            spacing: None,
            observed_after_ms: 0,
            run_time: Duration::ZERO,
            screen: Mutex::new(screen),
            launches: AtomicUsize::new(0),
        }
    }

    /// With its own pacing (the real fallbacks wait 15 minutes per account).
    pub fn paced(mut self, spacing: Duration) -> Self {
        self.spacing = Some(spacing);
        self
    }

    /// Reading its screen `by_ms` after the run starts, as a real agent or
    /// browser run takes a while: its observations are then newer than the
    /// primary's of the same tick, so the store's merge rule would put them
    /// in the latest windows if they were ever recorded.
    pub fn observed_after(mut self, by_ms: i64) -> Self {
        self.observed_after_ms = by_ms;
        self
    }

    /// Taking `run_time` (real time) per run, as a real agent or browser run
    /// takes seconds: other accounts' turns of the same tick go on meanwhile.
    pub fn taking(mut self, run_time: Duration) -> Self {
        self.run_time = run_time;
        self
    }

    /// Show `screen` from the next run on.
    pub fn show(&self, screen: FallbackScreen) {
        *self.screen.lock().expect("screen") = screen;
    }

    /// How many runs ("agent launches") were made.
    pub fn launches(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }
}

/// `wUt(resets_at, tz, hour, alwaysShowDate)` as the fixture agent prints it:
/// `Jan 15, 11:17am (UTC)`.
fn claude_reset(at_ms: i64) -> String {
    let at: DateTime<Utc> = DateTime::from_timestamp_millis(at_ms).expect("a reset time");
    let clock = if at.format("%M").to_string() == "00" {
        at.format("%-I%P").to_string()
    } else {
        at.format("%-I:%M%P").to_string()
    };
    format!("{}, {clock} (UTC)", at.format("%b %-d"))
}

/// The text the AL19 fixture agent prints for `claude -p /usage`.
pub fn screen_text(screen: FallbackScreen) -> String {
    match screen {
        FallbackScreen::Usage {
            session,
            week,
            session_reset_ms,
            week_reset_ms,
        } => format!(
            "You are currently using your subscription to power your Claude Code usage\n\n\
             Current session: {}% used · resets {}\n\
             Current week (all models): {}% used · resets {}\n",
            session.floor(),
            claude_reset(session_reset_ms),
            week.floor(),
            claude_reset(week_reset_ms),
        ),
        FallbackScreen::Unknown => "Plan usage\n  Session   37 percent   resets at 15:00\n".into(),
    }
}

#[async_trait]
impl AccountLimitCollector for ScriptedFallback {
    fn id(&self) -> CollectorId {
        CollectorId(self.id)
    }
    fn rank(&self) -> CollectorRank {
        self.rank
    }
    fn supports(&self, account: &AccountRef) -> bool {
        account.account_id == self.account_id
    }
    fn host(&self, _account: &AccountRef) -> String {
        format!("{}.example.invalid", self.id.replace(['.', '_'], "-"))
    }
    fn min_spacing(&self) -> Option<Duration> {
        self.spacing
    }
    /// The fixture agent's version, for an `agent_output` report.
    async fn component_version(&self, _account: &AccountRef) -> Option<String> {
        Some("2.1.300".to_string())
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        if !self.run_time.is_zero() {
            tokio::time::sleep(self.run_time).await;
        }
        let screen = *self.screen.lock().expect("screen");
        let observed_at_ms = ctx.now_ms.saturating_add(self.observed_after_ms);
        let route = ScreenRoute::ClaudePrintUsage;
        let read = read_screen(
            route,
            &ScreenInput::new(screen_text(screen), ScreenClock::utc(observed_at_ms)),
        )
        .map_err(|error| CollectError::drift(route.surface().id(), drift_detail(&error)))?;
        let ScreenState::Reading { windows, .. } = read.state else {
            return Err(CollectError::SignedOut);
        };
        Ok(CollectedLimits {
            windows: windows
                .into_iter()
                .map(|window| {
                    window.into_observation(
                        &account.observed_account(),
                        &ctx.device_id,
                        observed_at_ms,
                        route,
                    )
                })
                .collect(),
            facts: None,
            retry_after: None,
            variant: Some(read.variant),
            member_drifts: Vec::new(),
        })
    }
}

/// `ah-cred-test-server` answering `/api/oauth/usage` (module docs).
pub struct UsageProvider {
    /// The fixture's state (its call counters).
    pub state: ah_cred_test_server::AppState,
    /// Its base URL.
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl UsageProvider {
    /// A provider answering with [`UsageProvider::answer`]'s body.
    pub async fn start() -> Self {
        let state =
            ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
        let (address, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self {
            state,
            url: format!("http://{address}"),
            task,
        }
    }

    /// Answer the usage endpoint with these shares and resets.
    pub fn answer(&self, session: f64, week: f64, session_reset_ms: i64, week_reset_ms: i64) {
        let iso = |at_ms: i64| {
            DateTime::<Utc>::from_timestamp_millis(at_ms)
                .expect("a reset time")
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        self.state
            .set_usage_script(ah_cred_test_server::usage::UsageScript::default().with(
                ah_cred_test_server::usage::UsageFixture::Anthropic,
                ah_cred_test_server::usage::UsageReply::json(serde_json::json!({
                    "five_hour": {"utilization": session, "resets_at": iso(session_reset_ms)},
                    "seven_day": {"utilization": week, "resets_at": iso(week_reset_ms)}
                })),
            ));
    }

    /// Answer the usage endpoint with `reply`.
    pub fn reply(&self, reply: ah_cred_test_server::usage::UsageReply) {
        self.state.set_usage_script(
            ah_cred_test_server::usage::UsageScript::default()
                .with(ah_cred_test_server::usage::UsageFixture::Anthropic, reply),
        );
    }

    /// Calls of the usage endpoint so far.
    pub fn calls(&self) -> u64 {
        self.state.usage_calls().get("anthropic").copied().unwrap_or(0)
    }
}

impl Drop for UsageProvider {
    fn drop(&mut self) {
        self.task.abort();
    }
}
/// The browser collector's reading of claude.ai's usage page (milestone AL26;
/// module docs, "Mocks"): the production page parser over the
/// `ah-cred-test-server` claude.ai body it is shown, its drift mapped as
/// the real collector maps it.
pub struct PageFallback {
    accounts: Vec<String>,
    body: Mutex<Value>,
    spacing: Option<Duration>,
    launches: AtomicUsize,
}

impl PageFallback {
    pub fn new(accounts: &[&str]) -> Self {
        Self {
            accounts: accounts.iter().map(|id| (*id).to_string()).collect(),
            body: Mutex::new(ah_cred_test_server::browser_usage::claude_usage_json()),
            spacing: None,
            launches: AtomicUsize::new(0),
        }
    }

    /// Paced like the real collector (15 minutes per account).
    pub fn paced(mut self) -> Self {
        self.spacing = Some(Duration::from_secs(15 * 60));
        self
    }

    /// Show a page no variant knows from the next run on.
    pub fn drift(&self) {
        *self.body.lock().unwrap() = json!({"usage_v3": {"session": {"pct": 37}}});
    }

    pub fn launches(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AccountLimitCollector for PageFallback {
    fn id(&self) -> CollectorId {
        CollectorId("browser_page")
    }
    fn rank(&self) -> CollectorRank {
        CollectorRank::BrowserPage
    }
    fn supports(&self, account: &AccountRef) -> bool {
        self.accounts.contains(&account.account_id)
    }
    fn host(&self, _account: &AccountRef) -> String {
        "claude-ai.example.invalid".to_string()
    }
    fn min_spacing(&self) -> Option<Duration> {
        self.spacing
    }
    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        let body = self.body.lock().unwrap().clone();
        let (variant, windows) = read_page(
            BrowserService::Claude,
            PageReading::Json {
                body: &body,
                now_ms: ctx.now_ms,
            },
        )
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
