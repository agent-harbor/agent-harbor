// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fresh-spawn Manager mechanism (`specs/Manager-Agent.md` § The seed,
//! "the fresh spawn host"; § How a Manager Session Is Made, option A): every
//! evaluation launches a new session of the Manager's agent whose prompt is
//! the whole seed and then the event part. Any agent that takes a prompt can
//! run it, so it is built for every agent, as the last mechanism each one
//! declares.
//!
//! A session is an ordinary task, launched in process through admission as
//! `POST /api/v1/tasks` launches one (the pattern of
//! [`crate::conversation_dispatch`]): caller `manager`, no repository, the
//! Manager's agent and model, the task label `ah.manager.role = evaluation`,
//! and a fixed working directory without git, so the agent's own start-up
//! adds the same context ahead of the seed every time (§ option A,
//! "Prefix"). Ending one cancels its task; its events and status are the
//! server's session store's.
//!
//! [`install`] builds the Manager over this mechanism when the server
//! starts, for a server configured with a Manager agent
//! ([`ServerConfig::manager_agent`](crate::config::ServerConfig::manager_agent))
//! and where its sessions are made from
//! ([`ServerConfig::manager_spawn`](crate::config::ServerConfig::manager_spawn)).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::agent_selection::ManagerAgentChoice;
use ah_domain_types::{AcpLaunchCommand, AgentSoftware, AgentUiStyle};
use ah_local_db::{TeamContext, TenantContext, TenantId};
use ah_manager_agent::mechanism::{ManagerAgent, Mechanism};
use ah_manager_agent::spawn::{ManagerContextSource, ManagerSpawn};
use ah_rest_api_contract::{
    FilterQuery, LaunchCaller, LaunchCallerKind, SessionEvent, SessionStatus,
};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::admission::TaskLaunchOrigin;
use crate::config::DeploymentMode;
use crate::evaluation_scheduler::ManagerEvaluationSetup;
use crate::manager_acp_launch::ManagerAcpAgentKind;
use crate::manager_session::{
    EVALUATION_ROLE, FEED_ROLE, MANAGER_ROLE_LABEL, ManagerMechanisms, ManagerSessionHost,
    SessionSpawnManagerLlm,
};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Where the server's Manager sessions are made from.
#[derive(Debug, Clone)]
pub struct ManagerSpawnConfig {
    /// The workspace the seed is read from, with the journal's settings and
    /// the role prompt.
    pub seed: Arc<ManagerContextSource>,
    /// The fixed directory each fresh-spawn session runs in, outside any git
    /// repository. The proxy-fed baseline's sessions run there too: Claude
    /// Code keeps a conversation under its working directory, so its feeds
    /// and forks must share one.
    pub workdir: PathBuf,
    /// The directory the proxy-fed baseline keeps each conversation's
    /// feed-stage state under (`<feed_state>/<conversation>`), absolute.
    pub feed_state: PathBuf,
}

/// How many times an end is tried before it is given up and logged.
const END_ATTEMPTS: u32 = 3;

/// How long the first retry of a failed end waits; each later one doubles it.
const END_RETRY: Duration = Duration::from_secs(1);

/// The git repository `dir` would be inside, if any. The nearest existing
/// ancestor of `dir` (itself included) is resolved through links first, so
/// a link into a repository is caught, and a `.git` entry of any kind
/// counts: a directory, the file a worktree or a submodule has, or a link,
/// even a broken one. Nothing below that ancestor exists yet, so nothing
/// there can hold one. `dir` must be absolute.
pub fn repository_containing(dir: &Path) -> std::io::Result<Option<PathBuf>> {
    let existing = dir.ancestors().find(|ancestor| ancestor.exists()).unwrap_or(dir);
    let resolved = dunce::canonicalize(existing)?;
    Ok(resolved
        .ancestors()
        .find(|ancestor| ancestor.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf))
}

/// Refuse `dir` as the Manager's directory when it is inside a repository.
fn refuse_inside_repository(dir: &Path) -> anyhow::Result<()> {
    let repository = repository_containing(dir).map_err(|error| {
        anyhow::anyhow!(
            "cannot resolve the Manager's directory {}: {error}",
            dir.display()
        )
    })?;
    if let Some(repository) = repository {
        anyhow::bail!(
            "the Manager's directory {} is inside the git repository {}; its sessions must run \
             outside one, so the agent adds no repository status ahead of the seed",
            dir.display(),
            repository.display()
        );
    }
    Ok(())
}

/// The working directory a launch's `managerFeed` launch configuration
/// names, if it names one.
fn launch_workdir(settings: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let settings: std::collections::HashMap<String, serde_json::Value> =
        settings.clone().into_iter().collect();
    ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(&settings)
        .ok()
        .flatten()?
        .workdir()
        .map(|dir| dir.to_string_lossy().into_owned())
}

/// The fresh-spawn mechanism for one Manager agent and model.
pub struct FreshSpawnHost {
    state: AppState,
    choice: ManagerAgentChoice,
    /// The fixed directory every session runs in, absolute and resolved.
    workdir: String,
}

impl FreshSpawnHost {
    /// The mechanism launching `choice`'s agent and model in `workdir`, which
    /// it creates when missing. `workdir` must be absolute and outside any
    /// git repository: inside one the agent would add the repository's
    /// changing status ahead of the seed. It is checked before it is
    /// created, so a refusal leaves nothing behind, and it must be a
    /// workspace path the server's execution settings allow, as every
    /// launch's is.
    pub fn new(
        state: AppState,
        choice: ManagerAgentChoice,
        workdir: &Path,
    ) -> anyhow::Result<Self> {
        if !workdir.is_absolute() {
            anyhow::bail!(
                "the Manager's directory {} is not an absolute path",
                workdir.display()
            );
        }
        refuse_inside_repository(workdir)?;
        std::fs::create_dir_all(workdir).map_err(|error| {
            anyhow::anyhow!(
                "cannot create the Manager's directory {}: {error}",
                workdir.display()
            )
        })?;
        let resolved = dunce::canonicalize(workdir).map_err(|error| {
            anyhow::anyhow!(
                "cannot resolve the Manager's directory {}: {error}",
                workdir.display()
            )
        })?;
        let workdir = resolved
            .to_str()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "the Manager's directory {} is not valid UTF-8",
                    resolved.display()
                )
            })?
            .to_string();
        crate::handlers::tasks::validate_workspace_path(&workdir, &state.config.execution)
            .map_err(|error| {
                anyhow::anyhow!("the Manager's directory {workdir} is not allowed: {error}")
            })?;
        Ok(Self {
            state,
            choice,
            workdir,
        })
    }

    /// The task request of one Manager session: `prompt` for the Manager's
    /// agent and model, labelled with its Manager `role`, with `settings` on
    /// its agent entry when there are any.
    fn request(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> serde_json::Value {
        let mut agent = serde_json::json!({
            "agent": { "software": self.choice.agent },
            "model": self.choice.model.clone().unwrap_or_default(),
        });
        // A baseline launched from the command line runs in its launch's own
        // directory, which may be inside a git repository: its launch
        // configuration keeps Claude Code's git status out of the prefix
        // (`specs/Manager-Agent.md` § "The seed script", "Inside a git
        // repository"). Every other launch runs in the fixed directory.
        let workdir = launch_workdir(&settings).unwrap_or_else(|| self.workdir.clone());
        if !settings.is_empty() {
            agent["settings"] = serde_json::Value::Object(settings);
        }
        let mut request = serde_json::json!({
            "prompt": prompt,
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "agents": [agent],
            "labels": { MANAGER_ROLE_LABEL: role },
            "workspace_path": workdir,
            "working_copy_mode": "in_place",
        });
        // A sub-agent session of `parent`: the task handler records the
        // parentage and registers the event fan-out (`parentSessionId`).
        if let Some(parent) = parent {
            request["parentSessionId"] = parent.into();
        }
        request
    }

    /// Launch one Manager session as an ordinary task, under the launch
    /// caller `manager`, in the fixed directory: `prompt` for the Manager's
    /// agent and model, labelled with its Manager `role`, with `settings` on
    /// its agent entry. Returns its session id. The directory is checked
    /// again first: a repository made since the start (the Manager's own
    /// agent may run `git init` here) would change the prefix from this
    /// launch on. With `parent`, the session is a sub-agent session of it.
    pub(crate) async fn launch(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> anyhow::Result<String> {
        refuse_inside_repository(Path::new(&self.workdir))?;
        let tenant = Self::tenant()?;
        // The Manager acts for the organization, as a schedule does: on a
        // single-user deployment, the only one it is installed on, as its
        // local owner.
        let principal = AuthenticatedTenantPrincipal {
            user_id: None,
            role: Some("owner".to_string()),
        };
        let team = TeamContext::new(tenant.clone(), None);
        let body = serde_json::to_vec(&self.request(prompt, role, settings, parent))?;
        let origin = TaskLaunchOrigin {
            caller: LaunchCaller {
                kind: LaunchCallerKind::Manager,
                reference: Some(role.to_string()),
            },
            idempotency_key: None,
            schedule_timeout_secs: None,
            binding: None,
        };
        let (_, response) = crate::handlers::tasks::create_task_from_body(
            self.state.clone(),
            tenant,
            team,
            principal,
            &body,
            origin,
        )
        .await
        .map_err(|error| anyhow::anyhow!("the Manager's session was not launched: {error}"))?;
        response.session_ids.into_iter().next().ok_or_else(|| {
            anyhow::anyhow!("the Manager's task {} has no session", response.task_id)
        })
    }

    /// The organization the Manager serves: the default inbox's.
    fn tenant() -> anyhow::Result<TenantContext> {
        Ok(TenantContext::new(
            TenantId::new(ah_local_db::DEFAULT_TENANT_ID)
                .map_err(|error| anyhow::anyhow!("invalid default organization: {error}"))?,
        ))
    }

    /// Cancel `session`'s task once. The task is read from the database
    /// rather than kept since the spawn, so a session an earlier run spawned
    /// can be ended. `Ok(false)` when there is nothing to cancel.
    async fn cancel(&self, session: &str) -> anyhow::Result<bool> {
        let tenant = Self::tenant()?;
        let record = ah_local_db::SessionStore::for_database(self.state.db.as_ref(), &tenant)
            .get(session)
            .await?;
        let Some(task) = record.and_then(|record| record.task_id) else {
            return Ok(false);
        };
        crate::handlers::tasks::cancel_task_in_process(self.state.clone(), tenant, task)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(true)
    }

    /// The Manager sessions an earlier run left running: every session
    /// labelled as an evaluation, or as a proxy-fed baseline's start or
    /// feed, that has not ended.
    pub(crate) async fn leftover_sessions(&self) -> anyhow::Result<Vec<String>> {
        let all = FilterQuery {
            per_page: Some(0),
            ..FilterQuery::default()
        };
        Ok(self
            .state
            .session_store
            .list_sessions(&all)
            .await?
            .into_iter()
            .filter(|session| {
                matches!(
                    session.task.labels.get(MANAGER_ROLE_LABEL).map(String::as_str),
                    Some(EVALUATION_ROLE | FEED_ROLE)
                ) && !session.status.is_terminal()
            })
            .map(|session| session.id)
            .collect())
    }
}

#[async_trait]
impl ManagerSessionHost for FreshSpawnHost {
    async fn spawn(&self, spawn: &ManagerSpawn) -> anyhow::Result<String> {
        self.launch(
            spawn.prompt(),
            EVALUATION_ROLE,
            serde_json::Map::new(),
            None,
        )
        .await
    }

    /// Cancel the session's task, retrying a failed cancel: a session left
    /// running would outlive its evaluation's hold, and its turn end would
    /// be continued like any other session's.
    async fn end(&self, session: &str) {
        let mut wait = END_RETRY;
        for attempt in 1..=END_ATTEMPTS {
            match self.cancel(session).await {
                Ok(true) => return,
                Ok(false) => {
                    // A session recorded without a task (the ACP host's
                    // Manager sessions and forks) has nothing to cancel:
                    // its row is ended instead, so a leftover does not stay
                    // running forever.
                    tracing::info!(
                        session,
                        "a Manager session to end has no task; ending its row"
                    );
                    if let Err(error) = self
                        .state
                        .session_store
                        .publish_recorder_terminal_status(session, SessionStatus::Cancelled)
                        .await
                    {
                        tracing::warn!(session, %error, "could not end a Manager session's row");
                    }
                    return;
                }
                Err(error) if attempt < END_ATTEMPTS => {
                    tracing::info!(session, attempt, %error, "retrying the end of a Manager session");
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                Err(error) => {
                    tracing::warn!(session, %error, "could not end a Manager session");
                }
            }
        }
    }

    /// Deliver `prompt` to the session as the Manager, as any message is
    /// delivered to a session that ended its turn: pushed to its live agent,
    /// or resuming it when it went dormant.
    async fn continue_turn(&self, session: &str, prompt: &str) -> anyhow::Result<()> {
        let status = self
            .state
            .session_store
            .get_session(session)
            .await?
            .map(|record| record.session.status)
            .ok_or_else(|| anyhow::anyhow!("the Manager session {session} is gone"))?;
        if status.is_terminal() {
            anyhow::bail!("the Manager session {session} has ended ({status:?})");
        }
        crate::session_delivery::deliver_to_session(
            self.state.session_store.clone(),
            self.state.task_controller.clone(),
            None,
            session,
            status,
            prompt,
            ah_rest_api_contract::SessionDeliverer::Manager,
        )
        .await
        .map(|_| ())
        .map_err(|error| {
            anyhow::anyhow!("could not give the Manager session {session} its next turn: {error}")
        })
    }

    async fn events(&self, session: &str) -> anyhow::Result<Vec<SessionEvent>> {
        self.state.session_store.get_session_events(session).await
    }

    async fn status(&self, session: &str) -> anyhow::Result<Option<SessionStatus>> {
        Ok(self
            .state
            .session_store
            .get_session(session)
            .await?
            .map(|session| session.session.status))
    }

    async fn subscribe(&self, session: &str) -> Option<broadcast::Receiver<SessionEvent>> {
        self.state.session_store.subscribe_session_events(session).await
    }

    fn now_ms(&self) -> u64 {
        let now = self.state.cache_warmth.clock().now();
        u64::try_from(now.timestamp_millis()).unwrap_or_default()
    }
}

#[async_trait]
impl crate::manager_proxy_fed::ManagerLauncher for FreshSpawnHost {
    async fn launch(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> anyhow::Result<String> {
        FreshSpawnHost::launch(self, prompt, role, settings, parent).await
    }
}

/// `AH_MANAGER_MECHANISM`: `fresh-spawn` makes every agent's Manager use the
/// fresh spawn, even an agent that declares a more efficient mechanism first.
pub const MANAGER_MECHANISM_ENV: &str = "AH_MANAGER_MECHANISM";

/// Install the Manager over the fresh-spawn mechanism when the server
/// starts, unless one is installed already: for the agent and model
/// `manager.agent` and `manager.model` resolve to, made from
/// [`ServerConfig::manager_spawn`](crate::config::ServerConfig::manager_spawn).
/// Without an agent or that configuration nothing is installed, and the
/// evaluation scheduler reports why
/// ([`crate::evaluation_scheduler::evaluation_status`]); an error says why
/// the Manager could not be started.
///
/// Every evaluation session an earlier run left running is ended, since an
/// evaluation does not survive a restart: they are listed before the
/// Manager is installed, so no session of this run is among them.
pub async fn install(state: &AppState) -> anyhow::Result<()> {
    let config = &state.config;
    if config.manager_evaluation.get().is_some() {
        return Ok(());
    }
    let (Some(Ok(choice)), Some(spawn)) = (&config.manager_agent, &config.manager_spawn) else {
        return Ok(());
    };
    if config.deployment_mode == DeploymentMode::MultiTenant {
        anyhow::bail!(
            "the Manager serves the default organization of a single-user server, and this \
             server is multi-tenant"
        );
    }
    let mode = manager_mode(
        choice.agent,
        config.manager_agent_ui_style,
        config.manager_acp_command.as_deref(),
        default_acp_command(choice.agent).as_deref(),
    )?;
    // The fresh-spawn host is made in both modes: it sweeps the sessions an
    // earlier run left, which in the ACP mode are its Manager sessions'
    // rows, labelled as the native path's are.
    let host = Arc::new(FreshSpawnHost::new(
        state.clone(),
        choice.clone(),
        &spawn.workdir,
    )?);
    let leftovers = host.leftover_sessions().await?;
    let (agent, mechanisms) = match mode {
        ManagerMode::Native => {
            let agent = ManagerAgent::of(choice.agent, None);
            let mut mechanisms =
                ManagerMechanisms::default().with(agent, Mechanism::FreshSpawn, host.clone());
            // Claude Code's Manager runs on the proxy-fed baseline (operator,
            // 2026-11-14), which it declares before the fresh spawn,
            // launching through the same host so its sessions are made the
            // same way: native TUI processes, the default UI style.
            //
            // `AH_MANAGER_MECHANISM=fresh-spawn` keeps the fresh spawn for every
            // agent: the baseline needs a runtime whose `ah claude` takes
            // `--manager-feed`, and a server launching on an older installed runtime
            // (a development daemon) has none.
            let fresh_spawn_only = std::env::var(MANAGER_MECHANISM_ENV)
                .is_ok_and(|value| value.trim() == "fresh-spawn");
            if agent == ManagerAgent::ClaudeCode && !fresh_spawn_only {
                let baseline = crate::manager_proxy_fed::ProxyFedBaselineHost::new(
                    host.clone(),
                    Arc::new(crate::manager_proxy_fed::CaptureDirLedger::claude()),
                    spawn.feed_state.clone(),
                    config.manager_account.clone(),
                )?;
                mechanisms =
                    mechanisms.with(agent, Mechanism::ProxyFedBaseline, Arc::new(baseline));
            }
            (agent, mechanisms)
        }
        ManagerMode::Acp { kind, command } => {
            let (agent, mechanism) = match kind {
                ManagerAcpAgentKind::ClaudeCodeAcp => {
                    (ManagerAgent::ClaudeCodeAcp, Mechanism::ProxyFedBaseline)
                }
                ManagerAcpAgentKind::Agy => {
                    // ☐ agy's ForkConversation agent is not built (M15).
                    anyhow::bail!(
                        "the Manager's ACP mode runs agy through its in-process fork, which is \
                         not built yet"
                    )
                }
            };
            let acp_host = acp_host(state, choice, spawn, kind, &command)?;
            (
                agent,
                ManagerMechanisms::default().with(agent, mechanism, Arc::new(acp_host)),
            )
        }
    };
    let manager = SessionSpawnManagerLlm::for_agent_with(
        &mechanisms,
        agent,
        config.inbox_claims.clone(),
        spawn.seed.clone(),
        config.manager_event_forks,
    )?;
    config
        .manager_evaluation
        .install(ManagerEvaluationSetup::new(Arc::new(manager)));
    if !leftovers.is_empty() {
        tracing::info!(
            count = leftovers.len(),
            "ending the Manager sessions a previous run left"
        );
        tokio::spawn(async move {
            for session in leftovers {
                host.end(&session).await;
            }
        });
    }
    Ok(())
}

/// How the Manager's sessions are made, chosen by the agent UI style every
/// session follows (`specs/Manager-Agent.md` § Mechanism selection follows
/// the session UI style).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerMode {
    /// Native TUI processes under the normal runner: the agent's declared
    /// mechanisms over task launches (the default).
    Native,
    /// The long-lived ACP agent host, running `command`.
    Acp {
        kind: ManagerAcpAgentKind,
        command: String,
    },
}

/// The Manager's ACP agent that `command` runs, by its program: a Claude
/// Code ACP adapter (`claude-code-acp`, `claude-agent-acp`) or agy.
/// `None` for any other program, or a command that does not parse.
pub fn acp_agent_kind(command: &str) -> Option<ManagerAcpAgentKind> {
    let command = AcpLaunchCommand::from_command_string(command.trim()).ok()?;
    let program = command.binary.file_stem()?.to_str()?;
    if program.starts_with("claude") {
        Some(ManagerAcpAgentKind::ClaudeCodeAcp)
    } else if program == "agy" {
        Some(ManagerAcpAgentKind::Agy)
    } else {
        None
    }
}

/// The mode the Manager runs in, as a normal session's launch picks ACP
/// (`ah_core::agent_executor`: ACP only when the style is `ah` and the
/// agent has an ACP command):
///
/// - `manager.agent = "acp"` is the ACP mode, on `acp_command`
///   (`manager.acp-command`), which must name claude-code-acp or agy;
/// - the style `ah` is the ACP mode when the agent has an ACP command
///   that bridges it: `acp_command`, else `default_command` (the agent's
///   own ACP adapter on the host). Without one, the Manager stays native,
///   as a normal session does;
/// - otherwise the native mode.
pub fn manager_mode(
    agent: AgentSoftware,
    style: AgentUiStyle,
    acp_command: Option<&str>,
    default_command: Option<&str>,
) -> anyhow::Result<ManagerMode> {
    if agent == AgentSoftware::Acp {
        let Some(command) = acp_command else {
            anyhow::bail!(
                "`manager.agent` names an ACP agent, but `manager.acp-command` names no ACP \
                 command to launch it with"
            );
        };
        let Some(kind) = acp_agent_kind(command) else {
            anyhow::bail!(
                "`manager.acp-command` ({command}) names neither claude-code-acp nor agy, the \
                 ACP agents the Manager runs"
            );
        };
        return Ok(ManagerMode::Acp {
            kind,
            command: command.to_string(),
        });
    }
    if style != AgentUiStyle::Ah {
        return Ok(ManagerMode::Native);
    }
    let bridges = |kind| match kind {
        ManagerAcpAgentKind::ClaudeCodeAcp => agent == AgentSoftware::Claude,
        ManagerAcpAgentKind::Agy => agent == AgentSoftware::AntiGravity,
    };
    let chosen = acp_command.or(default_command).and_then(|command| {
        acp_agent_kind(command)
            .filter(|&kind| bridges(kind))
            .map(|kind| ManagerMode::Acp {
                kind,
                command: command.to_string(),
            })
    });
    Ok(chosen.unwrap_or_else(|| {
        tracing::info!(
            ?agent,
            "the agent UI style is ah, but the Manager's agent has no ACP command it runs: \
             its sessions are native"
        );
        ManagerMode::Native
    }))
}

/// The agent's own ACP adapter when it is installed on this host, read from
/// the catalog a normal session's launch reads it from
/// (`ah_core::agent_catalog`, `acp_stdio_launch_command`), so the Manager
/// picks ACP exactly when a normal session of its agent would.
fn default_acp_command(agent: AgentSoftware) -> Option<String> {
    ah_core::agent_catalog::RemoteAgentCatalog::default_catalog()
        .agents
        .into_iter()
        .find(|metadata| metadata.agent.software == agent)
        .and_then(|metadata| metadata.acp_stdio_launch_command)
        .map(|command| command.to_command_string())
}

/// The long-lived ACP host for the Manager running `command`: started with
/// `ah agent start --acp-stdio` (this server's own `ah`), recorded in the
/// session store, its feeds checked in the ACP launch's capture directory,
/// and its sessions registered with the proxy's feed stage.
fn acp_host(
    state: &AppState,
    choice: &ManagerAgentChoice,
    spawn: &ManagerSpawnConfig,
    kind: ManagerAcpAgentKind,
    command: &str,
) -> anyhow::Result<crate::manager_acp_host::LongLivedAcpHost> {
    use crate::manager_acp_host::LongLivedAcpHost;
    use crate::manager_acp_launch::{AhAgentStartStarter, StateDirRegistry};
    // The fresh-spawn host's checks of the directory (absolute, outside any
    // repository, allowed) were made above; this is the same directory.
    let workdir = dunce::canonicalize(&spawn.workdir).map_err(|error| {
        anyhow::anyhow!(
            "cannot resolve the Manager's directory {}: {error}",
            spawn.workdir.display()
        )
    })?;
    let recorder = Arc::new(crate::manager_acp_recorder::StoreRecorder::new(
        state.clone(),
        workdir.display().to_string(),
        crate::manager_acp_recorder::StoreRecorder::acp_agent(command, choice.model.clone())?,
    ));
    let feed_state_root = spawn.feed_state.join("acp-host");
    // The `ah` the executor launches tasks with: `AH_BIN`, else this process
    // when it is `ah`, else the workspace's `ah` beside it. The server is not
    // always `ah` itself (a separate server binary, or a test running it in
    // process), and launching this process as `ah agent start` would run
    // something else entirely.
    let ah = std::path::PathBuf::from(
        ah_core::agent_executor::ah_full_path()
            .map_err(|error| anyhow::anyhow!("cannot find the ah binary: {error}"))?,
    );
    let starter = AhAgentStartStarter {
        ah,
        kind,
        acp_command: command.to_string(),
        workdir,
        account: state.config.manager_account.clone(),
        feed_state_root: feed_state_root.clone(),
        log_dir: spawn.feed_state.join("acp-host-logs"),
        request_timeout: ACP_REQUEST_TIMEOUT,
        recorder: Some(recorder.clone()),
        env: state.config.execution.agent_env_overrides.clone(),
    };
    // agy's feeds are real model turns: nothing answers them, so there is
    // no ledger to check, and nothing registers with the feed stage.
    let claude = kind == ManagerAcpAgentKind::ClaudeCodeAcp;
    let ledger: Option<Arc<dyn crate::manager_proxy_fed::FeedLedger>> =
        claude.then(|| Arc::new(crate::manager_proxy_fed::CaptureDirLedger::acp()) as _);
    let registry: Option<Arc<dyn crate::manager_acp_host::HostSessionRegistry>> =
        claude.then(|| Arc::new(StateDirRegistry { feed_state_root }) as _);
    let mut host = LongLivedAcpHost::new(Arc::new(starter), recorder, ledger);
    if let Some(registry) = registry {
        host = host.with_registry(registry);
    }
    Ok(host)
}

/// The limit on one ACP request to the Manager's agent: no shorter than a
/// fork's turn, which the host bounds itself.
const ACP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[cfg(test)]
mod tests {

    use super::{ManagerMode, acp_agent_kind, manager_mode};
    use crate::manager_acp_launch::ManagerAcpAgentKind;
    use ah_domain_types::{AgentSoftware, AgentUiStyle};

    fn acp(kind: ManagerAcpAgentKind, command: &str) -> ManagerMode {
        ManagerMode::Acp {
            kind,
            command: command.to_string(),
        }
    }

    /// The native style keeps the Manager native whatever ACP command is
    /// configured or installed: the default (`specs/Manager-Agent.md` §
    /// Mechanism selection follows the session UI style).
    #[test]
    fn the_native_style_is_the_native_mode() {
        let mode = manager_mode(
            AgentSoftware::Claude,
            AgentUiStyle::Native,
            Some("claude-code-acp"),
            Some("claude-code-acp"),
        )
        .unwrap();
        assert_eq!(mode, ManagerMode::Native);
    }

    /// The style `ah` runs Claude on the ACP host: on `manager.acp-command`
    /// when it is set, else on the adapter installed on the host; with
    /// neither, or a command that bridges another agent, the Manager stays
    /// native, as a normal session does.
    #[test]
    fn the_ah_style_is_the_acp_mode_when_the_agent_has_an_acp_command() {
        let claude = ManagerAcpAgentKind::ClaudeCodeAcp;
        let mode = |configured, installed| {
            manager_mode(
                AgentSoftware::Claude,
                AgentUiStyle::Ah,
                configured,
                installed,
            )
            .unwrap()
        };
        assert_eq!(
            mode(
                Some("/nix/store/x/bin/claude-agent-acp"),
                Some("claude-code-acp")
            ),
            acp(claude, "/nix/store/x/bin/claude-agent-acp")
        );
        assert_eq!(
            mode(None, Some("claude-code-acp")),
            acp(claude, "claude-code-acp")
        );
        assert_eq!(mode(None, None), ManagerMode::Native);
        assert_eq!(
            mode(Some("agy acp"), None),
            ManagerMode::Native,
            "agy does not bridge Claude"
        );
        let codex = manager_mode(
            AgentSoftware::Codex,
            AgentUiStyle::Ah,
            Some("codex-acp"),
            None,
        )
        .unwrap();
        assert_eq!(
            codex,
            ManagerMode::Native,
            "the ACP host runs Claude and agy only"
        );
    }

    /// `manager.agent = "acp"` is the ACP mode, whatever the style; it needs
    /// a command that names claude-code-acp or agy.
    #[test]
    fn an_acp_manager_agent_needs_a_command_the_host_runs() {
        for style in [AgentUiStyle::Native, AgentUiStyle::Ah] {
            assert_eq!(
                manager_mode(
                    AgentSoftware::Acp,
                    style,
                    Some("agy acp --log-file x"),
                    None
                )
                .unwrap(),
                acp(ManagerAcpAgentKind::Agy, "agy acp --log-file x")
            );
            let missing = manager_mode(AgentSoftware::Acp, style, None, Some("claude-code-acp"))
                .unwrap_err()
                .to_string();
            assert!(missing.contains("manager.acp-command"), "{missing}");
            let other = manager_mode(AgentSoftware::Acp, style, Some("codex-acp"), None)
                .unwrap_err()
                .to_string();
            assert!(other.contains("neither claude-code-acp nor agy"), "{other}");
        }
    }

    /// The program decides the kind, by file name, so a store path counts.
    #[test]
    fn the_acp_agent_kind_is_read_from_the_program() {
        assert_eq!(
            acp_agent_kind("claude-code-acp"),
            Some(ManagerAcpAgentKind::ClaudeCodeAcp)
        );
        assert_eq!(
            acp_agent_kind("/nix/store/abc/bin/claude-agent-acp --flag"),
            Some(ManagerAcpAgentKind::ClaudeCodeAcp)
        );
        assert_eq!(acp_agent_kind("agy acp"), Some(ManagerAcpAgentKind::Agy));
        assert_eq!(acp_agent_kind("opencode acp"), None);
        assert_eq!(acp_agent_kind("  "), None);
    }
    use super::*;

    fn git_dir(root: &Path) {
        std::fs::create_dir_all(root.join(".git")).unwrap();
    }

    #[test]
    fn a_directory_below_a_repository_is_inside_it() {
        let root = tempfile::tempdir().unwrap();
        git_dir(root.path());
        let found = repository_containing(&root.path().join("a/b")).unwrap();
        assert_eq!(found, Some(dunce::canonicalize(root.path()).unwrap()));
    }

    #[test]
    fn a_worktree_or_submodule_git_file_counts() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".git"), "gitdir: /elsewhere\n").unwrap();
        assert!(repository_containing(&root.path().join("manager")).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_broken_git_link_counts() {
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/nonexistent/git", root.path().join(".git")).unwrap();
        assert!(repository_containing(&root.path().join("manager")).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_repository_is_inside_it() {
        let repository = tempfile::tempdir().unwrap();
        git_dir(repository.path());
        std::fs::create_dir_all(repository.path().join("inner")).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let link = elsewhere.path().join("manager");
        std::os::unix::fs::symlink(repository.path().join("inner"), &link).unwrap();
        assert!(repository_containing(&link.join("sessions")).unwrap().is_some());
    }

    #[test]
    fn a_directory_outside_any_repository_is_not() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            repository_containing(&root.path().join("manager")).unwrap(),
            None
        );
    }

    /// A launch whose managerFeed setting carries a launch configuration runs
    /// in its directory; any other launch (none, or one naming no directory)
    /// runs in the host's fixed one.
    #[test]
    fn a_launch_configuration_names_the_working_directory() {
        let setting = |launch_config: serde_json::Value| {
            let mut feed = serde_json::json!({
                "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
                "launch": "fork",
                "stateDir": "/state",
            });
            if !launch_config.is_null() {
                feed["launchConfig"] = launch_config;
            }
            let mut settings = serde_json::Map::new();
            settings.insert("managerFeed".to_string(), feed);
            settings
        };
        assert_eq!(
            launch_workdir(&setting(
                serde_json::json!({ "workdir": "/home/op/dotfiles" })
            )),
            Some("/home/op/dotfiles".to_string())
        );
        assert_eq!(launch_workdir(&setting(serde_json::Value::Null)), None);
        assert_eq!(
            launch_workdir(&setting(serde_json::json!({ "env": {} }))),
            None
        );
        assert_eq!(launch_workdir(&serde_json::Map::new()), None);
    }
}
