// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah upgrade` (`specs/Live-Upgrades.md` § CLI).
//!
//! `ah upgrade status` reports which Agent Harbor build each long-lived part
//! of this host runs, against the installed version (§ Display): the daemon,
//! from its PID file, and each running session's runner, from the live
//! reference its recorder keeps in the activation store. It is read-only and
//! never starts a daemon. It probes a pending agent upgrade's new version;
//! the daemon marks the sessions whose runner is behind, or whose agent has
//! an upgrade pending, on its session rows without running anything
//! ([`upgrade_marks_source`]).
//!
//! `ah upgrade apply` hands the daemon over to the installed version when it
//! is older, by repeating the activation that installed it (§ CLI, step
//! (1)). Its viewer and agent steps, and the agent forms, follow once the
//! viewer (LU-M4) and agent (LU-M6) upgrades exist.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ah_activation_store::{LiveReference, LiveReferenceKind};
use ah_rest_api_contract::{FilterQuery, Session, SessionStatus};
use ah_server::current_build::{CurrentBuild, CurrentLookup, payload_identity_executable};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::daemon::{
    DaemonPidFile, is_pid_alive, local_rest_base_url_from_pid_endpoint, read_pid_file,
    resolve_active_pid_file_path,
};

#[derive(Args, Debug, Clone)]
pub struct UpgradeArgs {
    #[command(subcommand)]
    pub command: UpgradeCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum UpgradeCommands {
    /// The installed Agent Harbor version, the daemon's build, and each
    /// running session's runner build and agent version.
    Status(UpgradeStatusArgs),
    /// What a host runs after a new version is installed: hand the daemon
    /// over to it when the daemon is older, then apply the agent upgrade
    /// policy to the running sessions. Viewer upgrades follow in a later
    /// build.
    Apply(UpgradeApplyArgs),
}

#[derive(Args, Debug, Clone)]
pub struct UpgradeApplyArgs {
    /// The agent upgrade policy for this run, over the configured
    /// `[upgrades]` one.
    #[arg(long, value_name = "new-sessions|eager")]
    pub policy: Option<ah_config_types::upgrades::AgentUpgradePolicy>,
    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UpgradeStatusArgs {
    /// Emit machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

impl UpgradeArgs {
    pub async fn run(self, config: &crate::config::ConfigResult, json: bool) -> Result<()> {
        match self.command {
            UpgradeCommands::Status(args) => {
                let report = gather_status(config).await;
                let text = if json || args.json {
                    format!("{}\n", serde_json::to_string_pretty(&report)?)
                } else {
                    render_status(&report)
                };
                // Direct stdout write; this is a user-facing CLI command.
                #[allow(clippy::disallowed_methods)]
                {
                    print!("{text}");
                }
                Ok(())
            }
            UpgradeCommands::Apply(args) => {
                let pid_file = resolve_active_pid_file_path();
                let daemon = apply_daemon_step(&pid_file);
                // Read after the daemon step, from the daemon it left running,
                // once its PID file advertises where to reach it.
                let agents = apply_agents_step(pid_file, APPLY_REST_WAIT, || async {
                    agents_step(
                        &gather_status(config).await,
                        &UpgradePolicies::from_resolved(&config.resolved_json),
                        args.policy,
                    )
                })
                .await;
                let report = ApplyReport {
                    daemon,
                    viewers: PendingStep::NotAvailable,
                    agents,
                };
                let text = if json || args.json {
                    format!("{}\n", serde_json::to_string_pretty(&report)?)
                } else {
                    render_apply(&report)
                };
                // Direct stdout write; this is a user-facing CLI command.
                #[allow(clippy::disallowed_methods)]
                {
                    print!("{text}");
                }
                if report.failed() {
                    anyhow::bail!("ah upgrade apply: the daemon step failed");
                }
                Ok(())
            }
        }
    }
}

/// How a build compares with the installed version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildState {
    /// It lies under the installed version's runtime root.
    Current,
    /// It lies elsewhere.
    Behind,
    /// There is no installed version, or nothing names the build.
    Unknown,
}

impl BuildState {
    fn of(installed: Option<&CurrentBuild>, path: Option<&Path>) -> Self {
        match (installed, path) {
            (Some(installed), Some(path)) if installed.contains(path) => Self::Current,
            (Some(_), Some(_)) => Self::Behind,
            _ => Self::Unknown,
        }
    }

    /// [`Self::of`] for a process known by its runtime root (a runner's live
    /// reference), which may link to the installed version's launcher or be
    /// linked to by it ([`CurrentBuild::is_runtime_root`]).
    fn of_root(installed: Option<&CurrentBuild>, root: Option<&Path>) -> Self {
        match (installed, root) {
            (Some(installed), Some(root)) if installed.is_runtime_root(root) => Self::Current,
            (Some(_), Some(_)) => Self::Behind,
            _ => Self::Unknown,
        }
    }

    /// The word printed for this state; `behind` is the word for [`Self::Behind`]
    /// (`behind` for the daemon, `runner behind` for a session, § Display).
    fn label(self, behind: &'static str) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Behind => behind,
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledVersion {
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DaemonBuild {
    pub pid: u32,
    /// The executable the daemon's payload identity names, when it names one.
    pub executable: Option<PathBuf>,
    pub build: BuildState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunnerBuild {
    pub pid: Option<u32>,
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionBuild {
    pub session_id: String,
    pub agent: String,
    /// The version the recorder reported; `None` when it reported none.
    pub agent_version: Option<String>,
    pub runner: Option<RunnerBuild>,
    pub runner_build: BuildState,
    /// The agent upgrade policy configured for this session's agent; `None`
    /// when the configuration could not be read (`policy_unreadable`).
    pub policy: Option<ah_config_types::upgrades::AgentUpgradePolicy>,
    /// The newer agent executable a new launch would run; `None` when a new
    /// launch runs the same file, or nothing tells.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_upgrade: Option<PendingAgentUpgrade>,
    /// Why the runner aborted the preparation of the agent upgrade, as the
    /// daemon carries it on the session (`agent_upgrade_failed`); `None` when
    /// it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_upgrade_failed: Option<String>,
}

/// An agent upgrade pending for a session (`specs/Live-Upgrades.md`
/// § Detecting a pending upgrade): what a new launch of its agent would run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingAgentUpgrade {
    pub executable: PathBuf,
    /// Its `--version`; `None` when the probe failed.
    pub version: Option<String>,
}

/// What `ah upgrade status` reports.
///
/// Each source is read on its own, and one that cannot be read is reported
/// in its `*_unreadable` field instead of failing the command: an operator
/// asking which builds run should still see the ones that could be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpgradeStatus {
    /// `None`: no store governs this daemon.
    pub installed: Option<InstalledVersion>,
    /// Why the governing store's current version could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_unreadable: Option<String>,
    /// `None`: no daemon runs.
    pub daemon: Option<DaemonBuild>,
    pub sessions: Vec<SessionBuild>,
    /// Why the daemon's session list could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions_unreadable: Option<String>,
    /// Why the store's runner references, or some of them, could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runners_unreadable: Option<String>,
    /// Why the `[upgrades]` configuration could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_unreadable: Option<String>,
}

/// Reads the host's state and composes the report. Only the session list
/// comes from the daemon; everything else is read from files, without
/// writing or locking anything.
async fn gather_status(config: &crate::config::ConfigResult) -> UpgradeStatus {
    let pid_file = resolve_active_pid_file_path();
    let lookup = CurrentBuild::lookup_for_daemon(&pid_file);
    let daemon = read_pid_file(&pid_file).ok().filter(|daemon| is_pid_alive(daemon.pid));
    // With no daemon there are no sessions to place, so the store's runner
    // references are not read either.
    let (sessions, sessions_unreadable, runners, runners_unreadable) = match &daemon {
        Some(daemon) => {
            let (sessions, sessions_unreadable) = match running_sessions(&pid_file, daemon).await {
                Ok(sessions) => (sessions, None),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            };
            let (runners, runners_unreadable) = runner_references();
            (sessions, sessions_unreadable, runners, runners_unreadable)
        }
        None => (Vec::new(), None, Vec::new(), None),
    };
    let mut status = UpgradeStatus {
        sessions_unreadable,
        runners_unreadable,
        ..compose_status(&lookup, daemon.as_ref(), &sessions, &runners)
    };
    let session_ids: Vec<String> =
        status.sessions.iter().map(|session| session.session_id.clone()).collect();
    let pending = tokio::task::spawn_blocking(move || pending_agent_upgrades(&session_ids))
        .await
        .unwrap_or_default();
    let upgrades = ah_config_types::upgrades::UpgradesConfig::from_resolved(&config.resolved_json);
    attach_agent_upgrades(&mut status, &upgrades, &pending);
    status
}

/// The daemon's `running` sessions, over its local REST endpoint, with the
/// credential the environment gives every REST command
/// (`crate::rest_cli::resolve_auth`).
async fn running_sessions(pid_file: &Path, daemon: &DaemonPidFile) -> Result<Vec<Session>> {
    let rest = daemon.rest.as_ref().with_context(|| {
        format!(
            "the daemon's PID file {} advertises no REST endpoint yet",
            pid_file.display()
        )
    })?;
    let base_url = local_rest_base_url_from_pid_endpoint(pid_file, rest)?;
    let auth = crate::rest_cli::resolve_auth(&crate::rest_cli::RestTargetArgs::default());
    let target = crate::rest_cli::RestTarget::from_base_url(&base_url, auth)?;
    let filters = FilterQuery {
        status: Some(SessionStatus::Running.to_string()),
        // Every running session, not the first page.
        per_page: Some(0),
        ..FilterQuery::default()
    };
    let sessions = target
        .rest_client()
        .list_sessions(Some(&filters))
        .await
        .with_context(|| format!("listing the daemon's sessions at {base_url}"))?
        .items;
    Ok(sessions)
}

/// The runner references in the store the environment names whose process
/// still runs, and why any could not be read.
///
/// The reference files are read directly rather than through
/// [`ah_activation_store::ActivationStore::open`], which creates the store's
/// directories and takes its mutation lock: this command may run where the
/// store is read-only, or while an activation holds the lock, as
/// [`CurrentBuild::read_store`] may. A file that cannot be parsed is named
/// and skipped.
pub(crate) fn runner_references() -> (Vec<LiveReference>, Option<String>) {
    match std::env::var_os(ah_server::current_build::ACTIVATION_STORE_ENV)
        .filter(|value| !value.is_empty())
    {
        Some(store) => runner_references_in(Path::new(&store)),
        None => (Vec::new(), None),
    }
}

/// [`runner_references`] of the store at `store`.
fn runner_references_in(store: &Path) -> (Vec<LiveReference>, Option<String>) {
    let dir = store.join(ah_activation_store::LIVE_REFERENCES);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(error) => return (Vec::new(), Some(format!("{}: {error}", dir.display()))),
    };
    let mut references = Vec::new();
    let mut unreadable = Vec::new();
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => {
                unreadable.push(format!("{}: {error}", dir.display()));
                continue;
            }
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read(&path).map_err(|error| error.to_string()).and_then(|bytes| {
            serde_json::from_slice::<LiveReference>(&bytes).map_err(|error| error.to_string())
        }) {
            Ok(reference) => references.push(reference),
            Err(error) => unreadable.push(format!("{}: {error}", path.display())),
        }
    }
    let references = references
        .into_iter()
        .filter(|reference| reference.kind == LiveReferenceKind::Runner)
        .filter(|reference| !crate::daemon::upgrade::runner_reference_process_gone(reference))
        .collect();
    (
        references,
        (!unreadable.is_empty()).then(|| unreadable.join("; ")),
    )
}

/// The live runner reference for `session_id`. A session has one runner, but
/// a leftover whose process could not be told dead (no recorded start time)
/// may still name it, so the newest reference wins, by its creation time and
/// then by its start time.
pub(crate) fn runner_of<'a>(
    runners: &'a [LiveReference],
    session_id: &str,
) -> Option<&'a LiveReference> {
    runners
        .iter()
        .filter(|reference| {
            reference.metadata.get("session_id").map(String::as_str) == Some(session_id)
        })
        .max_by_key(|reference| runner_recency(reference))
}

/// How [`runner_of`] orders two references to one session: by creation time,
/// then by the runner's recorded start time.
fn runner_recency(reference: &LiveReference) -> (u64, Option<u64>) {
    (
        reference.created_at_unix_seconds,
        reference
            .metadata
            .get(ah_server::session_adoption::RUNNER_PROCESS_START_TICKS)
            .and_then(|ticks| ticks.parse::<u64>().ok()),
    )
}

/// What `ah upgrade apply`'s daemon step did (`specs/Live-Upgrades.md`
/// § CLI, step (1)).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DaemonStep {
    /// No daemon runs: the next client starts the installed version.
    NotRunning,
    /// No activation store governs this daemon: nothing to hand over to.
    NoInstalledVersion,
    /// The daemon already runs the installed version.
    Current { pid: u32 },
    /// The activation found the daemon already on the installed version and
    /// kept it.
    Kept { pid: u32 },
    /// The daemon was handed over to the installed version.
    HandedOver {
        from_pid: u32,
        to_pid: u32,
        root: PathBuf,
        /// Whether the current pointer recorded the activation's runtime pin;
        /// one that predates the record is repeated without a pin.
        runtime_pin_recorded: bool,
    },
    /// The installed version could not be read, or the hand-over failed (it
    /// rolls back, leaving the previous daemon serving).
    Failed { reason: String },
}

impl DaemonStep {
    fn failed(&self) -> bool {
        matches!(self, Self::Failed { .. })
    }
}

impl ApplyReport {
    /// Whether `apply` exits non-zero: only the daemon step fails it in this
    /// build, since step (3) asks nothing yet.
    fn failed(&self) -> bool {
        self.daemon.failed()
    }
}

/// A step of `ah upgrade apply` that this build cannot run yet: viewer
/// upgrades (LU-M4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingStep {
    NotAvailable,
}

/// What `ah upgrade apply` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplyReport {
    pub daemon: DaemonStep,
    pub viewers: PendingStep,
    pub agents: AgentsStep,
}

/// Step (3) of `ah upgrade apply` as this build runs it: what the policy in
/// force makes of each running session whose agent upgrade is pending. The
/// daemon cannot be asked yet, so an `eager` session is reported, not asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum AgentsStep {
    /// No daemon runs, so no session was judged: runners outlive their
    /// daemon, so this is not "no session".
    NoDaemon,
    /// The daemon's session list could not be read, so no session was judged.
    SessionsUnreadable { reason: String },
    /// One entry per running session whose agent upgrade is pending.
    Planned { sessions: Vec<AgentStepSession> },
    /// The daemon advertised no REST endpoint within [`APPLY_REST_WAIT`],
    /// so it cannot be read or asked, as a daemon without the route cannot.
    NotAvailableOnDaemon { reason: String },
}

/// One session of [`AgentsStep::Planned`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentStepSession {
    pub session_id: String,
    /// The agent the daemon's own session row names.
    pub agent: String,
    #[serde(flatten)]
    pub plan: AgentPlan,
    /// The policy in force for the session; `None` when it cannot be told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<ah_config_types::upgrades::AgentUpgradePolicy>,
    pub policy_source: PolicySource,
}

/// Where the policy in force for a session of step (3) comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicySource {
    /// `--policy` for this run.
    Flag,
    /// `[upgrades]`.
    Config,
}

/// How long step (3) waits for the daemon's PID file to advertise its REST
/// endpoint: after a hand-over, the successor that step (1) waited for has
/// taken over the PID file, and may advertise the endpoint a moment later.
const APPLY_REST_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// What [`wait_for_rest_endpoint`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DaemonEndpoint {
    /// No PID file, or one naming a process that has exited: no daemon runs.
    NoDaemon,
    /// A running daemon that advertises its REST endpoint (boxed: the PID
    /// file is large beside the unit variant).
    Ready(Box<DaemonPidFile>),
}

/// The daemon of `pid_file` once its PID file advertises a REST endpoint,
/// read every 100 ms for at most `timeout`. `Err` says why its sessions
/// cannot be read: the file cannot be read, the daemon seen running exits
/// during the wait, or it advertises no endpoint in time.
fn wait_for_rest_endpoint(
    pid_file: &Path,
    timeout: std::time::Duration,
) -> std::result::Result<DaemonEndpoint, String> {
    let deadline = std::time::Instant::now() + timeout;
    let mut seen: Option<u32> = None;
    loop {
        let read = crate::daemon::read_pid_file_opt(pid_file).map_err(|error| {
            format!(
                "the daemon's PID file {} cannot be read: {error:#}",
                pid_file.display()
            )
        })?;
        let daemon = read.filter(|daemon| is_pid_alive(daemon.pid));
        match (daemon, seen) {
            (None, None) => return Ok(DaemonEndpoint::NoDaemon),
            (None, Some(pid)) => {
                return Err(format!(
                    "daemon pid {pid} exited while waiting for its REST endpoint in {}",
                    pid_file.display()
                ));
            }
            (Some(daemon), _) if daemon.rest.is_some() => {
                return Ok(DaemonEndpoint::Ready(Box::new(daemon)));
            }
            (Some(daemon), _) => {
                seen = Some(daemon.pid);
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(format!(
                        "daemon pid {} advertised no REST endpoint in {} within {} s",
                        daemon.pid,
                        pid_file.display(),
                        timeout.as_secs_f32()
                    ));
                }
                std::thread::sleep((deadline - now).min(std::time::Duration::from_millis(100)));
            }
        }
    }
}

/// Step (3) as `apply` runs it: wait for the daemon of `pid_file` to
/// advertise its endpoint (at most `wait`), then `plan` its sessions.
async fn apply_agents_step<F, Fut>(
    pid_file: PathBuf,
    wait: std::time::Duration,
    plan: F,
) -> AgentsStep
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AgentsStep>,
{
    let endpoint = tokio::task::spawn_blocking(move || wait_for_rest_endpoint(&pid_file, wait))
        .await
        .unwrap_or_else(|error| Err(format!("waiting for the daemon failed: {error}")));
    match endpoint {
        Err(reason) => AgentsStep::NotAvailableOnDaemon { reason },
        Ok(DaemonEndpoint::NoDaemon) => AgentsStep::NoDaemon,
        Ok(DaemonEndpoint::Ready(_)) => plan().await,
    }
}

/// Step (3) for the sessions of `status`, under `run_policy` (`--policy`)
/// when given, else `policies`.
pub(crate) fn agents_step(
    status: &UpgradeStatus,
    policies: &UpgradePolicies,
    run_policy: Option<ah_config_types::upgrades::AgentUpgradePolicy>,
) -> AgentsStep {
    if let Some(reason) = &status.sessions_unreadable {
        return AgentsStep::SessionsUnreadable {
            reason: reason.clone(),
        };
    }
    let pending: Vec<(String, String)> = status
        .sessions
        .iter()
        .filter(|session| session.agent_upgrade.is_some())
        .map(|session| (session.session_id.clone(), session.agent.clone()))
        .collect();
    let policy_source = match run_policy {
        Some(_) => PolicySource::Flag,
        None => PolicySource::Config,
    };
    let sessions = plan_agents_step(&pending, policies, run_policy)
        .into_iter()
        .zip(pending)
        .map(|((session_id, plan), (_, agent))| AgentStepSession {
            session_id,
            policy: run_policy.or_else(|| policies.policy_for(&agent).ok()),
            agent,
            plan,
            policy_source,
        })
        .collect();
    AgentsStep::Planned { sessions }
}

/// The `agents` lines of `apply`, tab-separated: one per session.
fn render_agents(step: &AgentsStep) -> String {
    match step {
        AgentsStep::SessionsUnreadable { reason } => {
            format!("agents\tnot judged (the daemon's sessions could not be read: {reason})\n")
        }
        AgentsStep::NoDaemon => "agents\tnot judged (no daemon runs)\n".to_string(),
        AgentsStep::NotAvailableOnDaemon { reason } => {
            format!("agents\tnot available on this daemon ({reason})\n")
        }
        AgentsStep::Planned { sessions } if sessions.is_empty() => {
            "agents\tno agent upgrade pending\n".to_string()
        }
        AgentsStep::Planned { sessions } => sessions
            .iter()
            .map(|session| {
                let outcome = match &session.plan {
                    AgentPlan::Ask => "eager: not asked (not available in this build)".to_string(),
                    AgentPlan::Kept => "kept (new-sessions)".to_string(),
                    AgentPlan::PolicyUnreadable { reason } => {
                        format!("not asked (policy unreadable: {reason})")
                    }
                };
                format!(
                    "agents\t{}\t{}\t{outcome}\n",
                    session.session_id, session.agent
                )
            })
            .collect(),
    }
}

/// What step (3) of `ah upgrade apply` does with one running session whose
/// agent upgrade is pending (`specs/Live-Upgrades.md` § CLI, `apply`): the
/// policy in force for its agent, which is `--policy` for this run when given,
/// else `[upgrades]` (§ Policy).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "action")]
pub enum AgentPlan {
    /// The policy is `eager`: ask the daemon to upgrade the session now.
    Ask,
    /// The policy is `new-sessions`: the session keeps its executable.
    Kept,
    /// The configuration cannot tell the policy, so nothing is asked.
    PolicyUnreadable { reason: String },
}

/// Plan step (3) for `pending`, each a session id and the agent the daemon's
/// own session row names.
pub(crate) fn plan_agents_step(
    pending: &[(String, String)],
    policies: &UpgradePolicies,
    run_policy: Option<ah_config_types::upgrades::AgentUpgradePolicy>,
) -> Vec<(String, AgentPlan)> {
    use ah_config_types::upgrades::AgentUpgradePolicy;
    pending
        .iter()
        .map(|(session, agent)| {
            let policy = match run_policy {
                Some(policy) => Ok(policy),
                None => policies.policy_for(agent),
            };
            let step = match policy {
                Ok(AgentUpgradePolicy::Eager) => AgentPlan::Ask,
                Ok(AgentUpgradePolicy::NewSessions) => AgentPlan::Kept,
                Err(reason) => AgentPlan::PolicyUnreadable { reason },
            };
            (session.clone(), step)
        })
        .collect()
}

/// What the daemon step must do, from what `ah upgrade status` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DaemonPlan {
    /// Nothing to do; this is the outcome.
    Done(DaemonStep),
    /// Repeat the current version's activation for the daemon `pid`.
    HandOver { pid: u32 },
}

/// The daemon step's decision: a daemon `behind`, or `unknown` while there is
/// an installed version, is handed over. `unknown` is a daemon whose identity
/// names no executable, which predates the identity record (LU-M1), so it is
/// restarted. The activation itself keeps a daemon whose executable resolves
/// to the installed daemon executable through a link outside the root
/// ([`DaemonStep::Kept`]).
fn plan_daemon_step(lookup: &CurrentLookup, daemon: Option<&DaemonPidFile>) -> DaemonPlan {
    let installed = match lookup {
        CurrentLookup::Current(installed) => installed,
        CurrentLookup::None => return DaemonPlan::Done(DaemonStep::NoInstalledVersion),
        CurrentLookup::Unreadable(reason) => {
            return DaemonPlan::Done(DaemonStep::Failed {
                reason: format!("the installed version cannot be read: {reason}"),
            });
        }
    };
    let Some(daemon) = daemon else {
        return DaemonPlan::Done(DaemonStep::NotRunning);
    };
    let executable = payload_identity_executable(&daemon.version);
    match BuildState::of(Some(installed), executable.as_deref()) {
        BuildState::Current => DaemonPlan::Done(DaemonStep::Current { pid: daemon.pid }),
        BuildState::Behind | BuildState::Unknown => DaemonPlan::HandOver { pid: daemon.pid },
    }
}

/// Runs the daemon step for the daemon whose PID file is `pid_file`.
fn apply_daemon_step(pid_file: &Path) -> DaemonStep {
    let lookup = CurrentBuild::lookup_for_daemon(pid_file);
    let daemon = read_pid_file(pid_file).ok().filter(|daemon| is_pid_alive(daemon.pid));
    let from_pid = match plan_daemon_step(&lookup, daemon.as_ref()) {
        DaemonPlan::Done(step) => return step,
        DaemonPlan::HandOver { pid } => pid,
    };
    match hand_over_daemon(pid_file) {
        Ok((root, runtime_pin_recorded)) => {
            let to_pid = read_pid_file(pid_file)
                .ok()
                .filter(|daemon| is_pid_alive(daemon.pid))
                .map(|daemon| daemon.pid);
            match to_pid {
                Some(pid) if pid == from_pid => DaemonStep::Kept { pid },
                // It exited before the activation reached it: the activation
                // found a stale PID file and only published the pointer.
                None => DaemonStep::NotRunning,
                Some(to_pid) => DaemonStep::HandedOver {
                    from_pid,
                    to_pid,
                    root,
                    runtime_pin_recorded,
                },
            }
        }
        Err(error) => DaemonStep::Failed {
            reason: format!("{error:#}"),
        },
    }
}

/// Repeat the activation that published the current version, for the daemon
/// whose PID file is `pid_file`. Returns the installed root and whether the
/// pointer recorded a runtime pin.
fn hand_over_daemon(pid_file: &Path) -> Result<(PathBuf, bool)> {
    let store_path = std::env::var_os(ah_server::current_build::ACTIVATION_STORE_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .context("no activation store is named")?;
    let store = ah_activation_store::ActivationStore::open(&store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let current = store
        .current_runtime()
        .with_context(|| format!("reading the current version of {}", store_path.display()))?
        .with_context(|| format!("{} names no current version", store_path.display()))?;
    // Released before the activation, which takes the store itself.
    drop(store);
    let (request, runtime_pin_recorded) =
        crate::daemon::activate::ActivationRequest::repeating(&current, &store_path, pid_file)?;
    crate::daemon::activate::run_activate_installed_version(request)?;
    Ok((current.root, runtime_pin_recorded))
}

/// Tab-separated lines: `daemon`, then one per later step.
pub fn render_apply(report: &ApplyReport) -> String {
    let daemon = match &report.daemon {
        DaemonStep::NotRunning => {
            "not running (nothing to hand over; the next client starts the installed version)"
                .to_string()
        }
        DaemonStep::NoInstalledVersion => {
            "no installed version (no activation store governs this daemon)".to_string()
        }
        DaemonStep::Current { pid } => format!("current (pid {pid})"),
        DaemonStep::Kept { pid } => format!("current (pid {pid}, kept by the activation)"),
        DaemonStep::HandedOver {
            from_pid,
            to_pid,
            root,
            runtime_pin_recorded,
        } => format!(
            "handed over to {} (pid {from_pid} -> {to_pid}){}",
            root.display(),
            if *runtime_pin_recorded {
                ""
            } else {
                "; the current pointer records no runtime pin, so none was set"
            }
        ),
        DaemonStep::Failed { reason } => format!("failed ({reason})"),
    };
    let pending = |step: PendingStep| match step {
        PendingStep::NotAvailable => "not available in this build",
    };
    format!(
        "daemon\t{daemon}\nviewers\t{}\n{}",
        pending(report.viewers),
        render_agents(&report.agents)
    )
}
/// `runner behind` as the daemon marks it, from one read of the activation
/// store to the next: judged against the installed version
/// ([`sessions_with_runner_behind`]), none while there is no installed
/// version, and the last judgment kept while the current pointer cannot be
/// read (an activation replacing it as it is read). A read that cannot judge
/// is not a judgment that nothing is behind: the marks go to every hub the
/// daemon registers its sessions with (`specs/Live-Upgrades.md` § Display),
/// and a mark dropped for one read would be withdrawn there and sent again.
#[derive(Debug, Default)]
pub(crate) struct RunnerBehindMarks {
    last: HashSet<String>,
}

impl RunnerBehindMarks {
    pub(crate) fn judge(
        &mut self,
        lookup: &CurrentLookup,
        runners: &[LiveReference],
    ) -> HashSet<String> {
        match lookup {
            CurrentLookup::Unreadable(_) => {}
            _ => self.last = sessions_with_runner_behind(lookup, runners),
        }
        self.last.clone()
    }
}

/// The sessions whose runner is behind the installed version, judged as
/// [`compose_status`] judges a runner build: each session's newest live
/// runner reference ([`runner_of`]) names a root outside it. With no
/// installed version, or a store that cannot be read, no session is behind.
pub(crate) fn sessions_with_runner_behind(
    lookup: &CurrentLookup,
    runners: &[LiveReference],
) -> HashSet<String> {
    let CurrentLookup::Current(installed) = lookup else {
        return HashSet::new();
    };
    // Each session's newest reference, as [`runner_of`] picks it (of two
    // equally recent, the later, as `max_by_key` keeps the last maximum), in
    // one pass over the references.
    let mut newest: std::collections::HashMap<&str, &LiveReference> =
        std::collections::HashMap::new();
    for reference in runners {
        let Some(session_id) = reference.metadata.get("session_id") else {
            continue;
        };
        newest
            .entry(session_id.as_str())
            .and_modify(|kept| {
                if runner_recency(reference) >= runner_recency(kept) {
                    *kept = reference;
                }
            })
            .or_insert(reference);
    }
    newest
        .into_iter()
        .filter(|(_, reference)| {
            BuildState::of_root(Some(installed), Some(&reference.runtime_root.root))
                == BuildState::Behind
        })
        .map(|(session_id, _)| session_id.to_string())
        .collect()
}

/// How long the daemon keeps a session's agent recheck before it rechecks
/// (`specs/Live-Upgrades.md` § Detecting a pending upgrade: every 10 minutes,
/// and whenever the installed version changes).
pub(crate) const AGENT_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// How long a session's last judgement is kept to stand in for a recheck
/// under way: a few intervals, so a session that is no longer asked about
/// (it ended) is forgotten.
const AGENT_RECHECK_KEEP: std::time::Duration =
    std::time::Duration::from_secs(3 * AGENT_RECHECK_INTERVAL.as_secs());

/// One judgement of a session's agent ([`AgentRecheck`]).
#[derive(Debug, Clone)]
struct Verdict {
    at: std::time::Instant,
    /// The installed root it was made under.
    installed: Option<PathBuf>,
    pending: bool,
}

/// The daemon's recheck of each session's agent: whether a new launch would
/// run another file, judged without running anything the session's record
/// names ([`ah_agents::agent_record::AgentRecord::new_launch_without_running`],
/// the spec's security requirement), and kept for
/// [`AGENT_RECHECK_INTERVAL`] or until the installed version changes.
#[derive(Default)]
pub(crate) struct AgentRecheck {
    /// Per session, its last judgement ([`Verdict`]). One that is due again
    /// (older than the interval, or made under another installed root) is
    /// rechecked, and stands while that recheck runs: a read that cannot
    /// judge a session is no judgement that its upgrade went away, and the
    /// mark goes on to every hub the daemon registers the session with
    /// (`specs/Live-Upgrades.md` § Display), where dropping it for a read
    /// would withdraw it and send it again. Forgotten after
    /// [`AGENT_RECHECK_KEEP`].
    judged: std::collections::HashMap<String, Verdict>,
    /// The sessions a read is judging now. Another read does not judge them
    /// again: a judgement that hangs (a filesystem the agent controls,
    /// stalling a `stat` on its recorded `PATH`) then costs one blocking
    /// thread, not one per read.
    in_flight: HashSet<String>,
}

impl AgentRecheck {
    /// The sessions among `session_ids` with an agent upgrade pending, at
    /// `now`, under the installed root `installed`: [`Self::split`], each
    /// stale session judged, then [`Self::store`]. The daemon does the same
    /// with its lock released around the judging ([`upgrade_marks_source`]).
    #[cfg(all(test, unix))]
    pub(crate) fn pending(
        &mut self,
        session_ids: &[String],
        installed: Option<&Path>,
        now: std::time::Instant,
    ) -> HashSet<String> {
        let (mut pending, stale) = self.split(session_ids, installed, now);
        let judged = judge_agent_upgrades(&stale);
        for (session_id, verdict) in &judged {
            if *verdict {
                pending.insert(session_id.clone());
            } else {
                pending.remove(session_id);
            }
        }
        self.store(judged, installed, now);
        pending
    }

    /// Of the sessions the last judgements found pending, the ones whose
    /// agent's `[upgrades]` policy is `eager`: the ones the daemon upgrades at
    /// their next safe checkpoint. `agent_of` names a session's agent from
    /// the daemon's own session row, never from the agent file, which the
    /// agent itself can write (the spec's security requirement): a record
    /// naming another agent must not pick that agent's policy. A session
    /// whose policy cannot be read is not due (nothing restarts a person's
    /// agent on a configuration the daemon cannot read) and its error is
    /// returned once per message.
    pub(crate) fn eager_pending(
        &self,
        policies: &UpgradePolicies,
        agent_of: &dyn Fn(&str) -> Option<String>,
    ) -> (Vec<String>, Vec<String>) {
        let mut due = Vec::new();
        let mut unreadable = Vec::new();
        for (session_id, verdict) in &self.judged {
            if !verdict.pending {
                continue;
            }
            let Some(agent) = agent_of(session_id) else {
                continue;
            };
            match policies.policy_for(&agent) {
                Ok(ah_config_types::upgrades::AgentUpgradePolicy::Eager) => {
                    due.push(session_id.clone());
                }
                Ok(_) => {}
                Err(error) => {
                    if !unreadable.contains(&error) {
                        unreadable.push(error);
                    }
                }
            }
        }
        due.sort();
        (due, unreadable)
    }

    /// Of `session_ids`, the ones pending, and the ones to judge again. A
    /// judgement is due again when it is older than the interval or was made
    /// under another installed root; until the new one is stored, the last
    /// one stands, for this read and for any other that asks meanwhile. A
    /// session with no judgement yet reads unmarked while another read
    /// judges it. Asking about some sessions (one session's detail, one page
    /// of a list) keeps the others'.
    pub(crate) fn split(
        &mut self,
        session_ids: &[String],
        installed: Option<&Path>,
        now: std::time::Instant,
    ) -> (HashSet<String>, Vec<String>) {
        self.judged
            .retain(|_, verdict| now.duration_since(verdict.at) < AGENT_RECHECK_KEEP);
        let mut pending = HashSet::new();
        let mut stale = Vec::new();
        for session_id in session_ids {
            let verdict = self.judged.get(session_id);
            if verdict.is_some_and(|verdict| verdict.pending) {
                pending.insert(session_id.clone());
            }
            let current = verdict.is_some_and(|verdict| {
                verdict.installed.as_deref() == installed
                    && now.duration_since(verdict.at) < AGENT_RECHECK_INTERVAL
            });
            if !current && self.in_flight.insert(session_id.clone()) {
                stale.push(session_id.clone());
            }
        }
        (pending, stale)
    }

    /// Keep `judged`, made at `now` for a [`Self::split`] that asked under
    /// `installed`.
    pub(crate) fn store(
        &mut self,
        judged: Vec<(String, bool)>,
        installed: Option<&Path>,
        now: std::time::Instant,
    ) {
        for (session_id, pending) in judged {
            self.in_flight.remove(&session_id);
            self.judged.insert(
                session_id,
                Verdict {
                    at: now,
                    installed: installed.map(Path::to_path_buf),
                    pending,
                },
            );
        }
    }
}

/// Each of `session_ids` judged ([`agent_upgrade_pending_without_running`]).
pub(crate) fn judge_agent_upgrades(session_ids: &[String]) -> Vec<(String, bool)> {
    session_ids
        .iter()
        .map(|session_id| {
            (
                session_id.clone(),
                agent_upgrade_pending_without_running(session_id),
            )
        })
        .collect()
}

/// Whether `session_id`'s agent file names a file a new launch would no
/// longer run, judged without running anything.
fn agent_upgrade_pending_without_running(session_id: &str) -> bool {
    pending_change_without_running(session_id).is_some()
}

/// The change an agent upgrade is pending for: the file a new launch would
/// run now. Two changes are the same change when their `key` is equal: the
/// canonical path and the file's identity, so an install that overwrites the
/// same path is another change from the one before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingChange {
    /// The executable a new launch resolves, with its links resolved.
    pub executable: PathBuf,
    pub key: String,
}

/// The pending change of `session_id`'s agent, judged without running
/// anything the agent file names; `None` when no upgrade is pending (or the
/// file cannot be read, which is no judgement that one is).
pub(crate) fn pending_change_without_running(session_id: &str) -> Option<PendingChange> {
    let agent_file = ah_core::task_manager_wire::runner_agent_file(session_id);
    let record = ah_agents::agent_record::AgentRecord::read(&agent_file).ok()?;
    let ah_agents::agent_record::NewLaunch::Changed { executable } =
        record.new_launch_without_running()
    else {
        return None;
    };
    let canonical = executable.canonicalize().unwrap_or_else(|_| executable.clone());
    let identity = ah_agents::agent_record::FileIdentity::of(&canonical).ok();
    Some(PendingChange {
        key: format!("{}|{identity:?}", canonical.display()),
        executable: canonical,
    })
}

/// What the daemon tells its transition bookkeeping about the move it asks
/// `session_id`'s runner to make, beyond what the runner's frames carry
/// (`ah_server::version_transitions::TransitionRequest`): the executable the
/// session's agent runs now (`from_agent_executable`, read from the runner's
/// agent file by the caller), the installed build its runner runs from
/// (`from_runner_root`, the runtime root of its live reference), and the build
/// the new runner starts from, which is the root of the `ah` launcher the
/// request names (`<root>/bin/ah`).
pub(crate) fn transition_request(
    target_agent: &str,
    target_runner: &str,
    from_agent_executable: Option<&Path>,
    from_runner_root: Option<&Path>,
) -> ah_server::version_transitions::TransitionRequest {
    let to_runner = Path::new(target_runner)
        .parent()
        .and_then(Path::parent)
        .filter(|root| !target_runner.is_empty() && !root.as_os_str().is_empty())
        .map(|root| root.display().to_string());
    ah_server::version_transitions::TransitionRequest {
        target_agent: target_agent.to_string(),
        target_runner: target_runner.to_string(),
        from_agent_executable: from_agent_executable.map(|path| path.display().to_string()),
        from_runner: from_runner_root.map(|root| root.display().to_string()),
        to_runner,
    }
}

/// The `[upgrades]` configuration as the daemon reads it
/// (`specs/Live-Upgrades.md` § Policy). It is read again whenever the daemon
/// judges, not once at start, so a change to the configuration reaches the
/// next judgement without a daemon restart; a configuration that cannot be
/// read leaves every policy unreadable rather than defaulting, which would
/// restart agents on a typo.
#[derive(Debug, Clone)]
pub(crate) struct UpgradePolicies {
    upgrades: Result<ah_config_types::upgrades::UpgradesConfig, String>,
}

impl UpgradePolicies {
    /// From a resolved configuration document.
    pub(crate) fn from_resolved(resolved: &serde_json::Value) -> Self {
        Self {
            upgrades: ah_config_types::upgrades::UpgradesConfig::from_resolved(resolved),
        }
    }

    /// From the configuration files the daemon's environment names.
    pub(crate) fn load() -> Self {
        match crate::config::load_config(None, None, None) {
            Ok(config) => Self::from_resolved(&config.resolved_json),
            Err(error) => Self {
                upgrades: Err(format!("could not load configuration: {error:#}")),
            },
        }
    }

    /// The policy of `agent`, or why it cannot be told.
    pub(crate) fn policy_for(
        &self,
        agent: &str,
    ) -> Result<ah_config_types::upgrades::AgentUpgradePolicy, String> {
        match &self.upgrades {
            Ok(upgrades) => upgrades.agent_policy_for(agent),
            Err(error) => Err(error.clone()),
        }
    }
}

/// What the daemon whose PID file is `pid_file` marks on its running session
/// rows (`specs/Live-Upgrades.md` § Display): `runner behind`, read from the
/// activation store its environment names at each call, without opening it;
/// and an agent upgrade pending, from the daemon's [`AgentRecheck`]. It also
/// marks the servers that have not accepted a session's registration yet,
/// from the upload state kept under `recordings_dir`
/// (`specs/Auto-Daemonization.md` AD-AREQ2): the mark rides on the same
/// per-read source because it, too, is this host's to judge and is read from
/// files on each list or detail read.
pub(crate) fn upgrade_marks_source(
    pid_file: PathBuf,
    recheck: std::sync::Arc<std::sync::Mutex<AgentRecheck>>,
    frames: ah_server::upgrade_frames::UpgradeFrames,
    recordings_dir: PathBuf,
) -> impl Fn(&[String]) -> ah_rest_server::upgrade_marks::UpgradeMarkSets {
    let runner_marks = std::sync::Mutex::new(RunnerBehindMarks::default());
    move |session_ids| {
        let lookup = CurrentBuild::lookup_for_daemon(&pid_file);
        let installed = match &lookup {
            CurrentLookup::Current(build) => Some(build.root().to_path_buf()),
            _ => None,
        };
        let runners = if installed.is_some() {
            let (runners, unreadable) = runner_references();
            if let Some(unreadable) = unreadable {
                tracing::debug!(%unreadable, "some runner references could not be read");
            }
            runners
        } else {
            Vec::new()
        };
        let runner_behind = runner_marks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .judge(&lookup, &runners);
        // The files are read with the lock released: a slow one holds up
        // only this read, not every other one.
        let now = std::time::Instant::now();
        let (mut agent_upgrade_pending, stale) = recheck
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .split(session_ids, installed.as_deref(), now);
        let judged = judge_agent_upgrades(&stale);
        for (session_id, pending) in &judged {
            if *pending {
                agent_upgrade_pending.insert(session_id.clone());
            } else {
                agent_upgrade_pending.remove(session_id);
            }
        }
        recheck.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).store(
            judged,
            installed.as_deref(),
            now,
        );
        // What the runners answered to `PrepareUpgrade` is the daemon's own
        // memory, not a file: no read, no staleness.
        let agent_upgrade_failed = session_ids
            .iter()
            .filter_map(|id| Some((id.clone(), frames.failure(id)?)))
            .collect();
        let unregistered_with = session_ids
            .iter()
            .filter_map(|id| {
                let servers =
                    ah_server::direct_upstream::servers_not_registered(&recordings_dir, id);
                (!servers.is_empty()).then(|| (id.clone(), servers))
            })
            .collect();
        ah_rest_server::upgrade_marks::UpgradeMarkSets {
            runner_behind,
            agent_upgrade_pending,
            agent_upgrade_failed,
            unregistered_with,
        }
    }
}
/// Set each listed session's policy from `upgrades` and its pending agent
/// upgrade from `pending` (`specs/Live-Upgrades.md` § Display). A
/// configuration that cannot be read leaves every policy unknown and says
/// why, and so does a policy value that is not one.
pub fn attach_agent_upgrades(
    status: &mut UpgradeStatus,
    upgrades: &Result<ah_config_types::upgrades::UpgradesConfig, String>,
    pending: &std::collections::HashMap<String, PendingAgentUpgrade>,
) {
    let mut unreadable = Vec::new();
    if let Err(error) = upgrades {
        unreadable.push(error.clone());
    }
    for session in &mut status.sessions {
        session.agent_upgrade = pending.get(&session.session_id).cloned();
        session.policy = match upgrades {
            Ok(upgrades) => match upgrades.agent_policy_for(&session.agent) {
                Ok(policy) => Some(policy),
                Err(error) => {
                    if !unreadable.contains(&error) {
                        unreadable.push(error);
                    }
                    None
                }
            },
            Err(_) => None,
        };
    }
    status.policy_unreadable = (!unreadable.is_empty()).then(|| unreadable.join("; "));
}

/// The pending agent upgrade of each of `session_ids`, from the agent file
/// its runner keeps in the runners directory
/// ([`ah_agents::agent_record::AgentRecord`]): what a new launch from the
/// recorded inputs would run, when that is another file, with its version
/// probed as a launch probes it. Blocking: it reads files and runs
/// `--version`.
pub(crate) fn pending_agent_upgrades(
    session_ids: &[String],
) -> std::collections::HashMap<String, PendingAgentUpgrade> {
    let mut pending = std::collections::HashMap::new();
    // Sessions that resolve alike resolve once, and an executable is probed
    // once, however many sessions name them.
    let mut resolved: std::collections::HashMap<String, Option<PathBuf>> =
        std::collections::HashMap::new();
    let mut versions: std::collections::HashMap<PathBuf, Option<String>> =
        std::collections::HashMap::new();
    for session_id in session_ids {
        let agent_file = ah_core::task_manager_wire::runner_agent_file(session_id);
        let Ok(record) = ah_agents::agent_record::AgentRecord::read(&agent_file) else {
            continue;
        };
        let key =
            serde_json::to_string(&(&record.software, &record.resolution)).unwrap_or_default();
        let new_launch = match resolved.get(&key) {
            Some(executable) => executable.clone(),
            None => {
                let Some(executable) = record.new_launch_executable() else {
                    continue;
                };
                resolved.insert(key, executable.clone());
                executable
            }
        };
        if let ah_agents::agent_record::NewLaunch::Changed { executable } =
            record.compare_new_launch(new_launch)
        {
            let version = versions
                .entry(executable.clone())
                .or_insert_with(|| {
                    ah_agents::installed_version::version_of_blocking(
                        &executable,
                        ah_agents::installed_version::VERSION_PROBE_TIMEOUT,
                    )
                    .ok()
                })
                .clone();
            pending.insert(
                session_id.clone(),
                PendingAgentUpgrade {
                    executable,
                    version,
                },
            );
        }
    }
    pending
}

/// The report from what [`gather_status`] read.
pub fn compose_status(
    lookup: &CurrentLookup,
    daemon: Option<&DaemonPidFile>,
    sessions: &[Session],
    runners: &[LiveReference],
) -> UpgradeStatus {
    let (installed, installed_unreadable) = match lookup {
        CurrentLookup::Current(build) => (Some(build), None),
        CurrentLookup::None => (None, None),
        CurrentLookup::Unreadable(reason) => (None, Some(reason.clone())),
    };
    let daemon = daemon.map(|daemon| {
        let executable = payload_identity_executable(&daemon.version);
        DaemonBuild {
            pid: daemon.pid,
            build: BuildState::of(installed, executable.as_deref()),
            executable,
        }
    });
    let sessions = sessions
        .iter()
        .filter(|session| session.status == SessionStatus::Running)
        .map(|session| {
            let runner = runner_of(runners, &session.id).map(|reference| RunnerBuild {
                pid: reference.pid,
                root: reference.runtime_root.root.clone(),
            });
            SessionBuild {
                session_id: session.id.clone(),
                agent: session.agent.agent.software.to_string(),
                agent_version: ah_rest_api_contract::reported_agent_detail(
                    &session.agent.agent.version,
                )
                .map(str::to_string),
                runner_build: BuildState::of_root(
                    installed,
                    runner.as_ref().map(|runner| runner.root.as_path()),
                ),
                runner,
                policy: None,
                agent_upgrade: None,
                agent_upgrade_failed: session.activity.agent_upgrade_failed.clone(),
            }
        })
        .collect();
    UpgradeStatus {
        installed: installed.map(|build| InstalledVersion {
            root: build.root().to_path_buf(),
        }),
        installed_unreadable,
        daemon,
        sessions,
        sessions_unreadable: None,
        runners_unreadable: None,
        policy_unreadable: None,
    }
}

/// Tab-separated lines, like `ah session list`: `installed`, `daemon`, one
/// line per running session, then a `sessions` or `runners` line for a
/// source that could not be read.
pub fn render_status(status: &UpgradeStatus) -> String {
    let mut out = String::new();
    match (&status.installed, &status.installed_unreadable) {
        (Some(installed), _) => out.push_str(&format!("installed\t{}\n", installed.root.display())),
        (None, Some(reason)) => out.push_str(&format!("installed\tunreadable ({reason})\n")),
        (None, None) => out.push_str("installed\tnone (no activation store governs this daemon)\n"),
    }
    match &status.daemon {
        Some(daemon) => out.push_str(&format!(
            "daemon\tpid {}\t{}\t{}\n",
            daemon.pid,
            daemon
                .executable
                .as_ref()
                .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
            daemon.build.label("behind"),
        )),
        None => out.push_str("daemon\tnot running\n"),
    }
    for session in &status.sessions {
        let agent = match &session.agent_version {
            Some(version) => format!("{} {version}", session.agent),
            None => session.agent.clone(),
        };
        out.push_str(&format!(
            "{}\t{agent}\t{}\t{}\t{}\t{}\n",
            session.session_id,
            session.runner.as_ref().map_or_else(
                || "-".to_string(),
                |runner| runner.root.display().to_string()
            ),
            session.runner_build.label("runner behind"),
            session.policy.map_or("-", |policy| policy.as_str()),
            agent_upgrade_label(session).unwrap_or_else(|| "-".to_string()),
        ));
    }
    if let Some(reason) = &status.sessions_unreadable {
        out.push_str(&format!("sessions\tunreadable ({reason})\n"));
    }
    if let Some(reason) = &status.runners_unreadable {
        out.push_str(&format!("runners\tunreadable ({reason})\n"));
    }
    if let Some(reason) = &status.policy_unreadable {
        out.push_str(&format!("policy\tunreadable ({reason})\n"));
    }
    out
}

/// A session's agent upgrade state as `ah upgrade status` and the `UPGRADE`
/// column print it (`specs/Live-Upgrades.md` § Display): `failed (<reason>)`
/// when the runner aborted the preparation, else `pending agent
/// 2.1.312→2.1.320`, with `?` for a version that is not known.
pub(crate) fn agent_upgrade_label(session: &SessionBuild) -> Option<String> {
    if let Some(reason) = &session.agent_upgrade_failed {
        return Some(format!("failed ({reason})"));
    }
    let pending = session.agent_upgrade.as_ref()?;
    Some(format!(
        "pending agent {}→{}",
        session.agent_version.as_deref().unwrap_or("?"),
        pending.version.as_deref().unwrap_or("?")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_plans_the_agent_step_from_the_policy_in_force() {
        use ah_config_types::upgrades::AgentUpgradePolicy;
        let pending = vec![
            ("s-1".to_string(), "claude".to_string()),
            ("s-2".to_string(), "codex".to_string()),
        ];
        let plan = |config: serde_json::Value, run: Option<AgentUpgradePolicy>| {
            plan_agents_step(&pending, &UpgradePolicies::from_resolved(&config), run)
        };
        let kept = vec![
            ("s-1".to_string(), AgentPlan::Kept),
            ("s-2".to_string(), AgentPlan::Kept),
        ];
        let asked = vec![
            ("s-1".to_string(), AgentPlan::Ask),
            ("s-2".to_string(), AgentPlan::Ask),
        ];
        assert_eq!(
            plan(serde_json::json!({}), None),
            kept,
            "new-sessions by default"
        );
        assert_eq!(
            plan(
                serde_json::json!({
                    "upgrades": {"agent-policy": "eager", "agents": {"codex": {"policy": "new-sessions"}}}
                }),
                None
            ),
            vec![
                ("s-1".to_string(), AgentPlan::Ask),
                ("s-2".to_string(), AgentPlan::Kept)
            ],
            "the configured policy, per agent"
        );
        assert_eq!(
            plan(
                serde_json::json!({"upgrades": {"agents": {"codex": {"policy": "new-sessions"}}}}),
                Some(AgentUpgradePolicy::Eager)
            ),
            asked,
            "--policy eager is the policy of this run, over every configured one"
        );
        assert_eq!(
            plan(
                serde_json::json!({"upgrades": {"agent-policy": "eager"}}),
                Some(AgentUpgradePolicy::NewSessions)
            ),
            kept,
            "--policy new-sessions asks nothing"
        );
        let unreadable = plan(
            serde_json::json!({"upgrades": {"agent-policy": "sometimes"}}),
            None,
        );
        assert!(
            unreadable
                .iter()
                .all(|(_, step)| matches!(step, AgentPlan::PolicyUnreadable { .. })),
            "a policy that cannot be read asks nothing: {unreadable:?}"
        );
        assert_eq!(
            plan(
                serde_json::json!({"upgrades": {"agent-policy": "sometimes"}}),
                Some(AgentUpgradePolicy::Eager)
            ),
            asked,
            "--policy does not need the configured one"
        );
    }

    /// `--policy` names the policy of one `apply` run; a word that is not a
    /// policy is refused before anything runs.
    #[test]
    fn apply_takes_the_policy_for_this_run() {
        use ah_config_types::upgrades::AgentUpgradePolicy;
        use clap::Parser;
        #[derive(Parser, Debug)]
        struct Cli {
            #[command(subcommand)]
            command: UpgradeCommands,
        }
        let policy = |args: &[&str]| -> Result<Option<AgentUpgradePolicy>, String> {
            let cli = Cli::try_parse_from(std::iter::once("upgrade").chain(args.iter().copied()))
                .map_err(|error| error.to_string())?;
            match cli.command {
                UpgradeCommands::Apply(apply) => Ok(apply.policy),
                other => panic!("parsed as {other:?}"),
            }
        };
        assert_eq!(
            policy(&["apply"]),
            Ok(None),
            "the configured policy by default"
        );
        assert_eq!(
            policy(&["apply", "--policy", "eager"]),
            Ok(Some(AgentUpgradePolicy::Eager))
        );
        assert_eq!(
            policy(&["apply", "--policy", "new-sessions", "--json"]),
            Ok(Some(AgentUpgradePolicy::NewSessions))
        );
        assert!(policy(&["apply", "--policy", "sometimes"]).is_err());
    }

    /// Step (3) reads the sessions from the daemon's published PID file,
    /// which a successor may fill in with its REST endpoint a moment after a
    /// hand-over: it waits for the endpoint, but only so long, and a daemon
    /// that never advertises one is `not available on this daemon`, as a
    /// daemon without the route is, not a failure.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn apply_waits_a_bounded_time_for_the_daemons_rest_endpoint() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");
        assert_eq!(
            wait_for_rest_endpoint(&pid_file, Duration::from_millis(200)),
            Ok(DaemonEndpoint::NoDaemon),
            "no daemon: nothing to wait for"
        );

        let mut contents = crate::daemon::DaemonPidFile {
            pid: std::process::id(),
            ..crate::daemon::DaemonPidFile::default()
        };
        crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
        let started = Instant::now();
        let reason = wait_for_rest_endpoint(&pid_file, Duration::from_millis(300)).unwrap_err();
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(300) && waited < Duration::from_secs(5),
            "waited {waited:?}"
        );
        assert!(reason.contains("no REST endpoint"), "{reason}");
        let line = render_agents(&AgentsStep::NotAvailableOnDaemon {
            reason: reason.clone(),
        });
        assert_eq!(
            line,
            format!("agents\tnot available on this daemon ({reason})\n")
        );

        let writer = {
            let pid_file = pid_file.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                contents.rest = Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: 1,
                });
                crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
            })
        };
        let found = match wait_for_rest_endpoint(&pid_file, Duration::from_secs(5)) {
            Ok(DaemonEndpoint::Ready(daemon)) => daemon,
            other => panic!("the endpoint published late was not found: {other:?}"),
        };
        writer.join().unwrap();
        assert_eq!(found.rest.map(|rest| rest.port), Some(1));
    }

    /// What step (3) makes of the daemon's PID file, through the wiring
    /// `apply` runs (`apply_agents_step`): sessions are read only from a
    /// daemon that runs and advertises its REST endpoint. Nothing that cannot
    /// be read is reported as an all-clear: with no daemon, its runners may
    /// still run sessions, so they are `not judged`. A file that cannot be read,
    /// or a daemon that exits during the wait, is `not available on this
    /// daemon`. None of these fails the command.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn apply_reads_sessions_only_from_a_daemon_that_advertises_its_endpoint() {
        use std::time::Duration;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let marker = AgentsStep::Planned {
            sessions: Vec::new(),
        };
        let step = |pid_file: &Path, wait: Duration| {
            let marker = marker.clone();
            runtime.block_on(apply_agents_step(pid_file.to_path_buf(), wait, || async {
                marker
            }))
        };
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("daemon.pid");

        let none = step(&pid_file, Duration::from_millis(200));
        assert_eq!(none, AgentsStep::NoDaemon);
        assert_eq!(
            render_agents(&none),
            "agents\tnot judged (no daemon runs)\n"
        );

        // A stale file naming a process that does not run: no daemon runs.
        // `i32::MAX` is a pid no platform hands out (Linux's pid_max is at most
        // 2^22, macOS's 99998), so a busy host cannot reuse it under the test,
        // as it could the pid of an exited child. Not above it:
        // `is_pid_alive` casts to `pid_t`, and a negative pid names a process
        // group.
        let exited_pid = i32::MAX as u32;
        let mut contents = crate::daemon::DaemonPidFile {
            pid: exited_pid,
            ..crate::daemon::DaemonPidFile::default()
        };
        crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
        assert_eq!(
            step(&pid_file, Duration::from_millis(200)),
            AgentsStep::NoDaemon
        );

        // A file that cannot be read is not "no daemon".
        std::fs::write(&pid_file, "not a pid file").unwrap();
        match step(&pid_file, Duration::from_millis(200)) {
            AgentsStep::NotAvailableOnDaemon { reason } => {
                assert!(reason.contains("cannot be read"), "{reason}")
            }
            other => panic!("an unreadable PID file read as {other:?}"),
        }

        // A daemon seen running that exits during the wait.
        contents.pid = std::process::id();
        crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
        let writer = {
            let pid_file = pid_file.clone();
            let mut gone = contents.clone();
            gone.pid = exited_pid;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                crate::daemon::write_pid_file_atomic(&pid_file, &gone).unwrap();
            })
        };
        match step(&pid_file, Duration::from_secs(5)) {
            AgentsStep::NotAvailableOnDaemon { reason } => {
                assert!(reason.contains("exited"), "{reason}")
            }
            other => panic!("a daemon that exited during the wait read as {other:?}"),
        }
        writer.join().unwrap();

        // A running daemon that advertises its endpoint: its sessions are read.
        contents.pid = std::process::id();
        contents.rest = Some(crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 1,
        });
        crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
        assert_eq!(step(&pid_file, Duration::from_millis(200)), marker);

        // Only the daemon step fails `apply`; step (3) never does yet.
        for agents in [
            AgentsStep::NoDaemon,
            AgentsStep::NotAvailableOnDaemon {
                reason: "r".to_string(),
            },
            AgentsStep::SessionsUnreadable {
                reason: "r".to_string(),
            },
            marker.clone(),
        ] {
            let report = |daemon| ApplyReport {
                daemon,
                viewers: PendingStep::NotAvailable,
                agents: agents.clone(),
            };
            assert!(!report(DaemonStep::NotRunning).failed(), "{agents:?}");
            assert!(
                report(DaemonStep::Failed {
                    reason: "refused".to_string()
                })
                .failed()
            );
        }
    }

    /// Step (3) has one `agents` line per running session whose agent
    /// upgrade is pending, under the policy in force for this run: `--policy`
    /// over `[upgrades]`. Until the daemon can be asked, an `eager` session
    /// is reported as not asked, and nothing fails the command.
    #[test]
    #[serial_test::parallel(env)]
    fn apply_reports_each_pending_session_under_the_policy_in_force() {
        use ah_config_types::upgrades::AgentUpgradePolicy;
        let mut claude = sample_session();
        claude.id = "c".to_string();
        let mut codex = sample_session();
        codex.id = "x".to_string();
        codex.agent.agent.software = ah_domain_types::AgentSoftware::Codex;
        let mut idle = sample_session();
        idle.id = "z".to_string();
        let mut status = compose_status(&CurrentLookup::None, None, &[claude, codex, idle], &[]);
        let config = serde_json::json!({
            "upgrades": {"agent-policy": "eager", "agents": {"codex": {"policy": "new-sessions"}}}
        });
        let pending_upgrade = PendingAgentUpgrade {
            executable: PathBuf::from("/nix/store/new/bin/agent"),
            version: Some("2.0".to_string()),
        };
        let pending = std::collections::HashMap::from([
            ("c".to_string(), pending_upgrade.clone()),
            ("x".to_string(), pending_upgrade),
        ]);
        attach_agent_upgrades(
            &mut status,
            &ah_config_types::upgrades::UpgradesConfig::from_resolved(&config),
            &pending,
        );
        let policies = UpgradePolicies::from_resolved(&config);
        let lines = |run: Option<AgentUpgradePolicy>| {
            render_apply(&ApplyReport {
                daemon: DaemonStep::NotRunning,
                viewers: PendingStep::NotAvailable,
                agents: agents_step(&status, &policies, run),
            })
            .lines()
            .filter(|line| line.starts_with("agents\t"))
            .map(str::to_string)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            lines(None),
            [
                "agents\tc\tclaude\teager: not asked (not available in this build)",
                "agents\tx\tcodex\tkept (new-sessions)",
            ],
            "the configured policy, per agent; a session with nothing pending has no line"
        );
        assert_eq!(
            lines(Some(AgentUpgradePolicy::NewSessions)),
            [
                "agents\tc\tclaude\tkept (new-sessions)",
                "agents\tx\tcodex\tkept (new-sessions)",
            ],
            "--policy new-sessions over the configured eager"
        );
        assert_eq!(
            lines(Some(AgentUpgradePolicy::Eager)),
            [
                "agents\tc\tclaude\teager: not asked (not available in this build)",
                "agents\tx\tcodex\teager: not asked (not available in this build)",
            ],
            "--policy eager over the configured new-sessions"
        );
        let unreadable = UpgradePolicies::from_resolved(
            &serde_json::json!({"upgrades": {"agent-policy": "sometimes"}}),
        );
        let step = agents_step(&status, &unreadable, None);
        assert!(
            render_apply(&ApplyReport {
                daemon: DaemonStep::NotRunning,
                viewers: PendingStep::NotAvailable,
                agents: step.clone(),
            })
            .contains("agents\tc\tclaude\tnot asked (policy unreadable: "),
            "{step:?}"
        );
        // The JSON names the policy in force for each session and where it
        // came from.
        assert_eq!(
            serde_json::to_value(agents_step(&status, &policies, None)).unwrap(),
            serde_json::json!({
                "outcome": "planned",
                "sessions": [
                    {"session_id": "c", "agent": "claude", "action": "ask",
                     "policy": "eager", "policy_source": "config"},
                    {"session_id": "x", "agent": "codex", "action": "kept",
                     "policy": "new-sessions", "policy_source": "config"},
                ]
            })
        );
        assert_eq!(
            serde_json::to_value(agents_step(
                &status,
                &policies,
                Some(AgentUpgradePolicy::NewSessions)
            ))
            .unwrap()["sessions"][0],
            serde_json::json!({"session_id": "c", "agent": "claude", "action": "kept",
                               "policy": "new-sessions", "policy_source": "flag"})
        );
        let unreadable_entry = serde_json::to_value(agents_step(&status, &unreadable, None))
            .unwrap()["sessions"][0]
            .clone();
        assert_eq!(
            unreadable_entry["action"], "policy_unreadable",
            "{unreadable_entry}"
        );
        assert_eq!(
            unreadable_entry["policy_source"], "config",
            "{unreadable_entry}"
        );
        assert!(
            unreadable_entry.get("policy").is_none(),
            "{unreadable_entry}"
        );

        status.sessions_unreadable = Some("refused".to_string());
        assert_eq!(
            agents_step(&status, &policies, Some(AgentUpgradePolicy::Eager)),
            AgentsStep::SessionsUnreadable {
                reason: "refused".to_string()
            }
        );
        status.sessions_unreadable = None;
        status.sessions.retain(|session| session.agent_upgrade.is_none());
        assert_eq!(
            render_agents(&agents_step(&status, &policies, None)),
            "agents\tno agent upgrade pending\n"
        );
    }
    use crate::session_cmd::tests::sample_session;

    fn runner_reference(session_id: &str, root: &Path) -> LiveReference {
        let mut reference = LiveReference::immutable_package_root_with_gc_root(
            format!("runner-{session_id}"),
            LiveReferenceKind::Runner,
            Some(4242),
            "package",
            root,
            None,
        );
        reference.metadata.insert("session_id".to_string(), session_id.to_string());
        reference
    }

    fn pid_file(version: &str) -> DaemonPidFile {
        serde_json::from_value(serde_json::json!({
            "pid": 77,
            "version": version,
            "started_at": "2026-11-05T00:00:00Z",
            "control_sock": "/run/ah.sock",
        }))
        .unwrap()
    }

    /// Without an installed version nothing is behind, a session no runner
    /// reference names has no runner build, and only `running` sessions are
    /// listed; the agent version is the reported one, never the `latest`
    /// stand-in.
    #[test]
    #[serial_test::parallel(env)]
    fn sessions_without_an_installed_version_or_a_runner_reference_read_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut reported = sample_session();
        reported.id = "reported".to_string();
        reported.agent.agent.version = "2.1.312".to_string();
        let mut unpinned = sample_session();
        unpinned.id = "unpinned".to_string();
        let mut paused = sample_session();
        paused.id = "paused".to_string();
        paused.status = SessionStatus::Paused;
        let sessions = [reported, unpinned, paused];
        let runners = [runner_reference("reported", &root)];
        let daemon = pid_file(&format!("1.0|bin:{}/bin/ah:1:2:3:4:5", root.display()));

        let status = compose_status(&CurrentLookup::None, Some(&daemon), &sessions, &runners);
        assert_eq!(status.installed, None);
        let daemon = status.daemon.as_ref().unwrap();
        assert_eq!(daemon.build, BuildState::Unknown);
        assert_eq!(daemon.executable, Some(root.join("bin/ah")));
        let ids: Vec<&str> = status.sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, ["reported", "unpinned"]);
        assert_eq!(status.sessions[0].agent_version.as_deref(), Some("2.1.312"));
        assert_eq!(status.sessions[0].runner_build, BuildState::Unknown);
        assert_eq!(status.sessions[1].agent_version, None);
        assert_eq!(status.sessions[1].runner, None);

        let text = render_status(&status);
        assert_eq!(
            text,
            format!(
                "installed\tnone (no activation store governs this daemon)\n\
                 daemon\tpid 77\t{}\tunknown\n\
                 reported\tclaude 2.1.312\t{}\tunknown\t-\t-\n\
                 unpinned\tclaude\t-\tunknown\t-\t-\n",
                root.join("bin/ah").display(),
                root.display()
            )
        );
    }

    /// Against an installed version, a session no runner reference names
    /// still reads `unknown`, not `runner behind`; an identity without an
    /// executable leaves the daemon `unknown`; an unreadable store says why.
    #[test]
    #[serial_test::parallel(env)]
    fn an_installed_version_judges_only_the_builds_something_names() {
        let dir = tempfile::tempdir().unwrap();
        let installed = CurrentBuild::from_root(dir.path()).unwrap();
        let mut unpinned = sample_session();
        unpinned.id = "unpinned".to_string();

        let status = compose_status(
            &CurrentLookup::Current(installed.clone()),
            Some(&pid_file("bare-version")),
            &[unpinned],
            &[],
        );
        assert_eq!(status.installed.as_ref().unwrap().root, installed.root());
        assert_eq!(status.daemon.as_ref().unwrap().build, BuildState::Unknown);
        assert_eq!(status.sessions[0].runner_build, BuildState::Unknown);

        let status = compose_status(
            &CurrentLookup::Unreadable("current.json: bad".to_string()),
            None,
            &[],
            &[],
        );
        assert_eq!(
            render_status(&status),
            "installed\tunreadable (current.json: bad)\ndaemon\tnot running\n"
        );
    }

    /// Against an installed version, a daemon or runner under its root reads
    /// `current` and one elsewhere `behind`, printed `runner behind` for a
    /// session.
    #[test]
    #[serial_test::parallel(env)]
    fn builds_under_the_installed_root_are_current_and_others_behind() {
        let installed_dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let installed = CurrentBuild::from_root(installed_dir.path()).unwrap();
        let other = other_dir.path().canonicalize().unwrap();
        let mut current = sample_session();
        current.id = "current".to_string();
        let mut behind = sample_session();
        behind.id = "behind".to_string();
        let runners = [
            runner_reference("current", installed.root()),
            runner_reference("behind", &other),
        ];
        let daemon = pid_file(&format!(
            "1.0|bin:{}/bin/ah:1:2:3:4:5",
            installed.root().display()
        ));

        let status = compose_status(
            &CurrentLookup::Current(installed.clone()),
            Some(&daemon),
            &[current, behind],
            &runners,
        );
        assert_eq!(status.daemon.as_ref().unwrap().build, BuildState::Current);
        assert_eq!(status.sessions[0].runner_build, BuildState::Current);
        assert_eq!(status.sessions[1].runner_build, BuildState::Behind);
        assert_eq!(
            render_status(&status),
            format!(
                "installed\t{root}\n\
                 daemon\tpid 77\t{root}/bin/ah\tcurrent\n\
                 current\tclaude\t{root}\tcurrent\t-\t-\n\
                 behind\tclaude\t{other}\trunner behind\t-\t-\n",
                root = installed.root().display(),
                other = other.display()
            )
        );

        let daemon = pid_file(&format!("1.0|bin:{}/bin/ah:1:2:3:4:5", other.display()));
        let status = compose_status(&CurrentLookup::Current(installed), Some(&daemon), &[], &[]);
        assert_eq!(status.daemon.unwrap().build, BuildState::Behind);
    }

    /// When two live references name one session, the newer one is the
    /// session's runner, whichever sorts first by reference id (the order the
    /// store lists them in).
    #[test]
    #[serial_test::parallel(env)]
    fn the_newest_of_two_references_to_one_session_is_its_runner() {
        let old_dir = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        let mut older = runner_reference("s", old_dir.path());
        older.reference_id = "runner-s-10234".to_string();
        older.created_at_unix_seconds = 100;
        let mut newer = runner_reference("s", new_dir.path());
        newer.reference_id = "runner-s-9876".to_string();
        newer.created_at_unix_seconds = 200;
        let runners = [older, newer];
        assert_eq!(
            runner_of(&runners, "s").map(|reference| reference.reference_id.as_str()),
            Some("runner-s-9876")
        );
        assert!(runner_of(&runners, "other").is_none());
    }

    /// The store's references are read without opening it: nothing is created
    /// in it, a file that does not parse is named and skipped, a reference of
    /// another kind or to an exited process is left out, and a store without
    /// a reference directory has none.
    #[test]
    #[serial_test::parallel(env)]
    fn runner_references_are_read_without_writing_the_store() {
        let store = tempfile::tempdir().unwrap();
        assert_eq!(runner_references_in(store.path()), (Vec::new(), None));
        assert_eq!(
            std::fs::read_dir(store.path()).unwrap().count(),
            0,
            "reading creates nothing in the store"
        );

        let dir = store.path().join(ah_activation_store::LIVE_REFERENCES);
        std::fs::create_dir(&dir).unwrap();
        let mut live = runner_reference("live", store.path());
        live.pid = Some(std::process::id());
        let mut exited = runner_reference("exited", store.path());
        let mut child = std::process::Command::new("true").spawn().unwrap();
        exited.pid = Some(child.id());
        child.wait().unwrap();
        let mut daemon = runner_reference("daemon", store.path());
        daemon.kind = LiveReferenceKind::Daemon;
        daemon.pid = Some(std::process::id());
        for reference in [&live, &exited, &daemon] {
            std::fs::write(
                dir.join(format!("{}.json", reference.reference_id)),
                serde_json::to_vec(reference).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(dir.join("broken.json"), b"{").unwrap();

        let (references, unreadable) = runner_references_in(store.path());
        assert_eq!(references, vec![live]);
        let unreadable = unreadable.unwrap();
        assert!(unreadable.contains("broken.json"), "{unreadable}");
        assert_eq!(
            std::fs::read_dir(store.path()).unwrap().count(),
            1,
            "reading takes no lock file"
        );
    }

    /// The daemon's `runner behind` is `ah upgrade status`'s judgement: a
    /// session whose newest reference names another root is behind, one under
    /// the installed root or whose newer reference is current is not, and
    /// without an installed version none is.
    #[test]
    #[serial_test::parallel(env)]
    fn sessions_with_runner_behind_are_the_ones_status_prints_behind() {
        let installed_dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let installed = CurrentBuild::from_root(installed_dir.path()).unwrap();
        let other = other_dir.path().canonicalize().unwrap();
        let mut moved_old = runner_reference("moved", &other);
        moved_old.created_at_unix_seconds = 100;
        let mut moved_new = runner_reference("moved", installed.root());
        moved_new.created_at_unix_seconds = 200;
        let runners = [
            runner_reference("behind", &other),
            runner_reference("current", installed.root()),
            moved_old,
            moved_new,
        ];

        let lookup = CurrentLookup::Current(installed);
        assert_eq!(
            sessions_with_runner_behind(&lookup, &runners),
            HashSet::from(["behind".to_string()])
        );
        let mut sessions = Vec::new();
        for id in ["behind", "current", "moved"] {
            let mut session = sample_session();
            session.id = id.to_string();
            sessions.push(session);
        }
        let printed_behind: HashSet<String> = compose_status(&lookup, None, &sessions, &runners)
            .sessions
            .into_iter()
            .filter(|session| session.runner_build == BuildState::Behind)
            .map(|session| session.session_id)
            .collect();
        assert_eq!(
            printed_behind,
            sessions_with_runner_behind(&lookup, &runners)
        );

        assert!(sessions_with_runner_behind(&CurrentLookup::None, &runners).is_empty());
        assert!(
            sessions_with_runner_behind(&CurrentLookup::Unreadable("bad".to_string()), &runners)
                .is_empty()
        );

        // The daemon's marks keep the last judgment through a pointer that
        // cannot be read, and drop it once there is no installed version.
        let mut marks = RunnerBehindMarks::default();
        assert_eq!(marks.judge(&lookup, &runners), printed_behind);
        assert!(
            !printed_behind.is_empty(),
            "the fixture has a session behind"
        );
        assert_eq!(
            marks.judge(
                &CurrentLookup::Unreadable("switching".to_string()),
                &runners
            ),
            printed_behind,
            "an unreadable pointer is not a judgment"
        );
        assert!(marks.judge(&CurrentLookup::None, &runners).is_empty());
        assert!(
            marks
                .judge(
                    &CurrentLookup::Unreadable("switching".to_string()),
                    &runners
                )
                .is_empty(),
            "what is kept is the last judgment, which found none"
        );
    }

    /// `apply`'s daemon step hands over a daemon that is `behind`, or
    /// `unknown` while there is an installed version, and leaves a `current`
    /// one; with no daemon or no installed version there is nothing to do,
    /// and an unreadable pointer fails the step.
    #[test]
    #[serial_test::parallel(env)]
    fn apply_hands_over_only_a_daemon_that_is_not_on_the_installed_version() {
        let installed_dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let installed = CurrentBuild::from_root(installed_dir.path()).unwrap();
        let other = other_dir.path().canonicalize().unwrap();
        let lookup = CurrentLookup::Current(installed.clone());
        let on = |root: &Path| pid_file(&format!("1.0|bin:{}/bin/ah:1:2:3:4:5", root.display()));

        assert_eq!(
            plan_daemon_step(&lookup, Some(&on(installed.root()))),
            DaemonPlan::Done(DaemonStep::Current { pid: 77 })
        );
        assert_eq!(
            plan_daemon_step(&lookup, Some(&on(&other))),
            DaemonPlan::HandOver { pid: 77 }
        );
        assert_eq!(
            plan_daemon_step(&lookup, Some(&pid_file("bare-version"))),
            DaemonPlan::HandOver { pid: 77 }
        );
        assert_eq!(
            plan_daemon_step(&lookup, None),
            DaemonPlan::Done(DaemonStep::NotRunning)
        );
        assert_eq!(
            plan_daemon_step(&CurrentLookup::None, Some(&on(&other))),
            DaemonPlan::Done(DaemonStep::NoInstalledVersion)
        );
        let DaemonPlan::Done(step) = plan_daemon_step(
            &CurrentLookup::Unreadable("current.json: bad".to_string()),
            Some(&on(&other)),
        ) else {
            panic!("an unreadable pointer hands nothing over");
        };
        assert!(step.failed(), "{step:?}");
    }

    /// The `apply` lines: the daemon step's outcome, then the steps this build
    /// cannot run yet; a pointer without a recorded pin says so.
    #[test]
    #[serial_test::parallel(env)]
    fn apply_prints_the_daemon_step_and_the_steps_not_available() {
        let report = |daemon| ApplyReport {
            daemon,
            viewers: PendingStep::NotAvailable,
            agents: AgentsStep::Planned {
                sessions: Vec::new(),
            },
        };
        assert_eq!(
            render_apply(&report(DaemonStep::HandedOver {
                from_pid: 7,
                to_pid: 8,
                root: PathBuf::from("/nix/store/new"),
                runtime_pin_recorded: true,
            })),
            "daemon\thanded over to /nix/store/new (pid 7 -> 8)\n\
             viewers\tnot available in this build\n\
             agents\tno agent upgrade pending\n"
        );
        let unpinned = render_apply(&report(DaemonStep::HandedOver {
            from_pid: 7,
            to_pid: 9,
            root: PathBuf::from("/nix/store/new"),
            runtime_pin_recorded: false,
        }));
        assert!(
            unpinned.starts_with(
                "daemon\thanded over to /nix/store/new (pid 7 -> 9); the current pointer \
                 records no runtime pin, so none was set\n"
            ),
            "{unpinned}"
        );
        assert!(
            render_apply(&report(DaemonStep::Failed {
                reason: "refused".to_string()
            }))
            .starts_with("daemon\tfailed (refused)\n")
        );
        let json = serde_json::to_value(report(DaemonStep::Current { pid: 3 })).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "daemon": {"outcome": "current", "pid": 3},
                "viewers": "not_available",
                "agents": {"outcome": "planned", "sessions": []},
            })
        );
    }

    /// Each session's policy is the one `[upgrades]` gives its agent, its
    /// pending upgrade is printed `pending agent <from>→<to>` with `?` for a
    /// version not known, and a policy that cannot be read is reported once
    /// on a `policy` line.
    #[test]
    #[serial_test::parallel(env)]
    fn sessions_carry_their_policy_and_pending_agent_upgrade() {
        let mut claude = sample_session();
        claude.id = "c".to_string();
        claude.agent.agent.version = "2.1.312".to_string();
        let mut codex = sample_session();
        codex.id = "x".to_string();
        codex.agent.agent.software = ah_domain_types::AgentSoftware::Codex;
        let mut status = compose_status(&CurrentLookup::None, None, &[claude, codex], &[]);
        let upgrades =
            ah_config_types::upgrades::UpgradesConfig::from_resolved(&serde_json::json!({
                "upgrades": {"agent-policy": "eager", "agents": {"codex": {"policy": "never"}}}
            }));
        let pending = std::collections::HashMap::from([(
            "c".to_string(),
            PendingAgentUpgrade {
                executable: PathBuf::from("/nix/store/new-claude/bin/claude"),
                version: Some("2.1.320".to_string()),
            },
        )]);
        attach_agent_upgrades(&mut status, &upgrades, &pending);
        assert_eq!(
            status.sessions[0].policy,
            Some(ah_config_types::upgrades::AgentUpgradePolicy::Eager)
        );
        assert_eq!(status.sessions[1].policy, None);
        let text = render_status(&status);
        assert!(
            text.contains("c\tclaude 2.1.312\t-\tunknown\teager\tpending agent 2.1.312→2.1.320\n"),
            "{text}"
        );
        assert!(text.contains("x\tcodex\t-\tunknown\t-\t-\n"), "{text}");
        assert!(
            text.ends_with("policy\tunreadable (upgrades.agents.codex.policy: `never` is not an agent upgrade policy; use `new-sessions` or `eager`)\n"),
            "{text}"
        );

        status.sessions[1].agent_upgrade = Some(PendingAgentUpgrade {
            executable: PathBuf::from("/usr/bin/codex"),
            version: None,
        });
        assert_eq!(
            agent_upgrade_label(&status.sessions[1]).as_deref(),
            Some("pending agent ?→?")
        );
    }

    /// The daemon reads `[upgrades]` for the sessions its recheck found
    /// pending, by the agent its own session row names: `eager` (by default
    /// or per agent) makes one due, `new-sessions` does not, a configuration
    /// it cannot read makes none due and is reported (never read as a default
    /// that restarts agents), and an agent file that names another agent
    /// does not pick that agent's policy.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_daemon_reads_the_upgrades_policy_for_pending_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let old_socket_dir = std::env::var_os("AH_SOCKET_DIR");
        // This test is serial over `env`.
        std::env::set_var("AH_SOCKET_DIR", dir.path());
        std::fs::create_dir_all(ah_core::task_manager_wire::runner_manifests_dir()).unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let old = dir.path().join("agent-old");
        let new = dir.path().join("agent-new");
        ah_test_process_tree::write_executable(&old, "#!/bin/sh\n").unwrap();
        ah_test_process_tree::write_executable(&new, "#!/bin/sh\n# newer\n").unwrap();
        // `s-claude`'s record names codex: a forgery by its agent.
        let mut ids = Vec::new();
        for (session, recorded) in [
            ("s-codex", ah_domain_types::AgentSoftware::Codex),
            ("s-claude", ah_domain_types::AgentSoftware::Codex),
        ] {
            let session_bin = bin.join(session);
            std::fs::create_dir_all(&session_bin).unwrap();
            let link = session_bin.join("codex");
            std::os::unix::fs::symlink(&old, &link).unwrap();
            ah_agents::agent_record::AgentRecord::resolve_spawned(
                recorded,
                ah_agents::agent_record::ResolutionInputs {
                    override_value: None,
                    home: None,
                    path: Some(session_bin.into_os_string()),
                },
                Some(&link),
                None,
            )
            .unwrap()
            .write(&ah_core::task_manager_wire::runner_agent_file(session))
            .unwrap();
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&new, &link).unwrap();
            ids.push(session.to_string());
        }
        let mut recheck = AgentRecheck::default();
        recheck.pending(&ids, Some(Path::new("/v1")), std::time::Instant::now());

        let agent_of = |session: &str| session.strip_prefix("s-").map(str::to_string);
        let due = |value: serde_json::Value| {
            recheck.eager_pending(&UpgradePolicies::from_resolved(&value), &agent_of)
        };
        let (none, unreadable) = due(serde_json::json!({}));
        assert!(
            none.is_empty() && unreadable.is_empty(),
            "new-sessions by default"
        );
        let (all, _) = due(serde_json::json!({"upgrades": {"agent-policy": "eager"}}));
        assert_eq!(all, ["s-claude", "s-codex"]);
        let (one, _) = due(serde_json::json!({
            "upgrades": {"agent-policy": "eager", "agents": {"codex": {"policy": "new-sessions"}}}
        }));
        assert_eq!(
            one,
            ["s-claude"],
            "a per-agent policy overrides the default"
        );
        let (forged, _) = due(serde_json::json!({
            "upgrades": {"agents": {"codex": {"policy": "eager"}}}
        }));
        assert_eq!(
            forged,
            ["s-codex"],
            "the record's own agent name picks no policy"
        );
        let (none, unreadable) = due(serde_json::json!({"upgrades": {"agent-policy": "evry"}}));
        assert!(none.is_empty(), "an unreadable policy restarts nothing");
        assert_eq!(unreadable.len(), 1, "and is reported once: {unreadable:?}");

        match old_socket_dir {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }
    }

    /// The daemon's recheck marks a session whose agent file names a file a
    /// new launch would no longer run, runs nothing to tell (the agents on
    /// the recorded `PATH` leave a mark when run), keeps its judgement for
    /// the interval, and judges again once the interval passes or the
    /// installed version changes.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_daemons_agent_recheck_runs_nothing_and_rechecks_on_schedule() {
        let dir = tempfile::tempdir().unwrap();
        let old_socket_dir = std::env::var_os("AH_SOCKET_DIR");
        // This test is serial over `env`.
        std::env::set_var("AH_SOCKET_DIR", dir.path());
        let runners = ah_core::task_manager_wire::runner_manifests_dir();
        std::fs::create_dir_all(&runners).unwrap();

        let mark = dir.path().join("ran");
        let body = format!("#!/bin/sh\necho ran >> '{}'\n", mark.display());
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let old = dir.path().join("codex-old");
        let new = dir.path().join("codex-new");
        ah_test_process_tree::write_executable(&old, &body).unwrap();
        ah_test_process_tree::write_executable(&new, format!("{body}# newer\n")).unwrap();
        let link = bin.join("codex");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        // Recorded as a runner that spawned it does, without the ranked
        // resolution (which runs the candidates).
        let record = ah_agents::agent_record::AgentRecord::resolve_spawned(
            ah_domain_types::AgentSoftware::Codex,
            ah_agents::agent_record::ResolutionInputs {
                override_value: None,
                home: None,
                path: Some(bin.clone().into_os_string()),
            },
            Some(&link),
            None,
        )
        .unwrap();
        record.write(&ah_core::task_manager_wire::runner_agent_file("s")).unwrap();

        let ids = ["s".to_string(), "unrecorded".to_string()];
        let start = std::time::Instant::now();
        let mut recheck = AgentRecheck::default();
        assert!(recheck.pending(&ids, Some(Path::new("/v1")), start).is_empty());

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&new, &link).unwrap();
        let soon = start + std::time::Duration::from_secs(60);
        assert!(
            recheck.pending(&ids, Some(Path::new("/v1")), soon).is_empty(),
            "kept for the interval"
        );
        assert_eq!(
            recheck.pending(&ids, Some(Path::new("/v2")), soon),
            HashSet::from(["s".to_string()]),
            "a new installed version rechecks"
        );
        // Judged pending, then the link goes back: the judgement holds for
        // the interval, and the recheck after it sees the recorded file again.
        let mut later = AgentRecheck::default();
        assert_eq!(
            later.pending(&ids, Some(Path::new("/v1")), start),
            HashSet::from(["s".to_string()])
        );
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&old, &link).unwrap();
        assert_eq!(
            later.pending(&ids, Some(Path::new("/v1")), soon),
            HashSet::from(["s".to_string()]),
            "kept for the interval"
        );
        assert!(
            later
                .pending(&ids, Some(Path::new("/v1")), start + AGENT_RECHECK_INTERVAL)
                .is_empty(),
            "judged again once the interval passed"
        );
        assert!(!mark.exists(), "the recheck ran nothing");

        match old_socket_dir {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }
    }

    /// A session another read is judging is not judged again until that
    /// judgement is stored, so a judgement that hangs holds one thread, not
    /// one per read. It reads unmarked meanwhile if it was never judged, and
    /// by its last judgement if that is only due again (the interval passed,
    /// or another version was installed): a recheck under way is no
    /// judgement that the upgrade went away.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_being_judged_is_not_judged_twice() {
        let ids = ["s".to_string()];
        let now = std::time::Instant::now();
        let mut recheck = AgentRecheck::default();
        let (pending, stale) = recheck.split(&ids, None, now);
        assert!(pending.is_empty());
        assert_eq!(stale, ids);
        let (pending, stale) = recheck.split(&ids, None, now);
        assert!(pending.is_empty() && stale.is_empty(), "already in flight");
        recheck.store(vec![("s".to_string(), true)], None, now);
        let (pending, stale) = recheck.split(&ids, None, now);
        assert_eq!(pending, HashSet::from(["s".to_string()]));
        assert!(stale.is_empty());

        for (installed, at, why) in [
            (None, now + AGENT_RECHECK_INTERVAL, "the interval passed"),
            (Some(Path::new("/v2")), now, "another version was installed"),
        ] {
            let mut recheck = AgentRecheck::default();
            recheck.store(vec![("s".to_string(), true)], None, now);
            let (pending, stale) = recheck.split(&ids, installed, at);
            assert_eq!(stale, ids, "{why}: rechecked");
            assert_eq!(
                pending,
                HashSet::from(["s".to_string()]),
                "{why}: stands meanwhile"
            );
            let (pending, stale) = recheck.split(&ids, installed, at);
            assert!(stale.is_empty(), "{why}: not judged twice");
            assert_eq!(
                pending,
                HashSet::from(["s".to_string()]),
                "{why}: still stands"
            );
            recheck.store(vec![("s".to_string(), false)], installed, at);
            let (pending, stale) = recheck.split(&ids, installed, at);
            assert!(
                pending.is_empty() && stale.is_empty(),
                "{why}: the new judgement holds"
            );
        }
        // A judgement is forgotten after a few intervals.
        let mut recheck = AgentRecheck::default();
        recheck.store(vec![("s".to_string(), true)], None, now);
        let (pending, _) = recheck.split(&ids, None, now + AGENT_RECHECK_KEEP);
        assert!(pending.is_empty(), "forgotten");
    }

    /// A source that could not be read is printed after the sessions.
    #[test]
    #[serial_test::parallel(env)]
    fn unreadable_sources_are_reported_not_fatal() {
        let status = UpgradeStatus {
            sessions_unreadable: Some("refused".to_string()),
            runners_unreadable: Some("broken.json: eof".to_string()),
            ..compose_status(&CurrentLookup::None, Some(&pid_file("bare")), &[], &[])
        };
        assert_eq!(
            render_status(&status),
            "installed\tnone (no activation store governs this daemon)\n\
             daemon\tpid 77\t-\tunknown\n\
             sessions\tunreadable (refused)\n\
             runners\tunreadable (broken.json: eof)\n"
        );
    }

    /// A preparation the runner aborted is printed `failed (<reason>)`, in front
    /// of the pending upgrade it did not carry out; the session that has not
    /// failed prints as before.
    #[test]
    fn a_failed_preparation_is_printed_before_the_pending_upgrade() {
        let mut failed = sample_session();
        failed.id = "a".to_string();
        failed.status = SessionStatus::Running;
        failed.activity.agent_upgrade_failed = Some("composer-not-cleared".to_string());
        let mut other = sample_session();
        other.id = "b".to_string();
        other.status = SessionStatus::Running;
        let mut status = compose_status(&CurrentLookup::None, None, &[failed, other], &[]);
        assert_eq!(
            status.sessions[0].agent_upgrade_failed.as_deref(),
            Some("composer-not-cleared")
        );
        assert_eq!(status.sessions[1].agent_upgrade_failed, None);
        let pending = PendingAgentUpgrade {
            executable: PathBuf::from("/new/claude"),
            version: Some("2.1.320".to_string()),
        };
        status.sessions[0].agent_upgrade = Some(pending.clone());
        status.sessions[1].agent_upgrade = Some(pending);
        assert_eq!(
            agent_upgrade_label(&status.sessions[0]).as_deref(),
            Some("failed (composer-not-cleared)")
        );
        assert!(
            agent_upgrade_label(&status.sessions[1]).unwrap().starts_with("pending agent"),
            "a session that did not fail still reads pending"
        );
        let text = render_status(&status);
        assert!(
            text.lines()
                .any(|line| line.starts_with("a\t")
                    && line.ends_with("\tfailed (composer-not-cleared)")),
            "{text}"
        );
    }

    /// The request the daemon notes names the build of the launcher it sends
    /// (`<root>/bin/ah`), and what it could read of the session's current one.
    #[test]
    fn the_noted_request_names_the_builds_of_both_runners() {
        let request = transition_request(
            "/new/claude",
            "/nix/store/new-ah/bin/ah",
            Some(Path::new("/old/claude")),
            Some(Path::new("/nix/store/old-ah")),
        );
        assert_eq!(request.target_agent, "/new/claude");
        assert_eq!(request.target_runner, "/nix/store/new-ah/bin/ah");
        assert_eq!(
            request.from_agent_executable.as_deref(),
            Some("/old/claude")
        );
        assert_eq!(request.from_runner.as_deref(), Some("/nix/store/old-ah"));
        assert_eq!(request.to_runner.as_deref(), Some("/nix/store/new-ah"));
        // A request that names no launcher moves no runner build.
        let none = transition_request("/new/claude", "", None, None);
        assert_eq!(none.to_runner, None);
        assert_eq!(none.from_runner, None);
    }
}
