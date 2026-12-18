// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud preflight` and `ah cloud launch` (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Design: preflight, launcher and depletion policy (CLD-M3)"; milestone
//! CLD-M3 of `milestones/2026-11-19-Cloud-Sessions.milestones.org`).
//!
//! The checks, the depletion policy, the launch gate and the pty launcher
//! are `ah_claude_cloud`'s ([`ah_claude_cloud::preflight`],
//! [`ah_claude_cloud::depletion`], [`ah_claude_cloud::launcher`]). This
//! module joins them to what only the CLI has:
//!
//! * the settings of `[cloud.preflight]`, `[cloud.launch]` and
//!   `[cloud.accounts.<label>]` (user
//!   configuration only, like the rest of `[cloud]`);
//! * the registry: every launch's session record, every preflight result
//!   and every usage reading go through [`Registry`] (local table first,
//!   then the hub), and the launcher decides from the account's records as
//!   the hub holds them when it answers;
//! * the host gate's launch log (`ah_local_db::CloudLaunchStore`) for the
//!   spacing and the session-share calibration;
//! * the canary and the usage probe, which are launches followed by reads of
//!   the session.
//!
//! The account's login comes through [`HeldLogins`]: a per-account
//! `CLAUDE_CONFIG_DIR`, never the default `~/.claude`, into which the
//! account's held full login is materialized first when the credential
//! registry holds one under the account's label (read then through
//! [`ConfigDirLogins`]).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use ah_claude_cloud::api::{Event, SortOrder};
use ah_claude_cloud::client::base_url_from_override;
use ah_claude_cloud::depletion::{
    AccountInput, DEFAULT_DRAIN_HORIZON_MS, DEFAULT_MAX_RUNNING_PER_ACCOUNT, Decision,
    DepletionPolicy, Excluded, choose_account,
};
use ah_claude_cloud::launcher::{
    Admission, HostLimits, LaunchError, LaunchedSession, acquire_slot, admit, clone_dir_for,
    launch_in_pty, load_average, lock_clone, prepare_clone, resolve_environment,
    seed_default_environment, seed_onboarding, seed_trust,
};
use ah_claude_cloud::login::{AccountLogin, AccountLogins, ConfigDirLogins, LoginError};
use ah_claude_cloud::multi_repo::{AttachSupport, plan_launch};
use ah_claude_cloud::preflight::{
    CanaryRemote, CanaryRun, CanarySession, PROBE_PROMPT, PreflightEnv, PreflightRequest,
    canary_branch, canary_prompt, canary_push_seen, launch_gate, newest_rate_limit, run_canary,
    run_preflight,
};
use ah_claude_cloud::provision::{ProvisionOutcome, provision_outcome};
use ah_claude_cloud::repo_url::redact_url;
use ah_claude_cloud::state::{CloudState, EventFacts};
use ah_claude_cloud::token::TokenSource;
use ah_claude_cloud::usage::{
    DEFAULT_HEADROOM_FLOOR, DEFAULT_SESSION_SHARE, LaunchUsage, SessionShare,
    calibrate_session_share, newer_reading, reading_from_rate_limit_info, waiting_on_limit,
};
use ah_claude_cloud::{CloudClient, CloudError, derive_state};
use ah_config_types::cloud::{CloudAccountConfig, CloudConfig, canary_repository_url};
use ah_domain_types::cloud_account::{
    CloudAccountRecord, CloudAccountUsageRecord, CloudUsageWindow, is_account_label,
};
use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionRecord, CloudSessionState, MAX_FACT_CHARS, MAX_TEXT_CHARS,
    MAX_URL_CHARS,
};
use ah_local_db::{CloudLaunchEnd, CloudLaunchOutcome, CloudLaunchStore, NewCloudLaunch};
use clap::Args;
use serde::Serialize;
use serde_json::json;

use super::commands::{
    CloudCommandFailed, CmdResult, Ctx, fit_text, registry_state, warn_unshared,
};
use super::registry::{Registry, RegistryError, Sharing};

/// The default age a passing preflight may have for a launch.
pub const DEFAULT_PREFLIGHT_MAX_AGE: Duration = Duration::from_secs(6 * 3600);
/// The default bound of the canary and of a usage probe.
pub const DEFAULT_CANARY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// How often the canary and the probe read their session.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// `ah cloud preflight`.
#[derive(Args, Clone, Debug)]
pub struct PreflightArgs {
    /// An account label to check (repeatable)
    #[arg(long = "account", value_name = "LABEL", required = true)]
    pub accounts: Vec<String>,
    /// The repositories of the batch (URLs)
    #[arg(long, value_name = "REPO", num_args = 1.., required = true)]
    pub repos: Vec<String>,
    /// The launches the headroom is checked against (default 1: one launch;
    /// the number of repositories is not the number of launches)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    pub batch_size: Option<u32>,
    /// How often the canary's session is read, in milliseconds
    #[arg(long, value_name = "MS", hide = true, default_value_t = 10_000,
          value_parser = clap::value_parser!(u64).range(10..))]
    pub poll_interval_ms: u64,
}

/// `ah cloud launch`.
#[derive(Args, Clone, Debug)]
pub struct LaunchArgs {
    /// The account label, or `auto` for the depletion policy's choice
    #[arg(long, value_name = "LABEL|auto")]
    pub account: String,
    /// The session's repository first, then repositories it changes through
    /// patch bundles (repeatable)
    #[arg(long = "repo", value_name = "REPO", required = true)]
    pub repos: Vec<String>,
    /// The task, or `-` to read it from stdin
    #[arg(long, value_name = "TEXT")]
    pub prompt: String,
    /// The batch id recorded on the session
    #[arg(long, value_name = "ID")]
    pub batch: String,
    /// The issue or task key recorded on the session
    #[arg(long, value_name = "KEY")]
    pub task_key: String,
    /// The issue's path in the first repository (needed with several
    /// repositories: their patch bundles are written beside it)
    #[arg(long, value_name = "PATH")]
    pub issue: Option<String>,
    /// The revision to start from (a branch of the remote or a commit;
    /// default: the remote's default branch)
    #[arg(long, value_name = "REF")]
    pub revision: Option<String>,
    /// Refuse instead of waiting for a launch slot or the spacing
    #[arg(long)]
    pub no_wait: bool,
    /// `--service cursor|antigravity`: the declared environment whose
    /// binding (written by `ah cloud env apply`) the agent runs in. Without
    /// it, Cursor picks the repository's saved environment, else its
    /// `.cursor/environment.json`; Antigravity requires it (the binding names
    /// the remote project)
    #[arg(long, value_name = "ENV")]
    pub environment: Option<String>,
    /// The cloud work queued, this launch included (default 1): the queue
    /// depth a banked-reset claim of `--account auto` is decided and logged
    /// with (CLD-AREQ17)
    #[arg(long, value_name = "N", default_value_t = 1,
          value_parser = clap::value_parser!(u32).range(1..))]
    pub queue_depth: u32,
    /// How often a usage probe's session is read, in milliseconds
    #[arg(long, value_name = "MS", hide = true, default_value_t = 10_000,
          value_parser = clap::value_parser!(u64).range(10..))]
    pub poll_interval_ms: u64,
}

// ---------------------------------------------------------------------------
// Settings

/// `[cloud.preflight]`, `[cloud.launch]` and `[cloud.accounts]`, resolved.
pub(super) struct Settings {
    /// The canary repository's clone URL, or why there is none (the refusal
    /// naming `cloud.preflight.canary-repository`): the canary and the usage
    /// probe fail closed on it.
    canary_repository: Result<String, String>,
    preflight_max_age_ms: i64,
    canary_timeout: Duration,
    /// `cloud.launch.provision-wait`.
    provision_wait: Duration,
    limits: HostLimits,
    clones_dir: PathBuf,
    launcher_dir: PathBuf,
    accounts_root: PathBuf,
    floor: f64,
    share: f64,
    /// `cloud.launch.drain-horizon` (CLD-AREQ10, CLD-AREQ17).
    policy: DepletionPolicy,
    /// `cloud.launch.max-running-per-account`.
    max_running: u32,
    accounts: BTreeMap<String, CloudAccountConfig>,
    host: String,
    /// `cloud.launch.environment`, the default of every account.
    environment: Option<String>,
    /// `AH_CLAUDE_CLOUD_BASE_URL`, for the calls the launcher makes itself.
    api_base: Option<String>,
}

fn usage_error(ctx: &Ctx, message: impl Into<String>) -> CloudCommandFailed {
    CloudCommandFailed::new("usage", message, ctx.json)
}

fn duration_key(
    ctx: &Ctx,
    key: &str,
    value: Option<&str>,
    default: Duration,
) -> CmdResult<Duration> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(text) => ah_config_types::duration::parse_config_duration(text)
            .ok()
            .filter(|d| !d.is_zero())
            .ok_or_else(|| usage_error(ctx, format!("{key} {text:?} is not a positive duration"))),
    }
}

fn share_key(ctx: &Ctx, key: &str, value: Option<f64>, default: f64) -> CmdResult<f64> {
    match value {
        None => Ok(default),
        Some(v) if v.is_finite() && (0.0..1.0).contains(&v) => Ok(v),
        Some(_) => Err(usage_error(
            ctx,
            format!("{key} must be a number from 0 to below 1"),
        )),
    }
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map_or_else(|| PathBuf::from(path), |h| h.join(rest)),
        None => PathBuf::from(path),
    }
}

impl Settings {
    fn from_config(ctx: &Ctx, config: CloudConfig) -> CmdResult<Self> {
        let canary_repository = canary_repository_url(
            config.preflight.as_ref().and_then(|p| p.canary_repository.as_deref()),
        );
        let launch = config.launch.unwrap_or_default();
        let base = ah_domain_types::ah_state_base_dir()
            .ok_or_else(|| usage_error(ctx, "no Agent Harbor state directory; set AH_HOME"))?;
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let mut limits = HostLimits::defaults(cpus);
        let spacing = duration_key(
            ctx,
            "cloud.launch.min-spacing",
            launch.min_spacing.as_deref(),
            Duration::from_millis(limits.min_spacing_ms as u64),
        )?;
        limits.min_spacing_ms = i64::try_from(spacing.as_millis()).unwrap_or(i64::MAX);
        if let Some(max) = launch.max_in_flight {
            if max == 0 {
                return Err(usage_error(
                    ctx,
                    "cloud.launch.max-in-flight must be at least 1",
                ));
            }
            limits.max_in_flight = max;
        }
        if let Some(load) = launch.max_load {
            if !(load.is_finite() && load > 0.0) {
                return Err(usage_error(
                    ctx,
                    "cloud.launch.max-load must be a positive number",
                ));
            }
            limits.max_load = load;
        }
        limits.launch_timeout = duration_key(
            ctx,
            "cloud.launch.launch-timeout",
            launch.launch_timeout.as_deref(),
            limits.launch_timeout,
        )?;
        let max_age = duration_key(
            ctx,
            "cloud.launch.preflight-max-age",
            launch.preflight_max_age.as_deref(),
            DEFAULT_PREFLIGHT_MAX_AGE,
        )?;
        let drain_horizon = duration_key(
            ctx,
            "cloud.launch.drain-horizon",
            launch.drain_horizon.as_deref(),
            Duration::from_millis(DEFAULT_DRAIN_HORIZON_MS as u64),
        )?;
        let max_running = launch.max_running_per_account.unwrap_or(DEFAULT_MAX_RUNNING_PER_ACCOUNT);
        let accounts = config.accounts.unwrap_or_default();
        if max_running == 0 || accounts.values().any(|account| account.max_running == Some(0)) {
            return Err(usage_error(
                ctx,
                "cloud.launch.max-running-per-account and cloud.accounts.<label>.max-running \
                 must be at least 1",
            ));
        }
        for label in accounts.keys() {
            if !is_account_label(label) {
                return Err(usage_error(
                    ctx,
                    format!(
                        "cloud.accounts.{label} is not an account label (lower-case letters, digits, '.', '_', '-')"
                    ),
                ));
            }
        }
        Ok(Self {
            canary_repository,
            preflight_max_age_ms: i64::try_from(max_age.as_millis()).unwrap_or(i64::MAX),
            canary_timeout: duration_key(
                ctx,
                "cloud.launch.canary-timeout",
                launch.canary_timeout.as_deref(),
                DEFAULT_CANARY_TIMEOUT,
            )?,
            provision_wait: duration_key(
                ctx,
                "cloud.launch.provision-wait",
                launch.provision_wait.as_deref(),
                DEFAULT_PROVISION_WAIT,
            )?,
            limits,
            clones_dir: launch
                .clones_dir
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map_or_else(|| base.join("cloud-clones"), expand_home),
            launcher_dir: base.join("cloud-launcher"),
            accounts_root: base.join("cloud-accounts"),
            floor: share_key(
                ctx,
                "cloud.launch.headroom-floor",
                launch.headroom_floor,
                DEFAULT_HEADROOM_FLOOR,
            )?,
            share: share_key(
                ctx,
                "cloud.launch.session-share",
                launch.session_share,
                DEFAULT_SESSION_SHARE,
            )?,
            policy: DepletionPolicy {
                drain_horizon_ms: i64::try_from(drain_horizon.as_millis()).unwrap_or(i64::MAX),
            },
            max_running,
            accounts,
            host: super::watch::host_name(),
            environment: launch
                .environment
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .map(str::to_owned),
            api_base: ctx.env.base_url.clone(),
        })
    }

    /// The configured account labels, sorted.
    pub(super) fn account_labels(&self) -> Vec<String> {
        self.accounts.keys().cloned().collect()
    }

    /// This host's name.
    pub(super) fn host(&self) -> &str {
        &self.host
    }

    /// The account's cap on running sessions.
    pub(super) fn max_running_of(&self, account: &str) -> u32 {
        self.accounts
            .get(account)
            .and_then(|a| a.max_running)
            .unwrap_or(self.max_running)
    }

    /// The account's Agent Harbor browser profile (the web route), when
    /// configured.
    pub(super) fn browser_profile_of(&self, account: &str) -> Option<&str> {
        self.accounts
            .get(account)
            .and_then(|a| a.browser_profile.as_deref())
            .map(str::trim)
            .filter(|profile| !profile.is_empty())
    }

    /// The account's `ah account-limits` id, when configured.
    pub(super) fn limits_account_of(&self, account: &str) -> Option<&str> {
        self.accounts
            .get(account)
            .and_then(|a| a.limits_account.as_deref())
            .map(str::trim)
            .filter(|id| !id.is_empty())
    }

    pub(super) fn logins(&self) -> HeldLogins {
        HeldLogins {
            dirs: self.config_dir_logins(),
        }
    }

    fn config_dir_logins(&self) -> ConfigDirLogins {
        let configured = self
            .accounts
            .iter()
            .filter_map(|(label, account)| {
                account
                    .claude_config_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .map(|d| (label.clone(), expand_home(d)))
            })
            .collect();
        ConfigDirLogins::new(
            self.accounts_root.clone(),
            configured,
            dirs::home_dir().as_deref(),
        )
    }

    /// The environment `account`'s launches run in, as configured (an id or
    /// a name): its own, else `cloud.launch.environment`.
    fn environment_of(&self, account: &str) -> Option<&str> {
        self.accounts
            .get(account)
            .and_then(|a| a.environment.as_deref())
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .or(self.environment.as_deref())
    }

    fn floor_of(&self, account: &str) -> f64 {
        self.accounts
            .get(account)
            .and_then(|a| a.headroom_floor)
            .filter(|f| f.is_finite() && (0.0..1.0).contains(f))
            .unwrap_or(self.floor)
    }

    fn configured_share_of(&self, account: &str) -> f64 {
        self.accounts
            .get(account)
            .and_then(|a| a.session_share)
            .filter(|s| s.is_finite() && (0.0..1.0).contains(s))
            .unwrap_or(self.share)
    }
}

/// The logins of `ah cloud preflight`, `ah cloud launch` and `ah cloud
/// watch` (spec § "Accounts and their logins").
pub(super) struct HeldLogins {
    dirs: ConfigDirLogins,
}

impl HeldLogins {
    /// The logins of the `[cloud]` configuration of `ctx`.
    pub(super) fn of(ctx: &Ctx) -> CmdResult<Self> {
        Ok(settings(ctx)?.logins())
    }

    /// The held login of `account`, materialized into the account's config
    /// dir as [`Self::login`] does; `Ok(None)` when the credential registry
    /// holds no Claude account named `account`.
    pub(super) async fn held(&self, account: &str) -> Result<Option<AccountLogin>, LoginError> {
        match self.materialize(account).await? {
            true => self.dirs.login(account).map(Some),
            false => Ok(None),
        }
    }

    /// The login of `account`. When the credential registry holds a Claude
    /// account named `account`, its held full login is materialized into the
    /// account's config dir first, under the held-login lock (refreshed when
    /// it expires within the launch margin, its identity seeded in
    /// `.claude.json`); a login that cannot be is
    /// [`LoginError::Unavailable`]. Without such an account the dir is the
    /// operator's, read as it is.
    pub(super) async fn login(&self, account: &str) -> Result<AccountLogin, LoginError> {
        self.materialize(account).await?;
        self.dirs.login(account)
    }

    /// Materializes the held login of `account` into its config dir;
    /// `Ok(false)` when the credential registry holds none.
    async fn materialize(&self, account: &str) -> Result<bool, LoginError> {
        use ah_credentials::claude_full_login::{FullLoginEndpoints, materialize_cloud_login};
        let dir = self.dirs.usable_dir(account)?;
        let unavailable = |detail: String| LoginError::Unavailable {
            account: account.to_owned(),
            detail,
        };
        let credentials = crate::agent::repo_llm_policy::process_credentials_config()
            .map_err(|e| unavailable(format!("{e:#}")))?;
        let endpoints = FullLoginEndpoints::from_env()
            .map_err(|e| unavailable(format!("{e} [{}]", e.code())))?;
        let materialized = materialize_cloud_login(&credentials, account, &dir, &endpoints)
            .await
            .map_err(|e| {
            let hint = if ah_credentials::claude_full_relogin::needs_relogin(&e) {
                format!("; run `ah credentials relogin {account}`")
            } else {
                String::new()
            };
            unavailable(format!("{e} [{}]{hint}", e.code()))
        })?;
        Ok(materialized.is_some())
    }
}

pub(super) fn settings(ctx: &Ctx) -> CmdResult<Settings> {
    let config = super::registry::configured_cloud_section(&ctx.access.user_config_path)
        .map(Option::unwrap_or_default)
        .map_err(|e| usage_error(ctx, format!("{e:#}")))?;
    Settings::from_config(ctx, config)
}

pub(super) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// An API client reading the token of `login`'s config dir (never the
/// ambient `CLAUDE_CODE_OAUTH_TOKEN`).
pub(super) fn client_of(ctx: &Ctx, login: &AccountLogin) -> Result<CloudClient, CloudError> {
    let base = base_url_from_override(ctx.env.base_url.as_deref())?;
    CloudClient::new(
        base,
        &TokenSource::CredentialsFile(
            login.config_dir.join(ah_claude_cloud::token::CREDENTIALS_FILE),
        ),
    )
}

// ---------------------------------------------------------------------------
// Usage readings

/// The reading the newest `rate_limit_event` of `events` gives, for the
/// session `session_id` of `account` (spec § Usage readings). `None` when
/// the account is not a label (a read that recorded an e-mail address) or
/// the events hold no reading.
pub(super) fn reading_of_events(
    account: &str,
    session_id: &str,
    events: &[Event],
    host: &str,
) -> Option<CloudAccountUsageRecord> {
    if !is_account_label(account) {
        return None;
    }
    let (info, observed) = newest_rate_limit(events)?;
    let mut reading = reading_from_rate_limit_info(
        info,
        account,
        &fit_text(host, MAX_FACT_CHARS),
        observed.unwrap_or_else(now_ms),
        &format!("session:{session_id}"),
    )?;
    for window in [&mut reading.five_hour, &mut reading.seven_day].into_iter().flatten() {
        window.status = fit_text(&window.status, MAX_FACT_CHARS);
    }
    reading.validate().ok()?;
    Some(reading)
}

/// Records `readings` in the registry; a failure is a warning, never the
/// command's failure (the reading is a by-product of the read).
pub(super) async fn record_readings(registry: &Registry, readings: Vec<CloudAccountUsageRecord>) {
    if readings.is_empty() {
        return;
    }
    let records: Vec<CloudAccountRecord> =
        readings.into_iter().map(CloudAccountRecord::Usage).collect();
    match registry.record_account(&records).await {
        Ok(sharing) => warn_unshared(&sharing),
        Err(error) => {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "warning: usage reading not recorded: {error}"
            );
        }
    }
}

/// The reading `ah account-limits` holds for `limits_account`
/// (`claude:<name>`): its latest account-wide `rolling_5h` and `weekly`
/// windows, observed at the older of the two.
async fn account_limits_reading(
    registry: &Registry,
    account: &str,
    limits_account: &str,
    host: &str,
) -> Option<CloudAccountUsageRecord> {
    use ah_account_limits::WindowKind;
    let rows = ah_local_db::AccountLimitStore::for_database(registry.database())
        .latest_windows(registry.org_id(), Some(limits_account))
        .await
        .ok()?;
    let window = |kind: WindowKind| {
        rows.iter()
            .map(|r| &r.values)
            .find(|v| v.scope.is_empty() && v.window_kind == kind)
            .and_then(|v| {
                Some((
                    CloudUsageWindow {
                        utilization: v.used_percent? / 100.0,
                        resets_at_ms: v.reset_at_ms,
                        status: String::new(),
                    },
                    v.observed_at_ms,
                ))
            })
    };
    let five = window(WindowKind::Rolling5h);
    let seven = window(WindowKind::Weekly);
    let observed = [five.as_ref().map(|w| w.1), seven.as_ref().map(|w| w.1)]
        .into_iter()
        .flatten()
        .min()?;
    let reading = CloudAccountUsageRecord {
        account: account.to_owned(),
        host: fit_text(host, MAX_FACT_CHARS),
        observed_at_ms: observed,
        source: "account-limits".to_owned(),
        five_hour: five.map(|w| w.0),
        seven_day: seven.map(|w| w.0),
    };
    reading.validate().ok().map(|()| reading)
}

/// The account's reading: the newer of the registry's and `ah
/// account-limits`'.
async fn account_reading(
    s: &Settings,
    registry: &Registry,
    account: &str,
) -> Option<CloudAccountUsageRecord> {
    let registered = registry.usage(account).await.ok().flatten();
    let limits = match s.accounts.get(account).and_then(|a| a.limits_account.as_deref()) {
        Some(id) => account_limits_reading(registry, account, id, &s.host).await,
        None => None,
    };
    newer_reading(registered, limits)
}

/// The account's session share: calibrated from its launches, else the
/// configured value (spec § Calibrating the session share).
async fn session_share(s: &Settings, registry: &Registry, account: &str) -> SessionShare {
    let launches = CloudLaunchStore::new(registry.database().pool())
        .of_account(registry.org_id(), account)
        .await
        .unwrap_or_default();
    let usages: Vec<LaunchUsage> = launches
        .iter()
        .filter(|l| l.outcome == CloudLaunchOutcome::Launched)
        .filter_map(|l| {
            Some(LaunchUsage {
                observed_at_ms: l.usage_observed_at_ms?,
                utilization: l.usage_utilization?,
                resets_at_ms: l.usage_resets_at_ms?,
            })
        })
        .collect();
    calibrate_session_share(&usages, s.configured_share_of(account))
}

// ---------------------------------------------------------------------------
// One launch through the host gate

/// What to launch.
struct LaunchRequest<'a> {
    login: &'a AccountLogin,
    repos: &'a [String],
    prompt: String,
    batch_id: String,
    task_key: String,
    issue: Option<&'a str>,
    revision: Option<&'a str>,
    wait: bool,
}

/// A launch that did not create a session: `refused` by a gate (exit 13) or
/// `failed` on the host (exit 5).
#[derive(Debug, Clone)]
pub(super) struct LaunchFailure {
    pub(super) code: &'static str,
    pub(super) message: String,
    pub(super) refused: bool,
}

impl LaunchFailure {
    fn refused(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            refused: true,
        }
    }

    fn failed(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            refused: false,
        }
    }

    fn of_launch(error: &LaunchError) -> Self {
        match error {
            LaunchError::InFlight { .. } => Self::refused(error.code(), error.to_string()),
            other => Self::failed(other.code(), other.to_string()),
        }
    }
}

/// What a launch created.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Launched {
    pub(super) session_id: String,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) account: String,
    pub(super) repo: String,
    pub(super) revision: String,
    pub(super) batch_id: String,
    pub(super) task_key: String,
    pub(super) host: String,
    /// The environment id the session was started in
    /// (`remote.defaultEnvironmentId`), when one is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) environment: Option<String>,
    /// The environment the session reports it runs in (`environment_id` of
    /// its record), when it was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) environment_seen: Option<String>,
    pub(super) bundles: Vec<serde_json::Value>,
    pub(super) registry: Sharing,
}

/// One launch (spec § `ah cloud launch`, steps 3 to 6).
/// The default of `cloud.launch.provision-wait`.
const DEFAULT_PROVISION_WAIT: Duration = Duration::from_secs(60);
/// How often a launch reads its new session's events while it provisions.
const PROVISION_POLL: Duration = Duration::from_secs(2);

/// A cloud-session client for `login`, at the API base of `s`.
fn account_client(s: &Settings, login: &AccountLogin) -> Result<CloudClient, CloudError> {
    base_url_from_override(s.api_base.as_deref()).and_then(|base| {
        CloudClient::new(
            base,
            &TokenSource::CredentialsFile(
                login.config_dir.join(ah_claude_cloud::token::CREDENTIALS_FILE),
            ),
        )
    })
}

/// Follows `session_id`'s events (from after `after_seq`) for at most
/// `wait` until its newest `provision` step completes or fails (spec §
/// "Provisioning and the container limit"). `Ok(None)` when it did not end
/// in time or the events could not be read: provisioning is then unknown,
/// never assumed failed.
pub(super) async fn await_provision(
    client: &CloudClient,
    session_id: &str,
    after_seq: Option<u64>,
    wait: Duration,
) -> Option<ProvisionOutcome> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match client.events_since(session_id, after_seq).await {
            Ok(events) => match provision_outcome(&events, after_seq) {
                Some(ProvisionOutcome::Pending) | None => {
                    // A session that answers has a sandbox, whether or not
                    // a provision step was logged (a warm one is reused).
                    let answered = events.iter().any(|e| {
                        e.payload.get("type").and_then(serde_json::Value::as_str)
                            == Some("assistant")
                    });
                    if answered {
                        return Some(ProvisionOutcome::Provisioned);
                    }
                }
                ended => return ended,
            },
            Err(error) => {
                tracing::warn!(%error, session_id, "cloud: the provision events were not read");
            }
        }
        if std::time::Instant::now() + PROVISION_POLL > deadline {
            return None;
        }
        tokio::time::sleep(PROVISION_POLL).await;
    }
}

/// The environment id a launch of `login`'s account runs in (spec § "The
/// environment of a launch"): `None` when none is configured; else the
/// configured id or name resolved against the account's environment list.
/// Refused (`environment_unavailable`) when it cannot be resolved.
async fn launch_environment(
    s: &Settings,
    login: &AccountLogin,
) -> Result<Option<String>, LaunchFailure> {
    let Some(wanted) = s.environment_of(&login.account) else {
        return Ok(None);
    };
    let refuse = |why: String| {
        LaunchFailure::refused(
            "environment_unavailable",
            format!("{}: environment {wanted:?}: {why}", login.account),
        )
    };
    let org = login
        .organization_uuid
        .as_deref()
        .ok_or_else(|| refuse("the account's .claude.json names no organizationUuid".to_owned()))?;
    let client = account_client(s, login).map_err(|e| refuse(e.to_string()))?;
    let environments = client.list_environments(org).await.map_err(|e| refuse(e.to_string()))?;
    resolve_environment(wanted, &environments).map(Some).map_err(refuse)
}

async fn launch_one(
    s: &Settings,
    registry: &Registry,
    req: LaunchRequest<'_>,
) -> Result<Launched, LaunchFailure> {
    // Resolved before the host slot is taken: it is a network call.
    let environment = launch_environment(s, req.login).await?;
    let plan = plan_launch(
        req.repos,
        AttachSupport::PrimaryOnly,
        req.issue.unwrap_or(""),
    )
    .map_err(|e| LaunchFailure::refused("invalid_launch", e.to_string()))?;
    if !plan.bundles.is_empty() && req.issue.is_none() {
        return Err(LaunchFailure::refused(
            "invalid_launch",
            "a launch with several repositories needs --issue (the bundles are written beside it)",
        ));
    }
    let primary = req.repos.first().cloned().unwrap_or_default();
    let prompt = if plan.prompt_addendum.is_empty() {
        req.prompt.clone()
    } else {
        format!("{}\n\n{}", req.prompt, plan.prompt_addendum)
    };
    let clone = clone_dir_for(&s.clones_dir, &primary).ok_or_else(|| {
        LaunchFailure::refused(
            "invalid_launch",
            format!("{} has no usable name", redact_url(&primary)),
        )
    })?;

    // The slot: at most max-in-flight launches on this host.
    let (dir, max, wait) = (s.launcher_dir.clone(), s.limits.max_in_flight, req.wait);
    let slot =
        tokio::task::spawn_blocking(move || acquire_slot(&dir, max, wait, Duration::from_secs(1)))
            .await
            .map_err(|e| LaunchFailure::failed("launch_failed", e.to_string()))?
            .map_err(|e| LaunchFailure::of_launch(&e))?;

    // Load, then spacing, while holding the slot.
    let store = CloudLaunchStore::new(registry.database().pool());
    let org = registry.org_id();
    loop {
        let last = store
            .last_start(org, &s.host)
            .await
            .map_err(|e| LaunchFailure::failed("launch_failed", format!("the launch log: {e}")))?;
        match admit(now_ms(), last, load_average().unwrap_or(0.0), &s.limits) {
            Admission::Go => break,
            Admission::Overloaded { load, max } => {
                return Err(LaunchFailure::refused(
                    "host_overloaded",
                    format!("the load average {load:.1} is above cloud.launch.max-load {max:.1}"),
                ));
            }
            Admission::WaitSpacing(ms) if req.wait => {
                tokio::time::sleep(Duration::from_millis(ms.max(1) as u64)).await;
            }
            Admission::WaitSpacing(ms) => {
                return Err(LaunchFailure::refused(
                    "spacing",
                    format!(
                        "the previous launch on this host started less than the spacing ago; wait {ms} ms"
                    ),
                ));
            }
        }
    }

    let account = req.login.account.clone();
    let seven = account_reading(s, registry, &account).await.and_then(|r| {
        let w = r.seven_day?;
        Some((r.observed_at_ms, w.utilization, w.resets_at_ms?))
    });
    let launch_id = store
        .start(
            org,
            &NewCloudLaunch {
                host: s.host.clone(),
                account: account.clone(),
                batch_id: req.batch_id.clone(),
                task_key: req.task_key.clone(),
                repo: redact_url(&primary),
                started_at_ms: now_ms(),
                usage_observed_at_ms: seven.map(|s| s.0),
                usage_utilization: seven.map(|s| s.1),
                usage_resets_at_ms: seven.map(|s| s.2),
            },
        )
        .await
        .map_err(|e| LaunchFailure::failed("launch_failed", format!("the launch log: {e}")))?;

    // The shared clone, the trust entry, the environment and the pty, under
    // the clone's lock.
    let (config_dir, timeout, revision) = (
        req.login.config_dir.clone(),
        s.limits.launch_timeout,
        req.revision.map(str::to_owned),
    );
    let (clone_dir, url) = (clone.clone(), primary.clone());
    let (seeded_environment, launched_environment) = (environment.clone(), environment);
    let ran =
        tokio::task::spawn_blocking(move || -> Result<(String, LaunchedSession), LaunchError> {
            let _lock = lock_clone(&clone_dir)?;
            let commit = prepare_clone(&clone_dir, &url, revision.as_deref())?;
            seed_onboarding(&config_dir)?;
            seed_trust(&config_dir, &clone_dir)?;
            if let Some(id) = &seeded_environment {
                seed_default_environment(&config_dir, id)?;
            }
            let claude = which::which("claude")
                .map_err(|_| LaunchError::Io("claude is not on PATH".to_owned()))?;
            let session = launch_in_pty(&claude, &prompt, &clone_dir, &config_dir, timeout)?;
            Ok((commit, session))
        })
        .await
        .map_err(|e| LaunchFailure::failed("launch_failed", e.to_string()))?;
    drop(slot);

    let (revision, session) = match ran {
        Ok(ran) => ran,
        Err(error) => {
            let failure = LaunchFailure::of_launch(&error);
            let end = CloudLaunchEnd {
                outcome: CloudLaunchOutcome::Failed,
                revision: String::new(),
                session_id: String::new(),
                detail: fit_text(&failure.message, MAX_TEXT_CHARS),
                finished_at_ms: now_ms(),
            };
            if let Err(e) = store.finish(org, launch_id, &end).await {
                tracing::warn!(error = %e, "cloud launch: the launch log was not closed");
            }
            return Err(failure);
        }
    };
    let end = CloudLaunchEnd {
        outcome: CloudLaunchOutcome::Launched,
        revision: revision.clone(),
        session_id: session.session_id.clone(),
        detail: String::new(),
        finished_at_ms: now_ms(),
    };
    if let Err(e) = store.finish(org, launch_id, &end).await {
        tracing::warn!(error = %e, "cloud launch: the launch log was not closed");
    }

    let record = CloudSessionRecord {
        session_id: session.session_id.clone(),
        url: fit_text(&session.url, MAX_URL_CHARS),
        account: account.clone(),
        repo: fit_text(&redact_url(&primary), MAX_FACT_CHARS),
        revision: revision.clone(),
        batch_id: fit_text(&req.batch_id, MAX_FACT_CHARS),
        task_key: fit_text(&req.task_key, MAX_FACT_CHARS),
        launch_host: fit_text(&s.host, MAX_FACT_CHARS),
        state: CloudSessionState::Running,
        title: fit_text(&session.title, MAX_TEXT_CHARS),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    };
    let sharing = match registry.record(&record).await {
        Ok(written) => written.sharing,
        Err(error) => Sharing::NotYetShared {
            reason: format!("the session was created but its record was refused: {error}"),
        },
    };
    warn_unshared(&sharing);

    // The session exists; whether its sandbox could start shows only in its
    // events (the container limit leaves its list row `finished`).
    let client = account_client(s, req.login)
        .map_err(|error| tracing::warn!(%error, "cloud launch: no client to follow the session"))
        .ok();
    let provisioned = match &client {
        Some(client) => await_provision(client, &session.session_id, None, s.provision_wait).await,
        None => None,
    };
    if let Some(ProvisionOutcome::Failed {
        capacity,
        category,
        detail,
    }) = provisioned
    {
        let failed = CloudSessionRecord {
            state: CloudSessionState::Failed,
            state_detail: fit_text(
                &format!(
                    "provision failed ({}): {detail}",
                    category.as_deref().unwrap_or("?")
                ),
                MAX_TEXT_CHARS,
            ),
            observed_at_ms: now_ms(),
            ..record.clone()
        };
        if let Err(error) = registry.record(&failed).await {
            tracing::warn!(%error, "cloud launch: the failed provision was not recorded");
        }
        let message = format!(
            "session {} was created but its sandbox was not provisioned: {detail}",
            session.session_id
        );
        return Err(if capacity {
            LaunchFailure::refused(
                "capacity_refused",
                format!(
                    "{message} ({account} is at its organization's container limit; launch \
                     again when one of its sessions ends)"
                ),
            )
        } else {
            LaunchFailure::failed("provision_failed", message)
        });
    }
    // Read back the environment the session got, when one was asked for.
    let environment_seen = match (&launched_environment, &client) {
        (Some(_), Some(client)) => client
            .get_session(&session.session_id)
            .await
            .ok()
            .and_then(|row| row.environment_id),
        _ => None,
    };
    if let (Some(wanted), Some(seen)) = (&launched_environment, &environment_seen) {
        if wanted != seen {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "warning: cloud launch: session {} runs in environment {seen}, not the \
                 configured {wanted}",
                session.session_id
            );
        }
    }
    Ok(Launched {
        session_id: session.session_id,
        url: record.url,
        title: record.title,
        account,
        repo: record.repo,
        revision,
        batch_id: record.batch_id,
        task_key: record.task_key,
        host: record.launch_host,
        environment: launched_environment,
        environment_seen,
        bundles: plan
            .bundles
            .iter()
            .map(|b| json!({"repo": b.repo_url, "path": b.path}))
            .collect(),
        registry: sharing,
    })
}

// ---------------------------------------------------------------------------
// Following a launched session

/// What [`follow`] reads.
struct Follow<'a> {
    client: &'a CloudClient,
    account: &'a str,
    session_id: &'a str,
    poll: Duration,
    deadline: std::time::Instant,
    /// Stop at the first usage reading (a probe) rather than when the
    /// session stops (the canary).
    until_reading: bool,
}

/// Reads the session until it is no longer `running` (or the deadline
/// passes), recording each read and the readings its events hold. Answers
/// the last state, branches and events read; no state when the deadline
/// passed.
async fn follow(
    s: &Settings,
    registry: &Registry,
    f: Follow<'_>,
) -> (Option<CloudState>, Vec<String>, Vec<Event>) {
    let Follow {
        client,
        account,
        session_id,
        poll,
        deadline,
        until_reading,
    } = f;
    loop {
        let session = client.get_session(session_id).await;
        let page = client.events_page(session_id, SortOrder::Desc, None, None).await;
        if let (Ok(session), Ok(page)) = (&session, &page) {
            let facts = EventFacts::from_events(&page.data);
            let derived = derive_state(session, &facts);
            let newest_seq = page.data.iter().filter_map(|e| e.sequence_num).max();
            let mut record =
                super::commands::record_of(session, &derived, account, newest_seq, None);
            record.account = account.to_owned();
            if let Err(error) = registry.record(&record).await {
                tracing::warn!(%error, session_id, "cloud launch: the session's record was refused");
            }
            let reading = reading_of_events(account, session_id, &page.data, &s.host);
            let have_reading = reading.is_some();
            record_readings(registry, reading.into_iter().collect()).await;
            let stopped = derived.state != CloudState::Running;
            if (until_reading && have_reading) || (!until_reading && stopped) {
                return (
                    Some(derived.state),
                    session.external_metadata.branches(),
                    page.data.clone(),
                );
            }
            if registry_state(&derived) == CloudSessionState::Archived {
                return (
                    Some(derived.state),
                    session.external_metadata.branches(),
                    page.data.clone(),
                );
            }
        }
        if std::time::Instant::now() + poll > deadline {
            return (None, Vec::new(), Vec::new());
        }
        tokio::time::sleep(poll).await;
    }
}

// ---------------------------------------------------------------------------
// ah cloud preflight

struct CliPreflightEnv<'a> {
    ctx: &'a Ctx,
    s: &'a Settings,
    registry: &'a Registry,
    /// The login of the account this preflight checks, materialized before
    /// the checks run.
    login: Result<AccountLogin, LoginError>,
    poll: Duration,
}

impl PreflightEnv for CliPreflightEnv<'_> {
    fn now_ms(&self) -> i64 {
        now_ms()
    }

    fn login(&self, account: &str) -> Result<AccountLogin, LoginError> {
        match &self.login {
            Ok(login) if login.account != account => Err(LoginError::Missing {
                account: account.to_owned(),
                detail: format!("this preflight checks {}", login.account),
            }),
            other => other.clone(),
        }
    }

    fn client(&self, login: &AccountLogin) -> Result<CloudClient, CloudError> {
        client_of(self.ctx, login)
    }

    async fn canary(&self, login: &AccountLogin) -> Result<CanaryRun, String> {
        let canary_repository = self.s.canary_repository.clone()?;
        let remote = CanaryRemote::new(canary_repository.clone())?;
        let branch = canary_branch(&login.account);
        // The session pushes; the host lists and deletes with its own git
        // credentials (spec § `ah cloud preflight`, `canary`).
        run_canary(&remote, &branch, || {
            self.canary_session(login, canary_repository.clone())
        })
        .await
    }

    async fn reading(&self, account: &str) -> Option<CloudAccountUsageRecord> {
        account_reading(self.s, self.registry, account).await
    }
}

impl CliPreflightEnv<'_> {
    /// Launches the canary session and follows it to its end.
    async fn canary_session(
        &self,
        login: &AccountLogin,
        canary_repository: String,
    ) -> Result<CanarySession, String> {
        let repos = vec![canary_repository];
        let launched = launch_one(
            self.s,
            self.registry,
            LaunchRequest {
                login,
                repos: &repos,
                prompt: canary_prompt(&login.account),
                batch_id: format!("preflight-{}-{}", login.account, now_ms()),
                task_key: "canary".to_owned(),
                issue: None,
                revision: None,
                wait: true,
            },
        )
        .await
        .map_err(|f| format!("{}: {}", f.code, f.message))?;
        let client = client_of(self.ctx, login).map_err(|e| e.to_string())?;
        let deadline = std::time::Instant::now() + self.s.canary_timeout;
        let (state, branches, _) = follow(
            self.s,
            self.registry,
            Follow {
                client: &client,
                account: &login.account,
                session_id: &launched.session_id,
                poll: self.poll,
                deadline,
                until_reading: false,
            },
        )
        .await;
        let branch = canary_branch(&login.account);
        let events = match state {
            Some(_) => client.events_since(&launched.session_id, None).await.unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(CanarySession {
            session_id: Some(launched.session_id),
            state,
            branch_recorded: branches.contains(&branch),
            push_seen: canary_push_seen(&events, &branch),
        })
    }
}

/// `ah cloud preflight` (spec § `ah cloud preflight`).
pub(super) async fn preflight(ctx: &Ctx, args: &PreflightArgs) -> CmdResult<()> {
    for account in &args.accounts {
        if !is_account_label(account) {
            return Err(usage_error(
                ctx,
                format!("{account:?} is not an account label"),
            ));
        }
    }
    let s = settings(ctx)?;
    let registry = ctx.registry().await?;
    let logins = s.logins();
    let batch_size = args.batch_size.unwrap_or(1);
    let mut answers = Vec::new();
    let mut all_passed = true;
    for account in &args.accounts {
        let request = PreflightRequest {
            account: account.clone(),
            host: fit_text(&s.host, MAX_FACT_CHARS),
            repos: args.repos.clone(),
            batch_size,
            floor: s.floor_of(account),
            share: session_share(&s, &registry, account).await,
        };
        let env = CliPreflightEnv {
            ctx,
            s: &s,
            registry: &registry,
            login: logins.login(account).await,
            poll: Duration::from_millis(args.poll_interval_ms),
        };
        let record = run_preflight(&env, &request).await;
        all_passed &= record.passed;
        let sharing = registry
            .record_account(&[CloudAccountRecord::Preflight(record.clone())])
            .await
            .map_err(|e| ctx.fail_registry(&e))?;
        warn_unshared(&sharing);
        answers.push((record, sharing));
    }
    if ctx.json {
        let accounts: Vec<serde_json::Value> = answers
            .iter()
            .map(|(r, sharing)| {
                let mut v = json!({
                    "account": r.account,
                    "passed": r.passed,
                    "checked_at_ms": r.checked_at_ms,
                    "checks": r.checks,
                    "registry": sharing,
                });
                if !r.passed {
                    v["failed_check"] = json!(r.failed_check);
                }
                v
            })
            .collect();
        ctx.print_json(&json!({"accounts": accounts}))?;
    } else {
        for (r, _) in &answers {
            ctx.print_line(format!(
                "{}\t{}",
                r.account,
                if r.passed {
                    "passed".to_owned()
                } else {
                    format!("failed: {}", r.failed_check)
                }
            ))?;
            for check in &r.checks {
                ctx.print_line(format!(
                    "  {}\t{}\t{}",
                    check.name,
                    check.status.as_str(),
                    check.detail
                ))?;
            }
        }
    }
    if all_passed {
        Ok(())
    } else {
        let mut failed = CloudCommandFailed::new(
            "preflight_failed",
            "at least one account failed a preflight check",
            ctx.json,
        );
        failed.answered = true;
        Err(failed)
    }
}

// ---------------------------------------------------------------------------
// ah cloud launch

/// What the launcher knows of one account for the gate and the policy.
async fn account_input(
    s: &Settings,
    registry: &Registry,
    account: &str,
) -> CmdResultInner<AccountInput> {
    if let Some(reason) = registry.refresh_account(account).await.map_err(|e| e.to_string())? {
        tracing::warn!(%reason, account, "cloud launch: the hub's account records were not read");
    }
    let preflights = registry.preflights(account).await.map_err(|e| e.to_string())?;
    // The task's repositories are settled at the launch, which adds any the
    // preflight did not check (`ensure_preflight`).
    let fresh = launch_gate(&preflights, &[], now_ms(), s.preflight_max_age_ms).is_ok();
    let reading = account_reading(s, registry, account).await;
    let grant_expires_at_ms = match s.limits_account_of(account) {
        Some(id) => banked_expiry(registry, id, now_ms()).await,
        None => None,
    };
    let running_sessions = running_sessions(registry, account).await?;
    let waiting_observed = registry
        .list_local(&CloudSessionFilter {
            account: Some(account.to_owned()),
            batch_id: None,
            state: Some(CloudSessionState::WaitingLimit),
            service: Some(ah_domain_types::cloud_session::DEFAULT_CLOUD_SERVICE.to_owned()),
        })
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(|r| r.observed_at_ms)
        .max();
    Ok(AccountInput {
        account: account.to_owned(),
        preflight_fresh_pass: fresh,
        waiting_limit: waiting_on_limit(reading.as_ref(), waiting_observed, now_ms()),
        reading,
        floor: s.floor_of(account),
        grant_expires_at_ms,
        running_sessions,
        max_running: s.max_running_of(account),
    })
}

/// When the account's soonest banked reset expires: the account-limits
/// banked-expiry row (CLD-M10), when it counts a reset and its expiry is
/// ahead of `now_ms`.
pub(super) async fn banked_expiry(
    registry: &Registry,
    limits_account: &str,
    now_ms: i64,
) -> Option<i64> {
    use ah_account_limits::{RESET_CREDITS_EXPIRY_SCOPE, WindowKind};
    let rows = ah_local_db::AccountLimitStore::for_database(registry.database())
        .latest_windows(registry.org_id(), Some(limits_account))
        .await
        .ok()?;
    rows.iter()
        .map(|r| &r.values)
        .find(|v| v.window_kind == WindowKind::Credits && v.scope == RESET_CREDITS_EXPIRY_SCOPE)
        .filter(|v| v.limit_value.is_some_and(|count| count >= 1.0))
        .and_then(|v| v.reset_at_ms)
        .filter(|expires| *expires > now_ms)
}

/// The account's sessions that run now, as this device's registry holds
/// them: `running`, `waiting-approval` and `waiting-github` (a session that
/// waits on a limit, is idle or stopped takes no capacity).
pub(super) async fn running_sessions(registry: &Registry, account: &str) -> CmdResultInner<u32> {
    let mut count = 0u32;
    for state in [
        CloudSessionState::Running,
        CloudSessionState::WaitingApproval,
        CloudSessionState::WaitingGithub,
    ] {
        let sessions = registry
            .list_local(&CloudSessionFilter {
                account: Some(account.to_owned()),
                batch_id: None,
                state: Some(state),
                service: Some(ah_domain_types::cloud_session::DEFAULT_CLOUD_SERVICE.to_owned()),
            })
            .await
            .map_err(|e| e.to_string())?;
        count = count.saturating_add(u32::try_from(sessions.len()).unwrap_or(u32::MAX));
    }
    Ok(count)
}

type CmdResultInner<T> = Result<T, String>;

/// A probe session for `login`'s account, followed until a reading arrives.
async fn probe(
    ctx: &Ctx,
    s: &Settings,
    registry: &Registry,
    login: &AccountLogin,
    poll: Duration,
) -> Result<(), String> {
    let repos = vec![s.canary_repository.clone()?];
    let launched = launch_one(
        s,
        registry,
        LaunchRequest {
            login,
            repos: &repos,
            prompt: PROBE_PROMPT.to_owned(),
            batch_id: format!("probe-{}-{}", login.account, now_ms()),
            task_key: "probe".to_owned(),
            issue: None,
            revision: None,
            wait: true,
        },
    )
    .await
    .map_err(|f| format!("{}: {}", f.code, f.message))?;
    let client = client_of(ctx, login).map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + s.canary_timeout;
    let follow_probe = Follow {
        client: &client,
        account: &login.account,
        session_id: &launched.session_id,
        poll,
        deadline,
        until_reading: true,
    };
    match follow(s, registry, follow_probe).await {
        (Some(_), _, _) => Ok(()),
        (None, _, _) => Err(format!(
            "the probe session {} gave no usage reading in time",
            launched.session_id
        )),
    }
}

/// The launch gate for `login`'s account over `repos` (spec § "A repository
/// on its first launch"): the account's newest preflight must have passed
/// and be fresh. A repository it did not check is checked now with the
/// `repo-access` check, and the preflight is recorded again with it, one
/// millisecond newer so this copy wins the registry's merge; a repository
/// that fails refuses the launch as `repo_access_failed`. It prints
/// nothing (the ACP adapter's stdout is the protocol); the caller reports
/// the failure.
async fn ensure_preflight(
    ctx: &Ctx,
    s: &Settings,
    registry: &Registry,
    login: &AccountLogin,
    repos: &[String],
) -> Result<(), LaunchFailure> {
    let registry_error = |e: RegistryError| {
        LaunchFailure::failed("registry", format!("the cloud-session registry: {e}"))
    };
    let account = &login.account;
    let preflights = registry.preflights(account).await.map_err(registry_error)?;
    let refusal = match launch_gate(&preflights, repos, now_ms(), s.preflight_max_age_ms) {
        Ok(_) => return Ok(()),
        Err(refusal) if refusal.code == "repo_not_preflighted" => refusal,
        Err(refusal) => return Err(LaunchFailure::refused(refusal.code, refusal.message)),
    };
    let newest = launch_gate(&preflights, &[], now_ms(), s.preflight_max_age_ms)
        .map_err(|r| LaunchFailure::refused(r.code, r.message))?
        .clone();
    let missing: Vec<String> = {
        let mut m: Vec<String> = repos
            .iter()
            .map(|r| ah_claude_cloud::repo_url::repo_identity(r))
            .filter(|identity| !newest.repos.contains(identity))
            .collect();
        m.sort();
        m.dedup();
        m
    };
    let failed = |why: String| {
        LaunchFailure::refused(
            "repo_access_failed",
            format!("{} ({})", why, refusal.message),
        )
    };
    let org = login
        .organization_uuid
        .as_deref()
        .ok_or_else(|| failed("the account's .claude.json names no organizationUuid".to_owned()))?;
    let client = client_of(ctx, login).map_err(|e| failed(e.to_string()))?;
    let token_synced = matches!(
        client.github_connection(org).await,
        Ok(connection) if connection.is_authenticated
    );
    let detail =
        ah_claude_cloud::preflight::check_repo_access(&client, org, &missing, token_synced)
            .await
            .map_err(failed)?;
    let mut extended = newest;
    extended.host = fit_text(&s.host, MAX_FACT_CHARS);
    extended.checked_at_ms += 1;
    extended.repos.extend(missing.iter().cloned());
    extended.repos.sort();
    extended.repos.dedup();
    if let Some(check) = extended.checks.iter_mut().find(|c| c.name == "repo-access") {
        check.detail = ah_claude_cloud::preflight::fit_detail(&format!(
            "{}; at launch: {detail}",
            check.detail
        ));
    }
    let sharing = registry
        .record_account(&[CloudAccountRecord::Preflight(extended)])
        .await
        .map_err(registry_error)?;
    warn_unshared(&sharing);
    Ok(())
}

fn refuse(ctx: &Ctx, code: &str, message: String) -> CloudCommandFailed {
    if ctx.json {
        let _ = ctx.print_json(&json!({"status": "refused", "refusal": code, "message": message}));
    } else {
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "Error: launch refused ({code}): {message}"
        );
    }
    let mut failed =
        CloudCommandFailed::new("launch_refused", format!("{code}: {message}"), ctx.json);
    failed.answered = true;
    failed
}

/// `ah cloud launch` (spec § `ah cloud launch`).
pub(super) async fn launch(ctx: &Ctx, args: &LaunchArgs) -> CmdResult<()> {
    let prompt = if args.prompt == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).map_err(|e| {
            usage_error(ctx, format!("the prompt could not be read from stdin: {e}"))
        })?;
        text
    } else {
        args.prompt.clone()
    };
    if prompt.trim().is_empty() {
        return Err(usage_error(ctx, "the prompt is empty"));
    }
    for (name, value) in [("--batch", &args.batch), ("--task-key", &args.task_key)] {
        if value.trim().is_empty()
            || value.chars().any(char::is_control)
            || value.chars().count() > MAX_FACT_CHARS
        {
            return Err(usage_error(
                ctx,
                format!("{name} must be one non-empty line of at most {MAX_FACT_CHARS} characters"),
            ));
        }
    }
    if args.account != "auto" && !is_account_label(&args.account) {
        return Err(usage_error(
            ctx,
            format!("{:?} is not an account label (or `auto`)", args.account),
        ));
    }
    let launcher = Launcher::open(ctx).await?;
    let poll = Duration::from_millis(args.poll_interval_ms);
    let account = match launcher.select_account(ctx, &args.account, poll, args.queue_depth).await {
        Ok(account) => account,
        Err(failure) => return Err(launch_failed(ctx, failure)),
    };
    let launched = launcher
        .launch(
            ctx,
            &account,
            LaunchSpec {
                repos: &args.repos,
                prompt,
                batch_id: args.batch.clone(),
                task_key: args.task_key.clone(),
                issue: args.issue.as_deref(),
                revision: args.revision.as_deref(),
                wait: !args.no_wait,
            },
        )
        .await;
    match launched {
        Ok(launched) => {
            if ctx.json {
                ctx.print_json(&launched)
            } else {
                ctx.print_line(format!(
                    "{}\t{}\t{}",
                    launched.session_id, launched.account, launched.url
                ))
            }
        }
        Err(failure) => Err(launch_failed(ctx, failure)),
    }
}

/// A refusal exits 13 with its code; any other failure exits with its own.
fn launch_failed(ctx: &Ctx, failure: LaunchFailure) -> CloudCommandFailed {
    if failure.refused {
        refuse(ctx, failure.code, failure.message)
    } else {
        CloudCommandFailed::new(failure.code, failure.message, ctx.json)
    }
}

// ---------------------------------------------------------------------------
// The launcher, as `ah cloud launch` and the ACP adapter use it

/// What one launch starts: the session's repositories (the first is the
/// session's, the others get patch bundles), its first message and its
/// registry facts.
pub(super) struct LaunchSpec<'a> {
    pub(super) repos: &'a [String],
    pub(super) prompt: String,
    pub(super) batch_id: String,
    pub(super) task_key: String,
    pub(super) issue: Option<&'a str>,
    pub(super) revision: Option<&'a str>,
    /// Wait for a launch slot and the spacing instead of refusing.
    pub(super) wait: bool,
}

/// This host's launcher: the settings of `[cloud.*]` and the registry
/// (spec § `ah cloud launch`). `ah cloud launch` makes one launch with it;
/// the ACP adapter (§ Design: cloud sessions as an ACP agent) keeps one for
/// its process and launches each session's first prompt through it.
pub(super) struct Launcher {
    s: Settings,
    registry: Registry,
    approval_rules: Vec<ah_config_types::cloud::CloudApprovalRule>,
}

impl Launcher {
    pub(super) async fn open(ctx: &Ctx) -> CmdResult<Self> {
        let config = super::registry::configured_cloud_section(&ctx.access.user_config_path)
            .map(Option::unwrap_or_default)
            .map_err(|e| usage_error(ctx, format!("{e:#}")))?;
        let approval_rules = config.approval.clone().map(|a| a.rules).unwrap_or_default();
        Ok(Self {
            s: Settings::from_config(ctx, config)?,
            registry: ctx.registry().await?,
            approval_rules,
        })
    }

    pub(super) fn registry(&self) -> &Registry {
        &self.registry
    }

    pub(super) fn host(&self) -> &str {
        &self.s.host
    }

    /// The account to launch on (steps 1 and 2 of `ah cloud launch`):
    /// `auto` asks the depletion policy, probing stale readings once; a named
    /// account must have a passing, fresh preflight and not wait on its
    /// limit. The task's repositories are checked by [`Self::launch`].
    pub(super) async fn select_account(
        &self,
        ctx: &Ctx,
        requested: &str,
        poll: Duration,
        queue_depth: u32,
    ) -> Result<String, LaunchFailure> {
        let (s, registry) = (&self.s, &self.registry);
        let registry_error = |e: String| {
            LaunchFailure::failed("registry", format!("the cloud-session registry: {e}"))
        };
        let account = if requested == "auto" {
            let labels: Vec<String> = s.accounts.keys().cloned().collect();
            if labels.is_empty() {
                return Err(LaunchFailure::refused(
                    "no_accounts",
                    "no [cloud.accounts.<label>] is configured",
                ));
            }
            let logins = s.logins();
            let mut probed = false;
            let mut claimed = false;
            loop {
                let mut inputs = Vec::new();
                for label in &labels {
                    inputs.push(account_input(s, registry, label).await.map_err(registry_error)?);
                }
                match choose_account(&inputs, now_ms(), &s.policy) {
                    Decision::Chosen(label) => break label,
                    Decision::NoneUsable(reasons) if !claimed => {
                        // CLD-AREQ17: work is queued and no account is
                        // usable; an account waiting on its limit may claim
                        // a banked reset. The claim gate decides (the
                        // account can launch, its limit lasts more than 4
                        // hours, a grant clears it). A claim prints nothing,
                        // so the ACP adapter's stdout stays the protocol.
                        claimed = true;
                        let mut any_reset = false;
                        for (label, why) in &reasons {
                            if *why != Excluded::WaitingLimit {
                                continue;
                            }
                            let report = super::resets::claim_for(
                                ctx,
                                s,
                                registry,
                                super::resets::ClaimOrder {
                                    account: label,
                                    trigger: ah_local_db::ResetClaimTrigger::Launcher,
                                    queued: queue_depth,
                                    dry_run: false,
                                    route: ah_claude_cloud::resets::ResetsRoute::DEFAULT,
                                },
                            )
                            .await;
                            tracing::info!(
                                account = %label,
                                outcome = %report.outcome,
                                "cloud launch: a banked-reset claim was decided"
                            );
                            any_reset |= report.reset();
                        }
                        if !any_reset {
                            let why: Vec<String> = reasons
                                .iter()
                                .map(|(a, r)| format!("{a}: {}", r.describe()))
                                .collect();
                            return Err(LaunchFailure::refused(
                                "no_usable_account",
                                why.join("; "),
                            ));
                        }
                    }
                    Decision::NoneUsable(reasons) => {
                        let why: Vec<String> =
                            reasons.iter().map(|(a, r)| format!("{a}: {}", r.describe())).collect();
                        return Err(LaunchFailure::refused(
                            "no_usable_account",
                            if why.is_empty() {
                                "no account".to_owned()
                            } else {
                                why.join("; ")
                            },
                        ));
                    }
                    Decision::Refresh(stale) if !probed => {
                        probed = true;
                        for label in &stale {
                            let login = logins.login(label).await.map_err(|e| {
                                LaunchFailure::refused("probe_failed", e.to_string())
                            })?;
                            probe(ctx, s, registry, &login, poll).await.map_err(|e| {
                                LaunchFailure::refused("probe_failed", format!("{label}: {e}"))
                            })?;
                        }
                    }
                    Decision::Refresh(stale) => {
                        return Err(LaunchFailure::refused(
                            "probe_failed",
                            format!("still no fresh reading for {}", stale.join(", ")),
                        ));
                    }
                }
            }
        } else {
            let label = requested.to_owned();
            if !is_account_label(&label) {
                return Err(LaunchFailure::refused(
                    "invalid_account",
                    format!("{label:?} is not an account label (or `auto`)"),
                ));
            }
            if let Some(reason) = registry
                .refresh_account(&label)
                .await
                .map_err(|e| registry_error(e.to_string()))?
            {
                tracing::warn!(%reason, "cloud launch: the hub's account records were not read");
            }
            let input = account_input(s, registry, &label).await.map_err(registry_error)?;
            self.gate(&label).await?;
            if input.waiting_limit {
                return Err(LaunchFailure::refused(
                    "account_waiting_limit",
                    format!("{label} is waiting on its usage limit"),
                ));
            }
            label
        };
        // The repositories are checked at launch (`ensure_preflight`): a
        // repository the preflight did not cover is checked then.
        Ok(account)
    }

    /// The account's half of the preflight gate (step 2): a passing
    /// preflight of `account`, young enough. The repositories are checked at
    /// launch.
    async fn gate(&self, account: &str) -> Result<(), LaunchFailure> {
        let preflights = self.registry.preflights(account).await.map_err(|e| {
            LaunchFailure::failed("registry", format!("the cloud-session registry: {e}"))
        })?;
        launch_gate(&preflights, &[], now_ms(), self.s.preflight_max_age_ms)
            .map(|_| ())
            .map_err(|refusal| LaunchFailure::refused(refusal.code, refusal.message))
    }

    /// Launches one session on `account` (steps 2 to 6): the account's
    /// login (materialized when it is held), the gate again over every
    /// repository (time passed since the account was chosen; a repository
    /// its preflight did not cover is checked now), the host gate, the
    /// shared clone, the pty and the record.
    pub(super) async fn launch(
        &self,
        ctx: &Ctx,
        account: &str,
        spec: LaunchSpec<'_>,
    ) -> Result<Launched, LaunchFailure> {
        let login = self
            .s
            .logins()
            .login(account)
            .await
            .map_err(|e| LaunchFailure::refused("no_login", e.to_string()))?;
        ensure_preflight(ctx, &self.s, &self.registry, &login, spec.repos).await?;
        launch_one(
            &self.s,
            &self.registry,
            LaunchRequest {
                login: &login,
                repos: spec.repos,
                prompt: spec.prompt,
                batch_id: spec.batch_id,
                task_key: spec.task_key,
                issue: spec.issue,
                revision: spec.revision,
                wait: spec.wait,
            },
        )
        .await
    }

    /// An API client with `account`'s own token (its config dir; never the
    /// ambient `CLAUDE_CODE_OAUTH_TOKEN`).
    pub(super) async fn client(&self, ctx: &Ctx, account: &str) -> Result<CloudClient, CloudError> {
        let login = self.s.logins().login(account).await.map_err(|e| CloudError::LoginMissing {
            detail: e.to_string(),
        })?;
        client_of(ctx, &login)
    }

    /// The `[[cloud.approval.rules]]` of the user configuration.
    pub(super) fn approval_rules(&self) -> &[ah_config_types::cloud::CloudApprovalRule] {
        &self.approval_rules
    }
}
