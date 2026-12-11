// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser collector (`specs/Account-Limits-Dashboard.md` § Collectors,
//! "Rank 4: browser pages"; milestone AL13 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A rank-4 fallback: it reads an account's limits from the provider's own
//! usage page (claude.ai, chatgpt.com, cursor.com, grok.com) in the Agent
//! Harbor browser profile the registry names for the account, through `ah
//! browser run-script` in the Electron automation host, headless. The daemon
//! runtime injects it into the refresh scheduler beside the other collectors
//! ([`crate::daemon::account_limits_scheduler`]); it runs only when
//! `credentials.account-limits.browser-enabled` is true and `browser_page`
//! is in `collectors`, unattended or on a manual refresh.
//!
//! **Agent Harbor's own profiles only.** The profile is an Agent Browser
//! Profile under the Agent Harbor profile root
//! (`agent_browser_profiles::resolve_profile_dir`), signed in by Agent Harbor
//! itself. Nothing here reads the user's own browsers, their cookie or
//! password stores, or any credential file: the session never leaves the
//! profile, and the page's JSON is fetched from inside the page with the
//! page's own cookies.
//!
//! **One run.**
//!
//! 1. *The shared throttle.* The chat-history backfill drives the same
//!    profiles against claude.ai and chatgpt.com and records each throttle
//!    stop in `chat_backfill_cursors.throttled_until` for `(provider,
//!    profile)`. While that window is open the collector loads no page and
//!    answers `Throttled` until its end ([`BrowserProfileThrottle`]); an
//!    unreadable window fails closed, as the backfill's does.
//! 2. *A locked profile reschedules.* A profile another use holds (`ah
//!    browser`, a forwarding setup, a backfill: `browser_profile_lock.rs`)
//!    is not waited for: the run answers `Transport { code: "profile_locked"
//!    }`, which the scheduler backs off from.
//! 3. *Paced.* At most one browser collection runs on the device at a time
//!    (one pseudo host for the scheduler's per-host cap, and a lock here),
//!    each account waits [`ACCOUNT_SPACING`] between collections
//!    ([`AccountLimitCollector::min_spacing`]), and consecutive collections
//!    are spaced by the human-cadence idle pacing helper of AH-Browser M9
//!    (`ah_automation_pacing::pacing`), bounded by [`BrowserPacing`].
//! 4. *Headless, never logging in.* A fresh instance of the profile is
//!    created (`ah browser instance new`, never headed), the usage runtime's
//!    `capture()` runs in it (`ah browser run-script --instance`), and the
//!    instance is killed when the run ends, however it ends. A page that
//!    lands on a login page answers `SignedOut`; nothing is typed, clicked
//!    or submitted (`crates/ah-cli/src/browser_usage_runtime.js`).
//! 5. *Read through the variants.* The capture is parsed by
//!    `ah_account_limits::browser_pages` (exactly one known variant, the
//!    DOM fallback a variant of its own, every window or none); a drift is
//!    logged with the surface, the variant and the field class only.
//! 6. *A throttle reaches the backfill.* When the provider throttles the
//!    collector (a 429, its `Retry-After`, or a rate-limit page), the
//!    collector extends `throttled_until` for the pair to the later of the
//!    stored window and its own, touching no other column, so the next
//!    backfill sweep waits too.
//!
//! No page text, URL with an identifier, cookie or token is logged: the
//! run's envelope is parsed in memory and only fixed codes leave this
//! module.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_account_limits::browser_pages::{BrowserService, PageCapture, PageReading, read_page};
use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank, parse_retry_after,
};
use ah_local_db::chat_history::BrowserProfileThrottle;
use async_trait::async_trait;
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tracing::{debug, info};

/// The collector's id (`account_limit_collector_state.collector`).
pub const BROWSER_PAGE_COLLECTOR: CollectorId = CollectorId("browser_page");

/// The least time between two collections of one account (spec: 15
/// minutes).
pub const ACCOUNT_SPACING: Duration = Duration::from_secs(15 * 60);

/// The throttle window the collector records when the provider throttled it
/// without a `Retry-After` (a rate-limit page): the account's own spacing,
/// so neither job loads the site again before the collector would.
pub const DEFAULT_THROTTLE_WINDOW: Duration = ACCOUNT_SPACING;

/// The usage runtime's own bound on the page script (`ah browser run-script
/// --timeout`).
pub const SCRIPT_TIMEOUT_SECS: u64 = 60;

/// The bound of one whole run (instance creation, the script, the kill),
/// after which the `ah` processes are killed and the outcome is `Transport
/// { code: "timeout" }`.
pub const RUN_BOUND: Duration = Duration::from_secs(120);

/// The idle timeout of the run's instance: it reaps itself even if the kill
/// at the end of the run never happens (a killed daemon).
const INSTANCE_IDLE_TIMEOUT_SECS: u64 = 180;

/// The pseudo host every run counts against in the scheduler's per-host cap,
/// so that at most one runs per device at a time.
const PSEUDO_HOST: &str = "browser-page.local";

/// `ah browser`'s exit code for a profile another process holds
/// (`EXIT_TEMPFAIL` in `crate::browser`).
const EXIT_PROFILE_HELD: i32 = 75;

/// `ah browser run-script`'s exit code for an instance it cannot find
/// (`EXIT_UNAVAILABLE` in `crate::browser`). A host whose Agent Harbor app
/// predates durable browser instances answers it, with nothing on stdout,
/// for the instance `ah browser instance new` has just reported created.
const EXIT_INSTANCE_UNAVAILABLE: i32 = 69;

/// The [`BrowserRunError::Failed`] code of a run whose named instance the
/// host did not keep (the script never ran).
pub const INSTANCE_NOT_FOUND: &str = "instance_not_found";

/// Which form a page script ran in ([`AhBrowserRunner::run_script_with_fallback`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptForm {
    /// In a named instance (`ah browser instance new`, then `run-script
    /// --instance`).
    Instance,
    /// In the instance `run-script --profile` starts for itself.
    OneStep,
}

impl ScriptForm {
    /// `instance` or `one-step`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instance => "instance",
            Self::OneStep => "one-step",
        }
    }
}

/// The usage runtime's base-URL override (`prepare_browser_script` in
/// `crate::browser`), which the runner never inherits.
const USAGE_BASE_URL_ENV: &str = "AH_BROWSER_USAGE_BASE_URL";

/// `ah browser run-script`'s backend selector (`execute_browser_script` in
/// `crate::browser`), which the runner pins to the Electron host.
const SCRIPT_BACKEND_ENV: &str = "AH_BROWSER_SCRIPT_BACKEND";

/// The script `ah browser run-script` runs: the usage runtime's capture.
pub const CAPTURE_SCRIPT: &str = "return await ahBrowserUsage.capture();\n";

/// Why a run produced no capture. Fixed codes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserRunError {
    /// Another use holds the profile.
    ProfileLocked,
    /// The run hit its bound.
    Timeout,
    /// The usage runtime refused the service.
    Unsupported,
    /// The browser could not be started or the script failed (a fixed
    /// code: `spawn`, `instance`, `envelope`, `navigation`, `browser`).
    Failed(&'static str),
}

/// Runs the usage runtime's capture in a profile.
#[async_trait]
pub trait BrowserRunner: Send + Sync {
    /// The directory of the Agent Harbor browser profile `profile`.
    fn profile_dir(&self, profile: &str) -> Option<PathBuf>;

    /// Run [`CAPTURE_SCRIPT`] for `service` in a fresh headless instance of
    /// `profile` and answer the script's result.
    async fn capture(
        &self,
        profile: &str,
        service: BrowserService,
    ) -> Result<Value, BrowserRunError>;
}

/// The daemon's runner: the `ah` binary itself (`ah browser instance new`,
/// `ah browser run-script`, `ah browser instance kill`).
#[derive(Debug, Clone)]
pub struct AhBrowserRunner {
    ah: PathBuf,
    envs: Vec<(OsString, OsString)>,
    current_dir: Option<PathBuf>,
    profiles_root: Option<PathBuf>,
    run_bound: Duration,
}

impl AhBrowserRunner {
    /// The runner over the running `ah` binary (the daemon), when it can be
    /// found.
    pub fn for_daemon() -> Option<Self> {
        std::env::current_exe().ok().map(Self::new)
    }

    /// A runner over the `ah` binary at `ah`.
    pub fn new(ah: impl Into<PathBuf>) -> Self {
        Self {
            ah: ah.into(),
            envs: Vec::new(),
            current_dir: None,
            profiles_root: None,
            run_bound: RUN_BOUND,
        }
    }

    /// Set `name` to `value` in the `ah` processes' environment (tests: the
    /// fixture base URL, the automation-session directory).
    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.envs.push((name.into(), value.into()));
        self
    }

    /// Run the `ah` processes in `dir` (a development checkout, where the
    /// Electron host's app is found).
    pub fn with_current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Use `root` as the Agent Harbor browser profile root (passed to the
    /// `ah` processes as `AGENT_BROWSER_PROFILES_DIR`) instead of the
    /// daemon's own.
    pub fn with_profiles_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.profiles_root = Some(root.into());
        self
    }

    /// Bound a run at `bound` instead of [`RUN_BOUND`].
    pub fn with_run_bound(mut self, bound: Duration) -> Self {
        self.run_bound = bound;
        self
    }

    fn command(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.ah);
        ah_core::server_secrets::scrub_tokio(&mut command);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // `ah browser` prints only progress there; nothing of it is kept.
            .stderr(Stdio::null())
            // A run targets the instance it names, never one a caller's
            // shell attached.
            .env_remove("AH_BROWSER_INSTANCE")
            // The provider's own origin, whatever the daemon's environment
            // says: `ah browser run-script` honours this override in every
            // build (it is how its tests reach fixture pages), and a stray
            // value inherited by the daemon would load another site in the
            // account's profile and record its numbers as the account's.
            // Only an explicit `with_env` (the tests) sets it.
            .env_remove(USAGE_BASE_URL_ENV)
            // The Electron automation host, which runs the instance headless
            // in the Agent Harbor profile. The other script backends launch a
            // browser of their own, without the profile's session, and one of
            // them opens a window when `PLAYWRIGHT_HEADLESS=false`.
            .env(SCRIPT_BACKEND_ENV, "electron")
            .kill_on_drop(true);
        if let Some(root) = &self.profiles_root {
            command.env(agent_browser_profiles::ENV_BASE_DIR, root);
        }
        for (name, value) in &self.envs {
            command.env(name, value);
        }
        if let Some(dir) = &self.current_dir {
            command.current_dir(dir);
        }
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// Kill the run's instance (best effort; the instance's idle timeout
    /// reaps it otherwise).
    async fn kill_instance(&self, name: &str) {
        let mut command = self.command(&["browser", "instance", "kill", name]);
        command.stdout(Stdio::null());
        match tokio::time::timeout(Duration::from_secs(15), command.status()).await {
            Ok(Ok(status)) if status.success() => {}
            _ => debug!("account limits: the browser collector's instance was not killed"),
        }
    }
}

/// The directory of the Agent Harbor browser profile `profile` under the
/// profile root `root`, only when it is a real directory directly inside the
/// root: a valid profile name (one path component, `validate_profile_name`),
/// not a symbolic link, and resolving to a child of the resolved root. A
/// profile entry that points anywhere else (a link to a browser's own
/// profile, a cookie store, another user's directory) is refused, so the
/// collector only ever opens profiles Agent Harbor keeps itself.
fn confined_profile_dir(root: &Path, profile: &str) -> Option<PathBuf> {
    agent_browser_profiles::validate_profile_name(profile).ok()?;
    let dir = root.join(profile);
    // `symlink_metadata` does not follow a link: a link is not a directory.
    if !std::fs::symlink_metadata(&dir).ok()?.is_dir() {
        return None;
    }
    let resolved_root = root.canonicalize().ok()?;
    let resolved = dir.canonicalize().ok()?;
    (resolved.parent() == Some(resolved_root.as_path())).then_some(dir)
}

/// Wait for `child` within `bound`; kill its process group when it does not
/// finish.
async fn output_within(
    mut child: tokio::process::Child,
    stdin: Option<&str>,
    bound: Duration,
) -> Result<std::process::Output, BrowserRunError> {
    let pid = child.id();
    if let Some(text) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(text.as_bytes())
                .await
                .map_err(|_| BrowserRunError::Failed("spawn"))?;
            drop(pipe);
        }
    }
    match tokio::time::timeout(bound, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(_)) => Err(BrowserRunError::Failed("spawn")),
        Err(_) => {
            kill_group(pid);
            Err(BrowserRunError::Timeout)
        }
    }
}

#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid.and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // SAFETY: `killpg` takes a process group id; the child leads its own
        // group (`process_group(0)`), so this signals only the run's
        // processes.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: Option<u32>) {}

#[async_trait]
impl BrowserRunner for AhBrowserRunner {
    fn profile_dir(&self, profile: &str) -> Option<PathBuf> {
        let root = match &self.profiles_root {
            Some(root) => root.clone(),
            None => agent_browser_profiles::resolve_base_dir().ok()?,
        };
        confined_profile_dir(&root, profile)
    }

    async fn capture(
        &self,
        profile: &str,
        service: BrowserService,
    ) -> Result<Value, BrowserRunError> {
        self.run_script(profile, service, CAPTURE_SCRIPT).await
    }
}

impl AhBrowserRunner {
    /// Run `script` (a usage-runtime call such as [`CAPTURE_SCRIPT`]) for
    /// `service` in a fresh headless instance of `profile` and answer the
    /// script's result. `ah cloud resets` runs its banked-reset scripts
    /// through it (Claude-Code-Web.md § Design: banked resets).
    pub async fn run_script(
        &self,
        profile: &str,
        service: BrowserService,
        script: &str,
    ) -> Result<Value, BrowserRunError> {
        let deadline = tokio::time::Instant::now() + self.run_bound;
        let remaining = || deadline.saturating_duration_since(tokio::time::Instant::now());
        let name = format!("ah-limits-{}", uuid::Uuid::now_v7().simple());
        let idle = INSTANCE_IDLE_TIMEOUT_SECS.to_string();
        let child = self
            .command(&[
                "browser",
                "instance",
                "new",
                "--profile",
                profile,
                "--name",
                &name,
                "--idle-timeout",
                &idle,
                "--json",
            ])
            .spawn()
            .map_err(|_| BrowserRunError::Failed("spawn"))?;
        let created = output_within(child, None, remaining()).await?;
        match created.status.code() {
            Some(0) => {}
            Some(EXIT_PROFILE_HELD) => return Err(BrowserRunError::ProfileLocked),
            _ => return Err(BrowserRunError::Failed("instance")),
        }

        let timeout = SCRIPT_TIMEOUT_SECS.to_string();
        let result = async {
            let mut command = self.command(&[
                "browser",
                "run-script",
                "--instance",
                &name,
                "--profile",
                profile,
                "--service",
                service.as_str(),
                "--timeout",
                &timeout,
                "--json",
            ]);
            command.stdin(Stdio::piped());
            let child = command.spawn().map_err(|_| BrowserRunError::Failed("spawn"))?;
            let output = output_within(child, Some(script), remaining()).await?;
            if output.status.code() == Some(EXIT_INSTANCE_UNAVAILABLE) && output.stdout.is_empty() {
                // The host did not keep the instance it reported created: an
                // app that predates durable instances. The script never ran.
                return Err(BrowserRunError::Failed(INSTANCE_NOT_FOUND));
            }
            payload_of_envelope(&output.stdout)
        }
        .await;
        self.kill_instance(&name).await;
        result
    }

    /// [`Self::run_script`], rerun once in the one-step form (`run-script
    /// --profile`, which starts an instance of its own) when the host did not
    /// keep the named instance ([`INSTANCE_NOT_FOUND`]: an Agent Harbor app
    /// that predates durable browser instances, such as m1-mini's on
    /// 2026-12-11). The first run never reached the script, so rerunning it
    /// is safe for a script that is not idempotent, such as a claim. Answers
    /// the form the result came from, and logs the fallback.
    pub async fn run_script_with_fallback(
        &self,
        profile: &str,
        service: BrowserService,
        script: &str,
    ) -> (Result<Value, BrowserRunError>, ScriptForm) {
        match self.run_script(profile, service, script).await {
            Err(BrowserRunError::Failed(INSTANCE_NOT_FOUND)) => {
                tracing::warn!(
                    profile,
                    "page script: the host kept no named browser instance (its Agent Harbor app \
                     predates durable instances); rerunning it once in the one-step form"
                );
                (
                    self.run_script_one_step(profile, service, script).await,
                    ScriptForm::OneStep,
                )
            }
            other => (other, ScriptForm::Instance),
        }
    }

    /// `script` through `ah browser run-script --profile` alone. On a host
    /// that predates durable instances that command leaves the instance it
    /// started running, holding the profile (m1-mini, 2026-12-11), so the
    /// instance the envelope names is killed afterwards when this run created
    /// it (`instance_created`); one it reused belongs to someone else and is
    /// left alone.
    async fn run_script_one_step(
        &self,
        profile: &str,
        service: BrowserService,
        script: &str,
    ) -> Result<Value, BrowserRunError> {
        let timeout = SCRIPT_TIMEOUT_SECS.to_string();
        let mut command = self.command(&[
            "browser",
            "run-script",
            "--profile",
            profile,
            "--service",
            service.as_str(),
            "--timeout",
            &timeout,
            "--json",
        ]);
        command.stdin(Stdio::piped());
        let child = command.spawn().map_err(|_| BrowserRunError::Failed("spawn"))?;
        let output = output_within(child, Some(script), self.run_bound).await?;
        if output.status.code() == Some(EXIT_PROFILE_HELD) {
            return Err(BrowserRunError::ProfileLocked);
        }
        if let Some(id) = created_instance(&output.stdout) {
            self.kill_instance(&id).await;
        }
        payload_of_envelope(&output.stdout)
    }
}

/// The script's result from `ah browser run-script --json`'s envelope, or
/// the fixed code of its error. The envelope's messages and events (which
/// can quote the page) are never read.
/// The instance a `run-script` envelope says that run created
/// (`instance_created: true`, `instance_id`), when its id is one plain name.
fn created_instance(stdout: &[u8]) -> Option<String> {
    let envelope: Value = serde_json::from_slice(stdout).ok()?;
    if envelope.get("instance_created").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let id = envelope.get("instance_id").and_then(Value::as_str)?;
    (!id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| id.to_owned())
}

fn payload_of_envelope(stdout: &[u8]) -> Result<Value, BrowserRunError> {
    let envelope: Value =
        serde_json::from_slice(stdout).map_err(|_| BrowserRunError::Failed("envelope"))?;
    match envelope
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
    {
        None => envelope
            .get("result")
            .and_then(|result| result.get("payload"))
            .cloned()
            .ok_or(BrowserRunError::Failed("envelope")),
        Some("TIMEOUT") => Err(BrowserRunError::Timeout),
        Some("USAGE_SOURCE_UNAVAILABLE") => Err(BrowserRunError::Unsupported),
        Some("NAVIGATION_FAILED") => Err(BrowserRunError::Failed("navigation")),
        Some(_) => Err(BrowserRunError::Failed("browser")),
    }
}

/// The pacing between consecutive browser collections on the device: the
/// idle pacing helper's next natural send time after the last collection
/// (AH-Browser M9, `ah_automation_pacing::pacing`), at least `min_gap`
/// apart and never more than `max_wait` of waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserPacing {
    /// The least gap between two collections' starts.
    pub min_gap: Duration,
    /// The longest a collection waits for its pacing.
    pub max_wait: Duration,
}

impl Default for BrowserPacing {
    fn default() -> Self {
        Self {
            min_gap: Duration::from_secs(20),
            max_wait: Duration::from_secs(45),
        }
    }
}

impl BrowserPacing {
    /// No pacing wait (tests that drive many runs; the per-account spacing
    /// and the one-at-a-time rule still hold).
    pub fn none() -> Self {
        Self {
            min_gap: Duration::ZERO,
            max_wait: Duration::ZERO,
        }
    }

    /// How long a collection starting at `now_ms` waits, the last one on
    /// the device having started at `last_ms`.
    pub fn wait(&self, last_ms: Option<i64>, now_ms: i64) -> Duration {
        use ah_automation_pacing::pacing::{ActiveWindow, Density, SendWindowScheduler};
        let (Some(last_ms), false) = (last_ms, self.max_wait.is_zero()) else {
            return Duration::ZERO;
        };
        let (Some(last), Some(now)) = (
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(last_ms),
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms),
        ) else {
            return Duration::ZERO;
        };
        // A collection may run at any hour (the scheduler decides when one
        // is due); the helper supplies the human-cadence gap after the last
        // one, Poisson-distributed with the floor `min_gap`.
        let window = ActiveWindow {
            start: chrono::NaiveTime::MIN,
            end: chrono::NaiveTime::from_hms_opt(23, 59, 59).unwrap_or(chrono::NaiveTime::MIN),
            timezone: chrono_tz::UTC,
        };
        let min_gap_secs = u32::try_from(self.min_gap.as_secs()).unwrap_or(u32::MAX);
        let mut scheduler = SendWindowScheduler::new(window, Density::High, min_gap_secs);
        scheduler.add_recent_outbound(last);
        let next = scheduler.next_send_at(now, &mut rand_core::OsRng);
        let wait = (next - now).to_std().unwrap_or(Duration::ZERO);
        wait.min(self.max_wait)
    }
}

/// The browser collector (module docs).
pub struct BrowserPageCollector {
    database: Arc<ah_local_db::Database>,
    runner: Arc<dyn BrowserRunner>,
    pacing: BrowserPacing,
    run_lock: tokio::sync::Mutex<()>,
    last_run_ms: Mutex<Option<i64>>,
}

impl std::fmt::Debug for BrowserPageCollector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserPageCollector")
            .field("pacing", &self.pacing)
            .finish_non_exhaustive()
    }
}

impl BrowserPageCollector {
    /// The daemon's collector over the daemon database (the shared throttle
    /// state lives there), when the `ah` binary can be found.
    pub fn for_daemon(database: Arc<ah_local_db::Database>) -> Option<Self> {
        AhBrowserRunner::for_daemon().map(|runner| Self::new(database, Arc::new(runner)))
    }

    /// A collector with `runner`.
    pub fn new(database: Arc<ah_local_db::Database>, runner: Arc<dyn BrowserRunner>) -> Self {
        Self {
            database,
            runner,
            pacing: BrowserPacing::default(),
            run_lock: tokio::sync::Mutex::new(()),
            last_run_ms: Mutex::new(None),
        }
    }

    /// Use `pacing` between consecutive collections.
    pub fn with_pacing(mut self, pacing: BrowserPacing) -> Self {
        self.pacing = pacing;
        self
    }

    /// The service and profile `account` is read through, when it has both.
    fn target(account: &AccountRef) -> Option<(BrowserService, &str)> {
        let service = BrowserService::for_limit_provider(account.limit_provider)?;
        let profile = account.browser_profile.as_deref()?;
        agent_browser_profiles::validate_profile_name(profile).ok()?;
        Some((service, profile))
    }

    /// Whether a live process other than this collector holds the profile.
    fn profile_locked(profile_dir: &Path) -> bool {
        let lock_path = profile_dir.join(crate::browser_profile_lock::PROFILE_LOCK_FILE);
        match crate::browser_profile_lock::read_profile_lock(&lock_path) {
            Ok(lock) => ah_automation_sessions::process_alive(ah_automation_sessions::ProcessRef {
                pid: lock.pid,
                start_time: lock.pid_start_time,
            }),
            Err(_) => false,
        }
    }

    /// The pacing wait of a collection about to start at `now_ms`, after the
    /// device's last one, and that collection's start (`now_ms` plus the
    /// wait) recorded as the last one. The start the next collection is
    /// paced from is when this one actually begins, after its wait, not when
    /// it was asked for: otherwise two collections could begin closer
    /// together than the pacing's floor.
    fn pace(&self, now_ms: i64) -> Duration {
        let mut last_run_ms = self.last_run_ms.lock().unwrap_or_else(|poison| poison.into_inner());
        let wait = self.pacing.wait(*last_run_ms, now_ms);
        let wait_ms = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
        *last_run_ms = Some(now_ms.saturating_add(wait_ms));
        wait
    }

    /// Extend the shared throttle of `(service, profile)` by `window` from
    /// `now_ms` (module docs, step 6). A failure is logged: the scheduler's
    /// own backoff still holds the collector back.
    async fn extend_throttle(
        &self,
        service: BrowserService,
        profile: &str,
        now_ms: i64,
        window: Duration,
    ) {
        let until_ms = now_ms.saturating_add(i64::try_from(window.as_millis()).unwrap_or(i64::MAX));
        let Some(until) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(until_ms) else {
            return;
        };
        // Whole seconds, rounded up, as the backfill stores the window.
        let until = if until.timestamp_subsec_millis() > 0 {
            until
                + chrono::Duration::milliseconds(1_000 - i64::from(until.timestamp_subsec_millis()))
        } else {
            until
        };
        if let Err(error) = BrowserProfileThrottle::new(self.database.pool())
            .extend(service.as_str(), profile, until)
            .await
        {
            info!(%error, service = service.as_str(), "account limits: the shared browser throttle was not extended");
        }
    }

    async fn run(
        &self,
        account: &AccountRef,
        service: BrowserService,
        profile: &str,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        // 1. The shared throttle, before anything loads.
        match BrowserProfileThrottle::new(self.database.pool())
            .throttled_until(service.as_str(), profile)
            .await
        {
            Ok(Some(until)) if until.timestamp_millis() > ctx.now_ms => {
                let open_ms = until.timestamp_millis() - ctx.now_ms;
                debug!(
                    service = service.as_str(),
                    "account limits: browser profile throttled"
                );
                return Err(CollectError::Throttled {
                    retry_after: Some(Duration::from_millis(u64::try_from(open_ms).unwrap_or(0))),
                });
            }
            Ok(_) => {}
            // Unknown is not "none": fail closed, as the backfill does.
            Err(_) => {
                return Err(CollectError::transport("throttle_state"));
            }
        }

        // 2. The profile: present on this device and not held by another use.
        let profile_dir = self.runner.profile_dir(profile).ok_or(CollectError::Unsupported)?;
        if !profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME).is_file() {
            return Err(CollectError::Unsupported);
        }
        if Self::profile_locked(&profile_dir) {
            return Err(CollectError::transport("profile_locked"));
        }

        // 3. The pacing after the device's last browser collection.
        let wait = self.pace(ctx.now_ms);
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }

        // 4. The run.
        let payload = self.runner.capture(profile, service).await.map_err(|error| match error {
            BrowserRunError::ProfileLocked => CollectError::transport("profile_locked"),
            BrowserRunError::Timeout => CollectError::transport("timeout"),
            BrowserRunError::Unsupported => CollectError::Unsupported,
            BrowserRunError::Failed(code) => CollectError::transport(code),
        })?;
        let Ok(capture) = serde_json::from_value::<PageCapture>(payload) else {
            info!(
                surface = service.surface(),
                "account limits: browser capture has no known form"
            );
            return Err(CollectError::unknown_variant(service.surface()));
        };

        // 5. What the page said.
        let reading = match &capture {
            PageCapture::SignedOut { .. } => return Err(CollectError::SignedOut),
            PageCapture::Throttled { retry_after } => {
                let window = retry_after
                    .as_deref()
                    .and_then(|value| parse_retry_after(value, ctx.now_ms))
                    .unwrap_or(DEFAULT_THROTTLE_WINDOW);
                // 6. The throttle reaches the backfill.
                self.extend_throttle(service, profile, ctx.now_ms, window).await;
                return Err(CollectError::Throttled {
                    retry_after: Some(window),
                });
            }
            PageCapture::NoSource => return Ok(CollectedLimits::default()),
            PageCapture::UnknownVariant => {
                info!(
                    surface = service.surface(),
                    variant = ah_account_limits::variants::UNKNOWN_VARIANT,
                    error_class = "unknown_variant",
                    "account limits: browser page drift"
                );
                return Err(CollectError::unknown_variant(service.surface()));
            }
            PageCapture::Transport { code } => {
                return Err(CollectError::transport(transport_code(code)));
            }
            PageCapture::Json { body } => PageReading::Json {
                body,
                now_ms: ctx.now_ms,
            },
            PageCapture::Dom { meters } => PageReading::Dom(meters),
        };
        match read_page(service, reading) {
            Ok((variant, windows)) => {
                debug!(
                    surface = service.surface(),
                    variant,
                    windows = windows.len(),
                    "account limits: browser page read"
                );
                let observed = account.observed_account();
                Ok(CollectedLimits {
                    windows: windows
                        .into_iter()
                        .map(|window| {
                            window.into_observation(service, &observed, &ctx.device_id, ctx.now_ms)
                        })
                        .collect(),
                    facts: None,
                    retry_after: None,
                    variant: Some(variant),
                    member_drifts: Vec::new(),
                })
            }
            Err(drift) => {
                info!(
                    surface = drift.surface,
                    variant = drift.error.variant(),
                    error_class = drift.error.error_class(),
                    "account limits: browser page drift"
                );
                Err(CollectError::drift(drift.surface, drift.detail()))
            }
        }
    }
}

/// A capture's transport code as a fixed identifier.
fn transport_code(code: &str) -> &'static str {
    match code {
        "connect" => "connect",
        "status_5xx" => "status_5xx",
        _ => "status_other",
    }
}

#[async_trait]
impl AccountLimitCollector for BrowserPageCollector {
    fn id(&self) -> CollectorId {
        BROWSER_PAGE_COLLECTOR
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::BrowserPage
    }

    fn supports(&self, account: &AccountRef) -> bool {
        Self::target(account).is_some()
    }

    fn host(&self, _account: &AccountRef) -> String {
        PSEUDO_HOST.to_string()
    }

    fn min_spacing(&self) -> Option<Duration> {
        Some(ACCOUNT_SPACING)
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        let Some((service, profile)) = Self::target(account) else {
            return Err(CollectError::Unsupported);
        };
        // One browser collection per device at a time, whatever calls it.
        let _one_at_a_time = self.run_lock.lock().await;
        self.run(account, service, profile, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake `ah` for the runner: `instance new` succeeds; `run-script
    /// --instance` answers as `$FAKE_INSTANCE_MODE` says (`gone`: exit 69 and
    /// nothing on stdout, as a host whose app predates durable instances;
    /// `kept`: the envelope); `run-script` without `--instance` answers the
    /// envelope. Every call is appended to `$FAKE_CALLS`.
    #[cfg(unix)]
    fn fake_ah(dir: &std::path::Path, mode: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let calls = dir.join("calls.log");
        let ah = dir.join("ah");
        let envelope =
            r#"{"status":"ok","result":{"payload":{"outcome":"json","org":"o"}},"error":null}"#;
        let created = if mode == "reused" { "false" } else { "true" };
        let one_step = format!(
            r#"{{"instance_id":"b-one","instance_created":{created},"status":"ok","result":{{"payload":{{"outcome":"json","org":"o"}}}},"error":null}}"#
        );
        std::fs::write(
            &ah,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{calls}'\ncase \"$*\" in\n  *'instance new'*) echo '{{}}'; exit 0;;\n  *'instance kill'*) exit 0;;\n  *run-script*--instance*) cat >/dev/null; if [ '{mode}' != kept ]; then echo 'Browser instance not found' >&2; exit 69; fi; echo '{envelope}'; exit 0;;\n  *run-script*) cat >/dev/null; echo '{one_step}'; exit 0;;\nesac\nexit 2\n",
                calls = calls.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ah, std::fs::Permissions::from_mode(0o755)).unwrap();
        (ah, calls)
    }

    /// Live, m1-mini 2026-12-11: an Agent Harbor app that predates durable
    /// instances does not keep the instance `instance new` reports, so
    /// `run-script --instance` exits 69 with nothing on stdout. The runner
    /// names that case, and the fallback reruns the script once in the
    /// one-step form, then ends the instance that run created (not one it
    /// reused); a host that keeps the instance never reaches the fallback.
    /// Falsifying mutations: without the fallback, `run_script`'s answer
    /// (`instance_not_found`) is all a caller gets; without the kill, the
    /// one-step instance keeps holding the profile.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_page_script_falls_back_to_the_one_step_form_when_the_instance_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (ah, calls) = fake_ah(dir.path(), "gone");
        let runner = AhBrowserRunner::new(&ah).with_run_bound(Duration::from_secs(30));
        assert_eq!(
            runner.run_script("p", BrowserService::Claude, "return 1;").await,
            Err(BrowserRunError::Failed(INSTANCE_NOT_FOUND)),
            "the instance form alone fails"
        );
        std::fs::remove_file(&calls).unwrap();
        let (result, form) =
            runner.run_script_with_fallback("p", BrowserService::Claude, "return 1;").await;
        assert_eq!(form, ScriptForm::OneStep);
        assert_eq!(result.unwrap()["outcome"], "json");
        let log = std::fs::read_to_string(&calls).unwrap();
        let runs: Vec<&str> = log.lines().filter(|l| l.contains("run-script")).collect();
        assert_eq!(runs.len(), 2, "the script is rerun once: {log}");
        assert!(runs[0].contains("--instance") && !runs[1].contains("--instance"));
        // m1-mini, 2026-12-11: the one-step run's instance stayed alive and
        // held the profile, so every later run was refused as locked. The
        // instance the one-step run created is killed after it.
        assert!(
            log.lines().any(|l| l.contains("instance kill b-one")),
            "the one-step instance is ended: {log}"
        );

        // An instance the one-step run reused (someone else's) is left alone.
        let reused = tempfile::tempdir().unwrap();
        let (ah, calls) = fake_ah(reused.path(), "reused");
        let runner = AhBrowserRunner::new(&ah).with_run_bound(Duration::from_secs(30));
        let (result, form) =
            runner.run_script_with_fallback("p", BrowserService::Claude, "return 1;").await;
        assert_eq!(form, ScriptForm::OneStep);
        assert!(result.is_ok());
        let log = std::fs::read_to_string(&calls).unwrap();
        assert!(
            !log.lines().any(|l| l.contains("instance kill b-one")),
            "{log}"
        );

        // A host that keeps the instance: no fallback, one run.
        let kept = tempfile::tempdir().unwrap();
        let (ah, calls) = fake_ah(kept.path(), "kept");
        let runner = AhBrowserRunner::new(&ah).with_run_bound(Duration::from_secs(30));
        let (result, form) =
            runner.run_script_with_fallback("p", BrowserService::Claude, "return 1;").await;
        assert_eq!(form, ScriptForm::Instance);
        assert_eq!(result.unwrap()["org"], "o");
        let log = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(log.lines().filter(|l| l.contains("run-script")).count(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_collector_inherits_no_server_secret() {
        let command = AhBrowserRunner::new("ah").command(&["browser"]);
        assert!(ah_core::server_secrets::command_is_scrubbed(
            command.as_std()
        ));
    }

    /// The run's bounds are the spec's.
    #[test]
    #[serial_test::parallel(env)]
    fn the_pacing_and_spacing_are_the_spec_s() {
        assert_eq!(ACCOUNT_SPACING, Duration::from_secs(900));
        assert_eq!(DEFAULT_THROTTLE_WINDOW, ACCOUNT_SPACING);
    }

    /// The idle pacing helper's gap is never shorter than the floor after
    /// the last collection (up to the bound) and never longer than the
    /// bound; the first collection does not wait.
    #[test]
    #[serial_test::parallel(env)]
    fn pacing_waits_at_least_the_floor_and_at_most_the_bound() {
        let pacing = BrowserPacing {
            min_gap: Duration::from_secs(20),
            max_wait: Duration::from_secs(45),
        };
        let now = 1_800_000_000_000;
        assert_eq!(pacing.wait(None, now), Duration::ZERO);
        for _ in 0..200 {
            let wait = pacing.wait(Some(now), now);
            assert!(wait >= Duration::from_secs(20), "{wait:?}");
            assert!(wait <= Duration::from_secs(45), "{wait:?}");
        }
        // Long after the last collection the helper does not hold one back.
        assert_eq!(pacing.wait(Some(now - 86_400_000), now), Duration::ZERO);
        assert_eq!(BrowserPacing::none().wait(Some(now), now), Duration::ZERO);
    }

    /// Only a real directory directly inside the Agent Harbor profile root is
    /// a profile the collector opens: a profile entry that is a link to a
    /// directory elsewhere (a browser's own profile, say) is refused even
    /// when it looks like a profile, and so is a name that is not one path
    /// component.
    #[test]
    #[serial_test::parallel(env)]
    fn a_profile_outside_the_profile_root_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("profiles");
        std::fs::create_dir_all(root.join("work-a-profile")).expect("own profile");
        // Looks like an Agent Browser Profile, but lives outside the root.
        let elsewhere = dir.path().join("browser-own-profile");
        std::fs::create_dir_all(&elsewhere).expect("outside dir");
        std::fs::write(
            elsewhere.join(agent_browser_profiles::METADATA_FILE_NAME),
            b"{}",
        )
        .expect("metadata");
        std::fs::write(elsewhere.join("Cookies"), b"invented").expect("cookies");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&elsewhere, root.join("work-b-profile")).expect("link");
        std::fs::write(root.join("work-c-profile"), b"a file").expect("file");

        let runner = AhBrowserRunner::new("/nonexistent/ah").with_profiles_root(&root);
        assert_eq!(
            runner.profile_dir("work-a-profile"),
            Some(root.join("work-a-profile"))
        );
        #[cfg(unix)]
        assert_eq!(
            runner.profile_dir("work-b-profile"),
            None,
            "a link out of the root"
        );
        assert_eq!(
            runner.profile_dir("work-c-profile"),
            None,
            "not a directory"
        );
        assert_eq!(runner.profile_dir("missing-profile"), None);
        assert_eq!(runner.profile_dir("../browser-own-profile"), None);
        assert_eq!(runner.profile_dir("Default"), None, "not a profile name");
    }

    /// The runner's `ah` processes never inherit the daemon's usage base-URL
    /// override (so a session-bearing page is only ever the provider's own
    /// origin) and always use the Electron host; an explicit `with_env`
    /// (the tests' fixture pages) still applies.
    #[test]
    #[serial_test::parallel(env)]
    fn the_runner_pins_the_backend_and_never_inherits_the_base_url() {
        let envs = |runner: &AhBrowserRunner| -> Vec<(String, Option<String>)> {
            let command = runner.command(&["browser", "run-script"]);
            command
                .as_std()
                .get_envs()
                .map(|(name, value)| {
                    (
                        name.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        let daemon = envs(&AhBrowserRunner::new("/nonexistent/ah"));
        assert!(
            daemon.contains(&(USAGE_BASE_URL_ENV.to_string(), None)),
            "the override is removed: {daemon:?}"
        );
        assert!(
            daemon.contains(&(SCRIPT_BACKEND_ENV.to_string(), Some("electron".to_string()))),
            "{daemon:?}"
        );
        let fixture = envs(
            &AhBrowserRunner::new("/nonexistent/ah")
                .with_env(USAGE_BASE_URL_ENV, "http://127.0.0.1:9/browser-usage/"),
        );
        assert!(
            fixture.contains(&(
                USAGE_BASE_URL_ENV.to_string(),
                Some("http://127.0.0.1:9/browser-usage/".to_string())
            )),
            "{fixture:?}"
        );
    }

    /// The next collection is paced from when this one actually began (after
    /// its own wait), not from when it was asked for. With the floor equal
    /// to the bound the waits are exact: the second collection, asked for
    /// at the same instant as the first, waits the floor; the third, asked
    /// for just after the second began, waits about the floor again.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_next_collection_is_paced_from_this_one_s_actual_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            ah_local_db::Database::open_sqlite_path(
                &dir.path().join("daemon.sqlite"),
                &Default::default(),
            )
            .await
            .expect("database"),
        );
        let gap = Duration::from_secs(20);
        let collector =
            BrowserPageCollector::new(database, Arc::new(AhBrowserRunner::new("/nonexistent/ah")))
                .with_pacing(BrowserPacing {
                    min_gap: gap,
                    max_wait: gap,
                });
        let now = 1_800_000_000_000;
        assert_eq!(
            collector.pace(now),
            Duration::ZERO,
            "the first one waits not"
        );
        assert_eq!(collector.pace(now), gap);
        let second_began = now + 20_000;
        assert_eq!(
            *collector.last_run_ms.lock().expect("lock"),
            Some(second_began)
        );
        let third = collector.pace(second_began + 1_000);
        assert!(
            third >= gap - Duration::from_secs(1),
            "the third waits after the second's start: {third:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_envelope_yields_its_payload_or_a_fixed_code() {
        let ok = br#"{"status":"ok","result":{"payload":{"outcome":"no_source"}},"error":null}"#;
        assert_eq!(
            payload_of_envelope(ok),
            Ok(serde_json::json!({"outcome": "no_source"}))
        );
        let timeout = br#"{"status":"error","error":{"code":"TIMEOUT","message":"page text"}}"#;
        assert_eq!(payload_of_envelope(timeout), Err(BrowserRunError::Timeout));
        let other = br#"{"status":"error","error":{"code":"EVAL_ERROR","message":"x"}}"#;
        assert_eq!(
            payload_of_envelope(other),
            Err(BrowserRunError::Failed("browser"))
        );
        assert_eq!(
            payload_of_envelope(b"not json"),
            Err(BrowserRunError::Failed("envelope"))
        );
    }
}
