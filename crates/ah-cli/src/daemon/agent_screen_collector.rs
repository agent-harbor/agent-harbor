// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agent-screen collector (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 3, active: the agents' own usage screens"; milestone
//! AL19 of `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A rank-3 fallback: it reads an account's limits from the agent's own
//! usage screen, Claude Code `/usage`, Codex `/status` (through the app
//! server's `account/rateLimits/read`) and Gemini CLI's quota rows, by
//! starting the agent headless on the account's stored credential. The
//! daemon runtime injects it into the refresh scheduler beside the provider
//! API collectors ([`crate::daemon::account_limits_scheduler`]); it runs only
//! when `credentials.account-limits.agent-screen-enabled` is true and
//! `agent_screen` is in `collectors`, unattended or on a manual refresh.
//!
//! **One run.**
//!
//! 1. *Never on an expiring credential.* An access token that has expired or
//!    expires within 10 minutes answers
//!    `CredentialExpiredAwaitingAgentRefresh` without starting anything, so
//!    the agent has no reason to refresh it.
//! 2. *A throwaway home.* The account's stored credential is projected into
//!    an Agent Harbor-owned temporary home (owner-only), in the agent's own
//!    file layout, **without its refresh token**, and the agent runs in an
//!    empty temporary working directory with `HOME` and the agent's
//!    configuration directory pointing there. Nothing of the operator's own
//!    agent home is read or written, and the whole directory is removed when
//!    the run ends, however it ends (the process group is killed first); a
//!    directory a killed daemon left behind is removed by a later run. Since the agent holds no refresh token and its token
//!    endpoint is off the allow-list, a rotation cannot happen, and there is
//!    nothing to write back (a deviation from the spec's write-back, which
//!    assumed the refresh token was projected).
//! 3. *Collection mode.* The agent runs behind the capture proxy in
//!    collection mode ([`crate::agent_launchers::CollectionCapturePlan`]):
//!    only its allow-list of non-inference requests reaches the provider,
//!    every other request is refused locally and counted, and the counts
//!    become the collector's `refused_requests`.
//! 4. *The route.* The surface's routes are tried in the drivers table's
//!    order ([`ScreenSurface::routes`]); a later route runs only when an
//!    earlier one is unavailable (the agent printed nothing, or the app
//!    server does not know the method). A structured route reads the agent's
//!    printed answer; a screen route runs the agent in a pseudo-terminal of
//!    120×40 with a `vt100` emulator, waits for the screen to settle, types
//!    the screen's command and Enter, reads the screen, and types the keys
//!    that close it. A sign-in screen, before or after the command, ends the
//!    run as `SignedOut` with no further key; any screen no variant knows ends
//!    it as `Drift` with no further key.
//! 5. *Bounded.* The whole run is bounded at 60 seconds, after which the
//!    process group is killed and the outcome is `Transport { code:
//!    "timeout" }`. At most one run is in flight on the device (one pseudo
//!    host for the scheduler's per-host cap, and a lock here), and an account
//!    is not collected again within 15 minutes ([`AccountLimitCollector::min_spacing`]).
//! 6. *Not a session.* No `.ahr` recording, no session row, no chat history:
//!    the agent is started directly, not through `ah agent start`, and the
//!    screen buffer never leaves this module and the pure parsers of
//!    `ah_account_limits::screens`; only the parsed window fields are kept.
//!
//! **Setup tokens.** A Claude account that holds only a `claude setup-token`
//! credential is not supported (spec, Open Question 7): Claude Code's
//! `/usage` reads its utilization through the same scope gate as the usage
//! API (`user:profile`), so a run would show no plan usage. The collector
//! says so by not supporting the account; it never starts the agent for it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_account_limits::screens::{
    ScreenClock, ScreenInput, ScreenRead, ScreenRoute, ScreenState, ScreenSurface, read_screen,
};
use ah_account_limits::variants::VariantError;
use ah_account_limits::{
    AccountLimitCollector, AccountRef, CollectContext, CollectError, CollectedLimits, CollectorId,
    CollectorRank, CredentialKindFact, RefusedRequest,
};
use ah_credentials::CredentialsConfig;
use ah_domain_types::AgentSoftware;
use async_trait::async_trait;
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::agent_launchers::CollectionCapturePlan;

/// The collector's id (`account_limit_collector_state.collector`).
pub const AGENT_SCREEN_COLLECTOR: CollectorId = CollectorId("agent_screen");

/// The bound of one run (spec: 60 s, then the process group is killed).
pub const RUN_BOUND: Duration = Duration::from_secs(60);

/// The least time between two runs for one account (spec: 15 minutes).
pub const ACCOUNT_SPACING: Duration = Duration::from_secs(15 * 60);

/// An access token expiring within this margin starts no run (spec: 10
/// minutes).
pub const EXPIRY_MARGIN_MS: i64 = 10 * 60 * 1000;

/// The pseudo-terminal's size (spec: 120×40).
pub const PTY_COLUMNS: u16 = 120;
/// The pseudo-terminal's size (spec: 120×40).
pub const PTY_ROWS: u16 = 40;

/// The pseudo host every run counts against in the scheduler's per-host cap,
/// so that at most one runs per device at a time.
const PSEUDO_HOST: &str = "agent-screen.local";

/// The scope Claude Code's usage endpoint requires (`fetchUtilization`'s
/// gate in the Claude Code 2.1.300 bundle; AL12 Status, "Scopes").
const CLAUDE_USAGE_SCOPE: &str = "user:profile";

/// Where a run's agent binaries and capture wrapper come from.
pub trait AgentScreenLaunches: Send + Sync {
    /// The agent's executable, when installed.
    fn binary(&self, agent: AgentSoftware) -> Option<PathBuf>;
    /// The capture wrapper's plan for `agent`, when the host can provide one.
    fn capture_plan(&self, agent: AgentSoftware) -> Option<CollectionCapturePlan>;
}

/// The daemon's launches: the agent binary from its override variable
/// (`AH_CLAUDE_BINARY`, `AH_CODEX_BINARY`, `AH_GEMINI_BINARY`) or `PATH`,
/// and the transparent-capture launch's plan for the agent.
#[derive(Debug, Clone, Copy, Default)]
pub struct DaemonLaunches;

impl AgentScreenLaunches for DaemonLaunches {
    fn binary(&self, agent: AgentSoftware) -> Option<PathBuf> {
        let (name, variable) = match agent {
            AgentSoftware::Claude => ("claude", "AH_CLAUDE_BINARY"),
            AgentSoftware::Codex => ("codex", "AH_CODEX_BINARY"),
            AgentSoftware::Gemini => ("gemini", "AH_GEMINI_BINARY"),
            _ => return None,
        };
        if let Some(path) = std::env::var_os(variable).map(PathBuf::from) {
            return path.is_file().then_some(path);
        }
        which::which(name).ok()
    }

    fn capture_plan(&self, agent: AgentSoftware) -> Option<CollectionCapturePlan> {
        CollectionCapturePlan::for_agent(agent)
    }
}

/// Fixed launches (tests): the given binaries and plan.
#[derive(Debug, Clone, Default)]
pub struct FixedLaunches {
    /// The executable per agent.
    pub binaries: HashMap<AgentSoftware, PathBuf>,
    /// The capture plan per agent.
    pub plans: HashMap<AgentSoftware, CollectionCapturePlan>,
}

impl AgentScreenLaunches for FixedLaunches {
    fn binary(&self, agent: AgentSoftware) -> Option<PathBuf> {
        self.binaries.get(&agent).cloned()
    }

    fn capture_plan(&self, agent: AgentSoftware) -> Option<CollectionCapturePlan> {
        self.plans.get(&agent).cloned()
    }
}

/// The waits of a screen route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenWaits {
    /// How long the agent's first screen must stay unchanged before the
    /// command is typed.
    pub startup_settle: Duration,
    /// How long a screen no variant reads must stay unchanged before it is
    /// taken as an unknown variant.
    pub screen_settle: Duration,
    /// How often the screen is looked at.
    pub poll: Duration,
}

impl Default for ScreenWaits {
    fn default() -> Self {
        Self {
            startup_settle: Duration::from_millis(1500),
            screen_settle: Duration::from_secs(3),
            poll: Duration::from_millis(100),
        }
    }
}

/// The agent-screen collector (module docs).
pub struct AgentScreenCollector {
    credentials: CredentialsConfig,
    launches: Arc<dyn AgentScreenLaunches>,
    scratch_root: Option<PathBuf>,
    run_bound: Duration,
    waits: ScreenWaits,
    run_lock: tokio::sync::Mutex<()>,
    refused: Mutex<HashMap<String, Vec<RefusedRequest>>>,
}

impl std::fmt::Debug for AgentScreenCollector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentScreenCollector")
            .field("scratch_root", &self.scratch_root)
            .field("run_bound", &self.run_bound)
            .finish_non_exhaustive()
    }
}

impl AgentScreenCollector {
    /// The daemon's collector over the registry `credentials` names.
    pub fn for_daemon(credentials: CredentialsConfig) -> Self {
        Self::new(credentials, Arc::new(DaemonLaunches))
    }

    /// A collector with `launches`.
    pub fn new(credentials: CredentialsConfig, launches: Arc<dyn AgentScreenLaunches>) -> Self {
        Self {
            credentials,
            launches,
            scratch_root: None,
            run_bound: RUN_BOUND,
            waits: ScreenWaits::default(),
            run_lock: tokio::sync::Mutex::new(()),
            refused: Mutex::new(HashMap::new()),
        }
    }

    /// Create each run's throwaway directory under `root` instead of the
    /// system temporary directory (tests look at what is left there).
    pub fn with_scratch_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.scratch_root = Some(root.into());
        self
    }

    /// Bound a run at `bound` instead of [`RUN_BOUND`] (tests, to keep the
    /// hung-agent case short).
    pub fn with_run_bound(mut self, bound: Duration) -> Self {
        self.run_bound = bound;
        self
    }

    /// Use `waits` for the screen routes.
    pub fn with_screen_waits(mut self, waits: ScreenWaits) -> Self {
        self.waits = waits;
        self
    }

    fn scratch_dir(&self) -> std::io::Result<tempfile::TempDir> {
        let builder = {
            let mut builder = tempfile::Builder::new();
            builder.prefix(SCRATCH_PREFIX);
            builder
        };
        let root = match &self.scratch_root {
            Some(root) => {
                std::fs::create_dir_all(root)?;
                root.clone()
            }
            None => std::env::temp_dir(),
        };
        sweep_stale_scratch(&root, std::time::SystemTime::now());
        builder.tempdir_in(&root)
    }

    async fn run(
        &self,
        account: &AccountRef,
        surface: ScreenSurface,
    ) -> Result<(ScreenRead, Vec<RefusedRequest>), (CollectError, Vec<RefusedRequest>)> {
        let agent = account.agent;
        let none = Vec::new;
        let binary = self.launches.binary(agent).ok_or((CollectError::Unsupported, none()))?;
        let plan = self
            .launches
            .capture_plan(agent)
            .ok_or((CollectError::transport("capture_unavailable"), none()))?;
        let scratch = self
            .scratch_dir()
            .map_err(|_| (CollectError::transport("scratch_unavailable"), none()))?;
        let dirs = RunDirs::create(scratch.path())
            .map_err(|_| (CollectError::transport("scratch_unavailable"), none()))?;
        project_credential(&self.credentials, account, &dirs.home)
            .await
            .map_err(|error| {
                debug!(%error, "account limits: agent screen projection failed");
                (error, none())
            })?;

        let deadline = Instant::now() + self.run_bound;
        let mut outcome = Err(CollectError::transport("route_unavailable"));
        for route in surface.routes() {
            let launch = Launch {
                plan: &plan,
                agent,
                binary: &binary,
                dirs: &dirs,
                deadline,
            };
            match run_route(*route, &launch, self.waits).await {
                RouteOutcome::Read(read) => {
                    outcome = Ok(read);
                    break;
                }
                RouteOutcome::Failed(error) => {
                    outcome = Err(error);
                    break;
                }
                RouteOutcome::Unavailable => {
                    debug!(?route, "account limits: agent screen route unavailable");
                }
            }
        }
        let refused = llm_api_proxy::collection_mode::read_report(
            &dirs.capture.join(llm_api_proxy::collection_mode::COLLECTION_REFUSED_FILE),
        )
        .unwrap_or_default();
        // `scratch` is removed here, with the projected credential in it.
        drop(scratch);
        match outcome {
            Ok(read) => Ok((read, refused)),
            Err(error) => Err((error, refused)),
        }
    }
}

#[async_trait]
impl AccountLimitCollector for AgentScreenCollector {
    fn id(&self) -> CollectorId {
        AGENT_SCREEN_COLLECTOR
    }

    fn rank(&self) -> CollectorRank {
        CollectorRank::AgentScreen
    }

    fn supports(&self, account: &AccountRef) -> bool {
        let Some(surface) = ScreenSurface::for_agent(account.agent) else {
            return false;
        };
        account.limit_provider == surface.limit_provider()
            // A header-less reference (a browser-profile account with no
            // presentable stored credential, milestone AL13) has nothing to
            // project into the agent's home.
            && !account.headers.is_empty()
            // A Claude setup token (Open Question 7), or a login known to lack
            // the usage scope: `/usage` shows no plan usage (module docs).
            && !(account.agent == AgentSoftware::Claude
                && (account.credential_kind == Some(CredentialKindFact::LongLivedIssuedToken)
                    || account.lacks_oauth_scope(CLAUDE_USAGE_SCOPE)))
            && self.launches.binary(account.agent).is_some()
            // Collection mode refuses to run an agent whose TCP egress it
            // cannot confine to its listener (`llm_api_proxy::collection_mode`,
            // "Egress confinement"); on such a host this collector serves no
            // account rather than failing every run.
            && llm_api_proxy::collection_mode::egress_confinement_available()
    }

    fn host(&self, _account: &AccountRef) -> String {
        PSEUDO_HOST.to_string()
    }

    fn min_spacing(&self) -> Option<Duration> {
        Some(ACCOUNT_SPACING)
    }

    /// The agent's own version (`<agent> --version`), for the
    /// `client.component_version` of an `agent_output` breakage report
    /// (milestone AL22). Asked only when such a report is built; a version
    /// the probe cannot read is none, never a guess.
    async fn component_version(&self, account: &AccountRef) -> Option<String> {
        let binary = self.launches.binary(account.agent)?;
        ah_agents::installed_version::version_of(&binary, VERSION_PROBE_TIMEOUT)
            .await
            .ok()
    }

    fn take_refused_requests(&self, account: &AccountRef) -> Option<Vec<RefusedRequest>> {
        self.refused
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&account.account_id)
    }

    async fn collect(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        if account.access_expires_at_ms.is_some_and(|expires_at_ms| {
            expires_at_ms <= ctx.now_ms.saturating_add(EXPIRY_MARGIN_MS)
        }) {
            return Err(CollectError::CredentialExpiredAwaitingAgentRefresh);
        }
        let surface = ScreenSurface::for_agent(account.agent).ok_or(CollectError::Unsupported)?;
        if !self.supports(account) {
            return Err(CollectError::Unsupported);
        }
        let _one_at_a_time = self.run_lock.lock().await;
        let (result, refused) = match self.run(account, surface).await {
            Ok((read, refused)) => (Ok(read), refused),
            Err((error, refused)) => (Err(error), refused),
        };
        if !refused.is_empty() {
            info!(
                account_id = %account.account_id,
                refused = refused.iter().map(|entry| entry.count).sum::<u64>(),
                "account limits: collection mode refused requests of the agent"
            );
        }
        self.refused
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(account.account_id.clone(), refused);
        let read = result?;
        match read.state {
            ScreenState::Reading { windows, .. } => {
                let observed = account.observed_account();
                Ok(CollectedLimits {
                    windows: windows
                        .into_iter()
                        .map(|window| {
                            window.into_observation(
                                &observed,
                                &ctx.device_id,
                                ctx.now_ms,
                                read.route,
                            )
                        })
                        .collect(),
                    facts: None,
                    retry_after: None,
                    variant: Some(read.variant),
                    member_drifts: Vec::new(),
                })
            }
            ScreenState::SignedOut => Err(CollectError::SignedOut),
            ScreenState::NoPlanUsage => Err(CollectError::Unsupported),
            ScreenState::NoReading => Err(CollectError::transport("no_reading")),
        }
    }
}

// ---------------------------------------------------------------------------
// The throwaway home and the projected credential
// ---------------------------------------------------------------------------

/// A run's directories under its throwaway root.
struct RunDirs {
    home: PathBuf,
    work: PathBuf,
    capture: PathBuf,
}

impl RunDirs {
    fn create(root: &Path) -> std::io::Result<Self> {
        let dirs = Self {
            home: root.join("home"),
            work: root.join("work"),
            capture: root.join("capture"),
        };
        for dir in [&dirs.home, &dirs.work, &dirs.capture] {
            create_private_dir(dir)?;
        }
        Ok(dirs)
    }
}

/// The name prefix of a run's throwaway directory.
const SCRATCH_PREFIX: &str = "ah-agent-screen-";

/// How old a throwaway directory must be before a later run removes it as
/// left behind. A run is bounded at [`RUN_BOUND`], so a directory this old
/// belongs to no live run of any daemon on the host.
const SCRATCH_STALE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Remove the throwaway directories under `root` that a run could not
/// remove itself: the daemon was killed (`SIGKILL`, a power loss) while an
/// agent ran, so the directory, with the projected access token in it, was
/// never dropped. Only this user's directories with the run prefix, older
/// than [`SCRATCH_STALE_AFTER`], are touched; a failure is logged and
/// ignored, since the run itself does not depend on it.
fn sweep_stale_scratch(root: &Path, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(SCRATCH_PREFIX) {
            continue;
        }
        // `symlink_metadata`: a link is never followed out of the root.
        let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            // SAFETY: `getuid` takes no arguments and cannot fail.
            if metadata.uid() != unsafe { libc::getuid() } {
                continue;
            }
        }
        let stale = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= SCRATCH_STALE_AFTER);
        if stale {
            match std::fs::remove_dir_all(entry.path()) {
                Ok(()) => info!("account limits: removed a stale agent-screen directory"),
                Err(error) => {
                    warn!(%error, "account limits: a stale agent-screen directory was not removed");
                }
            }
        }
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private_json(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    use std::io::Write as _;
    options.open(path)?.write_all(&bytes)
}

/// Project `account`'s stored credential into `home`, in the agent's own
/// layout and without its refresh token (module docs, step 2).
async fn project_credential(
    config: &CredentialsConfig,
    account: &AccountRef,
    home: &Path,
) -> Result<(), CollectError> {
    let unreadable = CollectError::transport("credential_unreadable");
    let registry = ah_credentials::storage::load_registry(config)
        .await
        .map_err(|_| unreadable.clone())?;
    let stored = registry
        .find_account_by_name_and_agent(&account.account_name, &account.agent)
        .ok_or(CollectError::Unsupported)?;
    if stored.encrypted {
        // The daemon holds no passphrase; the scheduler does not hand such an
        // account to a collector, and neither does this.
        return Err(CollectError::Unsupported);
    }
    let path =
        ah_credentials::storage::credential_file_path(config, &stored.name, &stored.agent, false)
            .map_err(|_| unreadable.clone())?;
    let bytes =
        zeroize::Zeroizing::new(tokio::fs::read(&path).await.map_err(|_| unreadable.clone())?);
    let payload: Value = serde_json::from_slice(&bytes).map_err(|_| unreadable.clone())?;
    let files = projected_files(account.agent, &payload).ok_or(CollectError::Unsupported)?;
    for (relative, value) in files {
        write_private_json(&home.join(relative), &value).map_err(|_| unreadable.clone())?;
    }
    Ok(())
}

/// The files of `agent`'s home that carry `payload`, each without its
/// refresh token; `None` for a payload this collector cannot project (a
/// Claude setup token, an API key).
fn projected_files(agent: AgentSoftware, payload: &Value) -> Option<Vec<(PathBuf, Value)>> {
    match agent {
        AgentSoftware::Claude => {
            let mut oauth = payload.get("claudeAiOauth")?.as_object()?.clone();
            oauth.get("accessToken")?.as_str()?;
            oauth.remove("refreshToken");
            Some(vec![(
                PathBuf::from(".claude/.credentials.json"),
                serde_json::json!({ "claudeAiOauth": oauth }),
            )])
        }
        AgentSoftware::Codex => {
            let mut auth = payload.as_object()?.clone();
            let tokens = auth.get_mut("tokens")?.as_object_mut()?;
            tokens.get("access_token")?.as_str()?;
            // Codex's `TokenData` requires the member; an empty one cannot
            // refresh anything.
            tokens.insert("refresh_token".into(), Value::String(String::new()));
            Some(vec![(
                PathBuf::from(".codex/auth.json"),
                Value::Object(auth),
            )])
        }
        AgentSoftware::Gemini => {
            let (oauth, extra) = match payload.get("oauth_creds.json") {
                Some(oauth) => (oauth.as_object()?.clone(), payload.as_object()),
                None => (payload.as_object()?.clone(), None),
            };
            oauth.get("access_token")?.as_str()?;
            let mut oauth = oauth;
            oauth.remove("refresh_token");
            let mut files = vec![(
                PathBuf::from(".gemini/oauth_creds.json"),
                Value::Object(oauth),
            )];
            let settings = extra
                .and_then(|extra| extra.get("settings.json"))
                .cloned()
                .unwrap_or_else(|| {
                    serde_json::json!({"security": {"auth": {"selectedType": "oauth-personal"}}})
                });
            files.push((PathBuf::from(".gemini/settings.json"), settings));
            if let Some(accounts) = extra.and_then(|extra| extra.get("google_accounts.json")) {
                files.push((
                    PathBuf::from(".gemini/google_accounts.json"),
                    accounts.clone(),
                ));
            }
            Some(files)
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Running a route
// ---------------------------------------------------------------------------

struct Launch<'a> {
    plan: &'a CollectionCapturePlan,
    agent: AgentSoftware,
    binary: &'a Path,
    dirs: &'a RunDirs,
    deadline: Instant,
}

impl Launch<'_> {
    /// The proxy's arguments for running the agent with `args`.
    fn wrapper_args(&self, args: &[String]) -> Vec<String> {
        self.plan.wrapper_args(self.agent, &self.dirs.capture, self.binary, args)
    }

    /// The whole environment of the run: nothing of the daemon's but `PATH`
    /// and the user's name; the throwaway home; UTC; and the agent's own
    /// configuration directory there.
    fn environment(&self) -> Vec<(String, String)> {
        let home = self.dirs.home.to_string_lossy().to_string();
        let mut env = vec![
            ("HOME".to_string(), home.clone()),
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("LANG".to_string(), "C.UTF-8".to_string()),
            ("LC_ALL".to_string(), "C.UTF-8".to_string()),
            ("TZ".to_string(), "UTC".to_string()),
            // The proxy logs nothing onto the agent's terminal; its refusals
            // go to the report file.
            ("RUST_LOG".to_string(), "off".to_string()),
        ];
        for name in ["PATH", "USER", "LOGNAME"] {
            if let Ok(value) = std::env::var(name) {
                env.push((name.to_string(), value));
            }
        }
        match self.agent {
            AgentSoftware::Claude => {
                env.push(("CLAUDE_CONFIG_DIR".into(), format!("{home}/.claude")));
                env.push(("DISABLE_AUTOUPDATER".into(), "1".into()));
                env.push((
                    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
                    "1".into(),
                ));
            }
            AgentSoftware::Codex => env.push(("CODEX_HOME".into(), format!("{home}/.codex"))),
            _ => {}
        }
        env
    }

    fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

enum RouteOutcome {
    Read(ScreenRead),
    Failed(CollectError),
    Unavailable,
}

/// How long the agent's `--version` may take when a breakage report asks
/// for it (milestone AL22).
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

const TIMEOUT: CollectError = CollectError::Transport {
    code: "timeout",
    status: None,
};

async fn run_route(route: ScreenRoute, launch: &Launch<'_>, waits: ScreenWaits) -> RouteOutcome {
    match route {
        ScreenRoute::ClaudePrintUsage => print_route(route, launch, &["-p", "/usage"]).await,
        ScreenRoute::CodexAppServer => app_server_route(route, launch).await,
        ScreenRoute::ClaudeUsageScreen => {
            screen_route(route, launch, waits, "/usage", "\x1b").await
        }
        ScreenRoute::CodexStatusScreen => screen_route(route, launch, waits, "/status", "").await,
        ScreenRoute::GeminiModelScreen => {
            screen_route(route, launch, waits, "/model", "\x1b").await
        }
    }
}

/// A read of `text` captured now, through `route`'s variants, as a route's
/// outcome: a variant error is `Drift` on the route's surface (logged with
/// its class and variant, never the text).
fn judge(route: ScreenRoute, text: &str) -> Result<ScreenRead, VariantError> {
    read_screen(
        route,
        &ScreenInput::new(text, ScreenClock::utc(wall_clock_ms())),
    )
}

fn drift(route: ScreenRoute, error: &VariantError) -> CollectError {
    info!(
        surface = route.surface().id(),
        variant = error.variant(),
        error_class = error.error_class(),
        "account limits: the agent's usage screen is not a known variant"
    );
    CollectError::drift(
        route.surface().id(),
        ah_account_limits::screens::drift_detail(error),
    )
}

fn wall_clock_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Kill a process group (the proxy and the agent under it).
fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()).filter(|pid| *pid > 1) {
        // SAFETY: `killpg` takes plain integers and has no memory effects;
        // the group is the one this run created for its child.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Kills the run's process group when dropped: on every way out of a route,
/// the collector's own future cancelled (a daemon shutdown, a dropped
/// refresh) and a panic included, so neither the proxy nor the agent under it
/// outlives the run with its projected credential. The explicit kills on the
/// ordinary paths stay; a second `killpg` of a reaped group is harmless.
struct GroupKill(Option<u32>);

impl Drop for GroupKill {
    fn drop(&mut self) {
        kill_group(self.0);
    }
}

fn pipe_command(launch: &Launch<'_>, args: &[String]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(&launch.plan.proxy);
    command
        .args(launch.wrapper_args(args))
        .env_clear()
        .envs(launch.environment())
        .current_dir(&launch.dirs.work)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command
}

/// A structured route that prints its answer and exits (`claude -p /usage`).
async fn print_route(route: ScreenRoute, launch: &Launch<'_>, args: &[&str]) -> RouteOutcome {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut command = pipe_command(launch, &args);
    command.stdin(std::process::Stdio::null());
    let child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return RouteOutcome::Failed(CollectError::transport("spawn")),
    };
    let pid = child.id();
    let _group = GroupKill(pid);
    let output = match tokio::time::timeout(launch.remaining(), child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => return RouteOutcome::Failed(CollectError::transport("spawn")),
        Err(_) => {
            kill_group(pid);
            return RouteOutcome::Failed(TIMEOUT);
        }
    };
    kill_group(pid);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        return RouteOutcome::Unavailable;
    }
    // A sign-in answer may come on either stream; the answer itself on
    // standard output.
    let text = if stdout.trim().is_empty() {
        stderr.into_owned()
    } else {
        stdout.into_owned()
    };
    match judge(route, &text) {
        Ok(read) => RouteOutcome::Read(read),
        Err(error) => RouteOutcome::Failed(drift(route, &error)),
    }
}

/// The Codex app server's `account/rateLimits/read` over JSON-RPC on stdio
/// (newline-delimited messages without the `jsonrpc` member, as the app
/// server speaks them; `crates/ah-agents/src/agent_fork/jsonrpc.rs`). Only
/// `initialize`, `initialized` and the read are sent: never a thread or a
/// turn.
async fn app_server_route(route: ScreenRoute, launch: &Launch<'_>) -> RouteOutcome {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    let mut command = pipe_command(launch, &["app-server".to_string()]);
    command.stdin(std::process::Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return RouteOutcome::Failed(CollectError::transport("spawn")),
    };
    let pid = child.id();
    let _group = GroupKill(pid);
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        kill_group(pid);
        return RouteOutcome::Failed(CollectError::transport("spawn"));
    };
    let exchange = async {
        let mut lines = BufReader::new(stdout).lines();
        let send = |message: Value| format!("{message}\n");
        let initialize = serde_json::json!({"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": "agent-harbor-account-limits", "version": env!("CARGO_PKG_VERSION")},
            "capabilities": {}
        }});
        stdin.write_all(send(initialize).as_bytes()).await.ok()?;
        let answer = read_response(&mut lines, 1).await?;
        if answer.get("error").is_some() {
            return Some(Err(()));
        }
        stdin
            .write_all(send(serde_json::json!({"method": "initialized", "params": {}})).as_bytes())
            .await
            .ok()?;
        let read = serde_json::json!({"id": 2, "method": "account/rateLimits/read",
            "params": {"excludeResetCreditDetails": true}});
        stdin.write_all(send(read).as_bytes()).await.ok()?;
        read_response(&mut lines, 2).await.map(Ok)
    };
    let result = tokio::time::timeout(launch.remaining(), exchange).await;
    kill_group(pid);
    let _ = child.kill().await;
    match result {
        Err(_) => RouteOutcome::Failed(TIMEOUT),
        // The app server never answered `initialize`: an agent version without
        // it.
        Ok(None) | Ok(Some(Err(()))) => RouteOutcome::Unavailable,
        Ok(Some(Ok(answer))) => {
            let unknown_method = answer
                .pointer("/error/code")
                .and_then(Value::as_i64)
                .is_some_and(|code| code == -32601);
            if unknown_method {
                return RouteOutcome::Unavailable;
            }
            match judge(route, &answer.to_string()) {
                Ok(read) => RouteOutcome::Read(read),
                Err(error) => RouteOutcome::Failed(drift(route, &error)),
            }
        }
    }
}

/// The JSON-RPC response with `id`, skipping notifications and requests.
async fn read_response<R>(lines: &mut tokio::io::Lines<R>, id: i64) -> Option<Value>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    while let Some(line) = lines.next_line().await.ok()? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").is_none() && message.get("id").and_then(Value::as_i64) == Some(id)
        {
            return Some(message);
        }
    }
    None
}

/// The emulator's text grid.
fn screen_text(parser: &Mutex<vt100::Parser>) -> String {
    parser.lock().unwrap_or_else(|poison| poison.into_inner()).screen().contents()
}

/// A screen route: the agent's TUI in a pseudo-terminal (module docs, step 4).
async fn screen_route(
    route: ScreenRoute,
    launch: &Launch<'_>,
    waits: ScreenWaits,
    command_text: &str,
    close_keys: &str,
) -> RouteOutcome {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let pty = match native_pty_system().openpty(PtySize {
        rows: PTY_ROWS,
        cols: PTY_COLUMNS,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pty) => pty,
        Err(_) => return RouteOutcome::Failed(CollectError::transport("pty")),
    };
    let mut builder = CommandBuilder::new(&launch.plan.proxy);
    builder.args(launch.wrapper_args(&[]));
    builder.env_clear();
    for (name, value) in launch.environment() {
        builder.env(name, value);
    }
    builder.cwd(&launch.dirs.work);
    let mut child = match pty.slave.spawn_command(builder) {
        Ok(child) => child,
        Err(_) => return RouteOutcome::Failed(CollectError::transport("spawn")),
    };
    drop(pty.slave);
    let pid = child.process_id();
    let _group = GroupKill(pid);
    let (Ok(mut reader), Ok(mut writer)) =
        (pty.master.try_clone_reader(), pty.master.take_writer())
    else {
        kill_group(pid);
        let _ = child.kill();
        return RouteOutcome::Failed(CollectError::transport("pty"));
    };
    let parser = Arc::new(Mutex::new(vt100::Parser::new(PTY_ROWS, PTY_COLUMNS, 0)));
    let changes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let reader_thread = {
        let parser = parser.clone();
        let changes = changes.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match std::io::Read::read(&mut reader, &mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        parser
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .process(&buffer[..read]);
                        changes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
        })
    };

    let deadline = launch.deadline;
    let settled = |since: &mut (u64, Instant), quiet: Duration| -> bool {
        let now_changes = changes.load(std::sync::atomic::Ordering::SeqCst);
        if now_changes != since.0 {
            *since = (now_changes, Instant::now());
            return false;
        }
        now_changes > 0 && since.1.elapsed() >= quiet
    };
    let mut type_keys = |keys: &str| -> bool {
        use std::io::Write as _;
        writer.write_all(keys.as_bytes()).and_then(|()| writer.flush()).is_ok()
    };

    let outcome = 'run: {
        // Until the first screen settles: a sign-in screen ends the run before
        // any key is typed.
        let mut since = (0u64, Instant::now());
        loop {
            if Instant::now() >= deadline {
                break 'run RouteOutcome::Failed(TIMEOUT);
            }
            if let Ok(read) = judge(route, &screen_text(&parser)) {
                if read.state == ScreenState::SignedOut {
                    break 'run RouteOutcome::Read(read);
                }
            }
            if settled(&mut since, waits.startup_settle) {
                break;
            }
            tokio::time::sleep(waits.poll).await;
        }
        // The screen's command, then Enter.
        if !type_keys(command_text) || !type_keys("\r") {
            break 'run RouteOutcome::Failed(CollectError::transport("pty"));
        }
        let at_command = changes.load(std::sync::atomic::Ordering::SeqCst);
        let mut since = (at_command, Instant::now());
        loop {
            if Instant::now() >= deadline {
                break 'run RouteOutcome::Failed(TIMEOUT);
            }
            let quiet = settled(&mut since, waits.screen_settle);
            let drew_since_command = since.0 > at_command;
            match judge(route, &screen_text(&parser)) {
                Ok(read) => {
                    let closes = matches!(
                        read.state,
                        ScreenState::Reading { .. } | ScreenState::NoReading
                    );
                    if closes && !close_keys.is_empty() && type_keys(close_keys) {
                        // Let the agent take the keys before the run ends:
                        // until the screen changes, or a second at most.
                        let typed_at = changes.load(std::sync::atomic::Ordering::SeqCst);
                        let grace = Instant::now() + Duration::from_secs(1);
                        while changes.load(std::sync::atomic::Ordering::SeqCst) == typed_at
                            && Instant::now() < grace.min(deadline)
                        {
                            tokio::time::sleep(waits.poll).await;
                        }
                    }
                    break 'run RouteOutcome::Read(read);
                }
                // An unknown or half-drawn screen: once the agent has drawn
                // something after the command and stopped changing it, it is
                // drift. An agent that draws nothing at all is hung, and the
                // bound ends the run. No key is pressed on either.
                Err(error) if quiet && drew_since_command => {
                    break 'run RouteOutcome::Failed(drift(route, &error));
                }
                Err(_) => {}
            }
            tokio::time::sleep(waits.poll).await;
        }
    };

    kill_group(pid);
    let _ = child.kill();
    let _ = child.wait();
    drop(pty.master);
    if reader_thread.join().is_err() {
        warn!("account limits: the agent screen reader panicked");
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_run_bounds_are_the_spec_s() {
        assert_eq!(RUN_BOUND, Duration::from_secs(60));
        assert_eq!(ACCOUNT_SPACING, Duration::from_secs(15 * 60));
        assert_eq!(EXPIRY_MARGIN_MS, 10 * 60 * 1000);
        assert_eq!((PTY_COLUMNS, PTY_ROWS), (120, 40));
    }

    /// The projected files never carry a refresh token.
    #[test]
    #[serial_test::parallel(env)]
    fn projections_drop_the_refresh_token() {
        let refresh = "invented-refresh-al19-marker";
        let claude = projected_files(
            AgentSoftware::Claude,
            &serde_json::json!({"claudeAiOauth": {"accessToken": "a", "refreshToken": refresh,
                "expiresAt": 1, "scopes": ["user:profile"]}}),
        )
        .expect("claude");
        let codex = projected_files(
            AgentSoftware::Codex,
            &serde_json::json!({"tokens": {"access_token": "a", "refresh_token": refresh,
                "id_token": "i", "account_id": "x"}}),
        )
        .expect("codex");
        let gemini = projected_files(
            AgentSoftware::Gemini,
            &serde_json::json!({"oauth_creds.json": {"access_token": "a",
                "refresh_token": refresh, "expiry_date": 1}}),
        )
        .expect("gemini");
        for (path, value) in claude.iter().chain(&codex).chain(&gemini) {
            assert!(!value.to_string().contains(refresh), "{}", path.display());
        }
        assert_eq!(gemini.len(), 2, "credentials and the auth selection");
        // A setup token or an API key is not projected.
        assert!(
            projected_files(
                AgentSoftware::Claude,
                &serde_json::json!({"setupToken": "sk-ant-oat01-invented"})
            )
            .is_none()
        );
        assert!(
            projected_files(
                AgentSoftware::Codex,
                &serde_json::json!({"OPENAI_API_KEY": "k"})
            )
            .is_none()
        );
    }
}
