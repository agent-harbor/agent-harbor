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
//! Manager's agent and model and the task label `ah.manager.role =
//! evaluation`. It is placed like any task (`specs/Manager-Agent.md`
//! FM-AREQ51, operator decision D1): on the executor `manager.executor`
//! names, else where the standard selection puts a task with no
//! `--executor`; a launch whose launch configuration pins an executor runs
//! there. Only a proxy-fed baseline's launches run in a directory of their
//! own, which Claude Code's conversation lives under. Ending one cancels its
//! task; its events and status are the server's session store's.
//!
//! [`install`] builds the Manager over this mechanism when the server
//! starts, for a server configured with a Manager agent
//! ([`ServerConfig::manager_agent`](crate::config::ServerConfig::manager_agent))
//! and where its sessions are made from
//! ([`ServerConfig::manager_spawn`](crate::config::ServerConfig::manager_spawn)).
//! A multi-tenant server installs one Manager per tenant, when the tenant
//! first needs it ([`ensure_installed`]).

use ah_domain_types::manager_feed_launch::{MODEL_FALLBACK_SETTING, NO_MODEL_FALLBACK_ENV};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_core::agent_selection::ManagerAgentChoice;
use ah_domain_types::manager_feed_launch::ManagerSandbox;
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
use crate::evaluation_scheduler::ManagerEvaluationSlot;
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

/// The `git init` that makes a tenant's Manager journal. It gets only the
/// allow-listed environment (`server_secrets::allow_list_std`, then the
/// scrub; security, 2026-12-02 and its follow-up): `git` reads the
/// environment (`GIT_*`, the global configuration and its templates) and runs
/// its templates' hooks, and nothing of the server's is meant for it. `PATH`,
/// `HOME`, the locale and Git's identity pass: `git` needs them to run and to
/// find the operator's identity and configuration.
fn journal_init_command(journal: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    ah_core::server_secrets::allow_list_std(&mut command);
    ah_core::server_secrets::scrub_std(&mut command);
    command.arg("-C").arg(journal).args(["init", "-q", "-b", "latest"]);
    command
}

impl ManagerSpawnConfig {
    /// Where `tenant`'s Manager is made from. The default tenant (the
    /// single-user server's one tenant) keeps this configuration as it is,
    /// so single-user data stays where it was. Another tenant's Manager has
    /// its own session directory (`<workdir>/<tenant>`), feed state
    /// (`<feed_state>/<tenant>`) and journal: a git repository of its own
    /// under its feed state, created empty the first time, since the
    /// configured workspace is the default organization's and never another
    /// tenant's (`specs/Manager-Agent.md` FM-AREQ51, "Any server").
    pub fn for_tenant(&self, tenant: &str) -> anyhow::Result<Self> {
        if tenant == ah_local_db::DEFAULT_TENANT_ID {
            return Ok(self.clone());
        }
        // The tenant names a directory: nothing that could leave its parent.
        if tenant.is_empty()
            || !tenant.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            anyhow::bail!("the tenant {tenant:?} cannot name a Manager directory");
        }
        let feed_state = self.feed_state.join(tenant);
        let journal = feed_state.join("journal");
        std::fs::create_dir_all(&journal).map_err(|error| {
            anyhow::anyhow!("cannot create the journal {}: {error}", journal.display())
        })?;
        if journal.join(".git").symlink_metadata().is_err() {
            let status = journal_init_command(&journal)
                .status()
                .map_err(|error| anyhow::anyhow!("cannot run git to make a journal: {error}"))?;
            if !status.success() {
                anyhow::bail!("git could not make the journal {}", journal.display());
            }
        }
        Ok(Self {
            seed: Arc::new(ManagerContextSource {
                root: journal,
                ..(*self.seed).clone()
            }),
            workdir: self.workdir.join(tenant),
            feed_state,
        })
    }
}

/// The Managers of a multi-tenant server's tenants other than the default
/// one: a [`ManagerEvaluationSlot`] for each tenant that has needed its
/// Manager. Cloning shares it.
#[derive(Debug, Clone, Default)]
pub struct ManagerTenantSlots {
    slots: Arc<std::sync::Mutex<std::collections::HashMap<String, ManagerEvaluationSlot>>>,
    /// Held while a tenant's Manager is installed, so two requests of a
    /// tenant that has none yet install one Manager, not two.
    installing: Arc<tokio::sync::Mutex<()>>,
    /// The user who first talked to each tenant's Manager, by tenant (the
    /// default tenant included): the Manager's installer, whose identity its
    /// credential carries as `sub` (FM23, [`crate::manager_consent::ManagerCredentials`]).
    /// Recorded by [`ManagerTenantSlots::record_installer`] before the first
    /// Manager session of the tenant is launched; first writer wins. Kept in
    /// memory like the slots themselves: a restarted server has none until a
    /// user talks to the Manager again, and a multi-tenant server mints no
    /// Manager credential without one.
    installers: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
}

impl ManagerTenantSlots {
    /// Record `user` as `tenant`'s installer unless one is recorded.
    pub fn record_installer(&self, tenant: &str, user: &str) {
        if user.trim().is_empty() {
            return;
        }
        self.installers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(tenant.to_string())
            .or_insert_with(|| user.to_string());
    }

    /// The installer recorded for `tenant`.
    pub fn installer_of(&self, tenant: &str) -> Option<String> {
        self.installers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(tenant)
            .cloned()
    }

    fn slot(&self, tenant: &str) -> ManagerEvaluationSlot {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(tenant.to_string())
            .or_default()
            .clone()
    }
}

/// The slot holding `tenant`'s Manager: the server's own
/// ([`ServerConfig::manager_evaluation`](crate::config::ServerConfig::manager_evaluation))
/// for the default tenant, the tenant's own for any other.
pub fn slot_for(state: &AppState, tenant: &str) -> ManagerEvaluationSlot {
    if tenant == ah_local_db::DEFAULT_TENANT_ID {
        state.config.manager_evaluation.clone()
    } else {
        state.config.manager_tenants.slot(tenant)
    }
}

/// `state` as `tenant` sees the Manager: its evaluation slot is the
/// tenant's, so what reads the slot (the status route) reports the tenant's
/// Manager and never another's.
pub fn state_of_tenant(state: &AppState, tenant: &str) -> AppState {
    let mut scoped = state.clone();
    scoped.config.manager_evaluation = slot_for(state, tenant);
    scoped
}

/// Install `tenant`'s Manager if the server is configured with one and the
/// tenant has none yet (a refusal is recorded in the tenant's slot, as the
/// startup install records the default tenant's, and not retried).
pub async fn ensure_installed(state: &AppState, tenant: &str) {
    let configured =
        matches!(state.config.manager_agent, Some(Ok(_))) && state.config.manager_spawn.is_some();
    let slot = slot_for(state, tenant);
    if !configured || slot.get().is_some() || slot.refusal().is_some() {
        return;
    }
    let _installing = state.config.manager_tenants.installing.lock().await;
    if slot.get().is_some() || slot.refusal().is_some() {
        return;
    }
    if let Err(error) = install_for(state, tenant).await {
        tracing::warn!(tenant, %error, "could not install the tenant's Manager");
        slot.refuse(format!("{error:#}"));
    }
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
    /// The fixed directory a proxy-fed baseline's launches run in when their
    /// launch configuration names none, absolute and resolved.
    workdir: String,
    /// The organization the Manager serves; its sessions are this tenant's.
    tenant: TenantContext,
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
        Self::for_tenant(state, choice, workdir, TenantContext::default())
    }

    /// [`Self::new`] for the Manager of `tenant`.
    pub fn for_tenant(
        state: AppState,
        choice: ManagerAgentChoice,
        workdir: &Path,
        tenant: TenantContext,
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
            tenant,
        })
    }

    /// The task request of one Manager session ([`manager_task_request`]),
    /// with this server's `manager.executor` and this host's fixed directory.
    fn request(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> serde_json::Value {
        manager_task_request(
            &self.choice,
            FixedDir {
                path: &self.workdir,
                unpinned_runs_here: self.tenant.org_id().as_str() == ah_local_db::DEFAULT_TENANT_ID,
            },
            self.state.config.manager_executor.as_deref(),
            prompt,
            role,
            with_model_fallback(settings, self.state.config.manager_model_fallback),
            parent,
        )
    }

    /// Launch one Manager session as an ordinary task of the Manager's
    /// tenant, under the launch caller `manager`: `prompt` for the Manager's
    /// agent and model, labelled with its Manager `role`, with `settings` on
    /// its agent entry. Returns its session id. A proxy-fed baseline's launch
    /// that runs in the fixed directory has it checked again first: a
    /// repository made since the start (the Manager's own agent may run
    /// `git init` here) would change the prefix from this launch on. With
    /// `parent`, the session is a sub-agent session of it.
    pub(crate) async fn launch(
        &self,
        prompt: String,
        role: &str,
        settings: serde_json::Map<String, serde_json::Value>,
        parent: Option<&str>,
    ) -> anyhow::Result<String> {
        if runs_in_fixed_directory(&settings) {
            refuse_inside_repository(Path::new(&self.workdir))?;
        }
        let tenant = self.tenant.clone();
        // The Manager acts for the organization, as a schedule does: it has
        // no user of its own, and on a single-user deployment it acts as the
        // local owner (`scheduled_launch`, `conversation_dispatch`).
        let principal = AuthenticatedTenantPrincipal {
            user_id: None,
            role: (self.state.config.deployment_mode != DeploymentMode::MultiTenant)
                .then(|| "owner".to_string()),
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
            authority: crate::sudo_authority::LaunchAuthority::Unattended,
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

    /// Cancel `session`'s task once. The task is read from the database
    /// rather than kept since the spawn, so a session an earlier run spawned
    /// can be ended. `Ok(false)` when there is nothing to cancel.
    async fn cancel(&self, session: &str) -> anyhow::Result<bool> {
        let tenant = self.tenant.clone();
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

    /// The Manager sessions of this tenant that an earlier run left running:
    /// every session labelled as an evaluation, or as a proxy-fed baseline's
    /// start or feed, that has not ended.
    pub(crate) async fn leftover_sessions(&self) -> anyhow::Result<Vec<String>> {
        let all = FilterQuery {
            per_page: Some(0),
            ..FilterQuery::default()
        };
        let tenant = self.tenant.org_id().as_str();
        let sessions = if tenant == ah_local_db::DEFAULT_TENANT_ID
            && self.state.config.deployment_mode != DeploymentMode::MultiTenant
        {
            self.state.session_store.list_sessions(&all).await?
        } else {
            self.state.session_store.list_sessions_for_tenant(&all, tenant, false).await?
        };
        Ok(sessions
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

/// The task label that names the executor a task runs on, as
/// `ah task create --executor` sets it
/// (`handlers::tasks::requested_hosted_executor_id`).
pub const EXECUTOR_LABEL: &str = "agentHarbor.executorId";

fn feed_launch(
    settings: &serde_json::Map<String, serde_json::Value>,
) -> Option<ah_domain_types::manager_feed_launch::ManagerFeedLaunch> {
    let settings: std::collections::HashMap<String, serde_json::Value> =
        settings.clone().into_iter().collect();
    ah_domain_types::manager_feed_launch::ManagerFeedLaunch::from_settings(&settings)
        .ok()
        .flatten()
}

/// Whether a launch with `settings` runs in the host's fixed directory: a
/// proxy-fed baseline's launch (it carries `managerFeed`) whose launch
/// configuration names no directory. Claude Code keeps a conversation under
/// its working directory, so every process of one baseline must share one.
/// Every other Manager session is an ordinary task and has the workspace its
/// executor gives it.
fn runs_in_fixed_directory(settings: &serde_json::Map<String, serde_json::Value>) -> bool {
    feed_launch(settings).is_some_and(|launch| launch.workdir().is_none())
}

/// The executor a Manager session is placed on, as the label that names it
/// (`specs/Manager-Agent.md` FM-AREQ51): the executor a launch's launch
/// configuration pins, verbatim and skipping selection (a baseline and its
/// forks find the baseline's transcript only where it was started), else
/// `manager.executor` when it is set, else none, and the standard selection
/// decides as for a task without `--executor`.
pub fn manager_executor(
    settings: &serde_json::Map<String, serde_json::Value>,
    configured: Option<&str>,
) -> Option<String> {
    feed_launch(settings)
        .and_then(|launch| launch.pinned_executor().map(str::to_string))
        .or_else(|| configured.map(str::trim).filter(|name| !name.is_empty()).map(str::to_string))
}

/// The Manager's fixed directory: where a proxy-fed launch without its own
/// directory runs, and, with `unpinned_runs_here`, where an unpinned session
/// with no `manager.executor` runs too (the single-user server's Manager).
#[derive(Clone, Copy)]
pub struct FixedDir<'a> {
    pub path: &'a str,
    pub unpinned_runs_here: bool,
}

/// The environment the long-lived ACP host's Manager session starts with:
/// the server's agent variables, and with `manager.model-fallback = false`
/// `CLAUDE_CODE_NO_MODEL_FALLBACK=1`, which holds the session to its model.
fn manager_acp_env(config: &crate::config::ServerConfig) -> Vec<(String, String)> {
    let mut env = config.execution.agent_env_overrides.clone();
    if !config.manager_model_fallback {
        env.push((NO_MODEL_FALLBACK_ENV.to_string(), "1".to_string()));
    }
    env
}

/// `settings` with `settings.modelFallback = false` added when
/// `manager.model-fallback` is false (`model_fallback`): the session then fails
/// a turn whose model is refused rather than continue on another (the
/// executor turns the setting into `CLAUDE_CODE_NO_MODEL_FALLBACK=1`). A fork
/// of a baseline launched from the command line follows its launch
/// configuration's `env` instead, so it gets no setting.
pub fn with_model_fallback(
    mut settings: serde_json::Map<String, serde_json::Value>,
    model_fallback: bool,
) -> serde_json::Map<String, serde_json::Value> {
    if !model_fallback && feed_launch(&settings).is_none_or(|launch| launch.launch_config.is_none())
    {
        settings.insert(
            MODEL_FALLBACK_SETTING.to_string(),
            serde_json::Value::Bool(false),
        );
    }
    settings
}

/// The task request of one Manager session: `prompt` for `choice`'s agent
/// and model, labelled with its Manager `role`, with `settings` on its agent
/// entry when there are any. It is built as any task's is: it names an
/// executor only through [`manager_executor`], and a workspace only for a
/// proxy-fed baseline's launch (its launch configuration's directory, else
/// `fixed.path`), run in place.
pub fn manager_task_request(
    choice: &ManagerAgentChoice,
    fixed: FixedDir<'_>,
    configured_executor: Option<&str>,
    prompt: String,
    role: &str,
    settings: serde_json::Map<String, serde_json::Value>,
    parent: Option<&str>,
) -> serde_json::Value {
    // A fork of a baseline launched from the command line runs the model its
    // launch configuration names (the workspace's `manager.model`), as S
    // does, rather than the host's own Manager model (Manager-Agent.md §
    // The seed script, "One model").
    let model = feed_launch(&settings)
        .and_then(|launch| launch.model().map(String::from))
        .or_else(|| choice.model.clone());
    let mut agent = serde_json::json!({
        "agent": { "software": choice.agent },
        "model": model.unwrap_or_default(),
    });
    let executor = manager_executor(&settings, configured_executor);
    let (fixed_workdir, run_in_fixed_dir) = (fixed.path, fixed.unpinned_runs_here);
    // An unpinned session runs in the fixed directory only when the caller
    // says this host is the one place it can run (`run_in_fixed_dir`: the
    // single-user server's own Manager with no `manager.executor`); on a
    // hub the path would pin it to the hub and defeat placement.
    // A baseline launched from the command line (its launch configuration)
    // is sandboxed as that configuration says, every fork of it included:
    // the local sandbox with the network allowed unless it turns the
    // sandbox off (operator ruling 2026-12-04). A task without `sandbox` runs
    // unsandboxed, which is what the host's own Manager keeps doing.
    let sandbox = feed_launch(&settings).and_then(|launch| launch.sandbox());
    // Every fork runs on the account the baseline's launch configuration
    // pins (`settings.account`, the REST `--account`): Claude Code's native
    // fork works only on one account (Manager-Agent.md).
    let mut settings = settings;
    if let Some(account) =
        feed_launch(&settings).and_then(|launch| launch.account().map(String::from))
    {
        settings.insert("account".to_string(), serde_json::Value::String(account));
    }
    let workdir = if feed_launch(&settings).is_some() {
        Some(launch_workdir(&settings).unwrap_or_else(|| fixed_workdir.to_string()))
    } else if run_in_fixed_dir && executor.is_none() {
        Some(fixed_workdir.to_string())
    } else {
        None
    };
    if !settings.is_empty() {
        agent["settings"] = serde_json::Value::Object(settings);
    }
    let mut labels = serde_json::json!({ MANAGER_ROLE_LABEL: role });
    if let Some(executor) = executor {
        labels[EXECUTOR_LABEL] = executor.into();
    }
    let mut request = serde_json::json!({
        "prompt": prompt,
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [agent],
        "labels": labels,
        // Every session the Manager host launches is the Manager's
        // (`specs/Session-Lifecycle.md` FES-AREQ10).
        "originFrontEnd": ah_domain_types::OriginFrontEnd::Manager.as_str(),
    });
    if sandbox == Some(ManagerSandbox::LocalWithNetwork) {
        request["sandbox"] = serde_json::json!({ "allow-network": true });
    }
    if let Some(workdir) = workdir {
        request["workspace_path"] = workdir.into();
        request["working_copy_mode"] = "in_place".into();
    }
    // A sub-agent session of `parent`: the task handler records the
    // parentage and registers the event fan-out (`parentSessionId`).
    if let Some(parent) = parent {
        request["parentSessionId"] = parent.into();
    }
    request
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
    // A multi-tenant server installs each tenant's Manager when the tenant
    // first needs it ([`ensure_installed`]): there is no tenant yet.
    if state.config.deployment_mode == DeploymentMode::MultiTenant {
        return Ok(());
    }
    install_for(state, ah_local_db::DEFAULT_TENANT_ID).await
}

/// [`install`] for `tenant`'s Manager, in the tenant's slot.
async fn install_for(state: &AppState, tenant: &str) -> anyhow::Result<()> {
    let config = &state.config;
    let slot = slot_for(state, tenant);
    if slot.get().is_some() {
        return Ok(());
    }
    let (Some(Ok(choice)), Some(spawn)) = (&config.manager_agent, &config.manager_spawn) else {
        return Ok(());
    };
    let spawn = &spawn.for_tenant(tenant)?;
    let tenant_context = TenantContext::new(
        TenantId::new(tenant)
            .map_err(|error| anyhow::anyhow!("invalid organization {tenant}: {error}"))?,
    );
    let mode = manager_mode(
        choice.agent,
        config.manager_agent_ui_style,
        config.manager_acp_command.as_deref(),
        default_acp_command(choice.agent).as_deref(),
    )?;
    // The fresh-spawn host is made in both modes: it sweeps the sessions an
    // earlier run left, which in the ACP mode are its Manager sessions'
    // rows, labelled as the native path's are.
    let host = Arc::new(FreshSpawnHost::for_tenant(
        state.clone(),
        choice.clone(),
        &spawn.workdir,
        tenant_context,
    )?);
    // The sweep of a tenant that is not the single-user server's one is
    // best effort: it must not keep the tenant from having a Manager.
    let leftovers = match host.leftover_sessions().await {
        Ok(leftovers) => leftovers,
        Err(error) if tenant != ah_local_db::DEFAULT_TENANT_ID => {
            tracing::warn!(tenant, %error, "could not list the Manager sessions a previous run left");
            Vec::new()
        }
        Err(error) => return Err(error),
    };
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
                // The default organization's Manager forks a baseline seeded
                // by `ah manager tui` once one is registered (FM21).
                let baseline = if tenant == ah_local_db::DEFAULT_TENANT_ID {
                    baseline.with_adopted(config.manager_adopted.clone())
                } else {
                    baseline
                };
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
                ManagerAcpAgentKind::Agy => (ManagerAgent::Agy, Mechanism::AgyInProcessFork),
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
    slot.install(ManagerEvaluationSetup::new(Arc::new(manager)));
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

/// Refuse an agy Manager that names no `manager.account`: agy runs in the
/// ACP agent's own isolated home, which holds no login but the account the
/// launch projects into it (`specs/Manager-Agent.md` § The long-lived ACP
/// agent host, "Start").
fn agy_manager_account_check(
    kind: ManagerAcpAgentKind,
    account: Option<&str>,
) -> anyhow::Result<()> {
    if kind == ManagerAcpAgentKind::Agy && account.is_none_or(|name| name.trim().is_empty()) {
        anyhow::bail!(
            "a Manager on agy needs `manager.account`, an agy account to log in with: agy runs \
             in the ACP agent's own home, which holds no other login"
        );
    }
    Ok(())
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
    agy_manager_account_check(kind, state.config.manager_account.as_deref())?;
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
    // No process of this host runs yet: what is under the root was left by a
    // previous run (`specs/Manager-Agent.md` § The long-lived ACP agent host).
    crate::manager_acp_launch::sweep_feed_state_root(&feed_state_root);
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
        env: manager_acp_env(&state.config),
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

    use super::{ManagerMode, acp_agent_kind, journal_init_command, manager_mode};

    /// The `git init` of a tenant's Manager journal inherits none of the
    /// server's secrets (security, 2026-12-02): the built command removes
    /// every listed name. Revert check: without the scrub it fails.
    #[test]
    fn a_manager_journals_git_init_inherits_no_server_secret() {
        let command = journal_init_command(std::path::Path::new("/srv/feed/tenant-b/journal"));
        assert!(ah_core::server_secrets::command_is_scrubbed(&command));
        assert_eq!(command.get_program(), "git");
    }

    /// The `git init` of a Manager journal gets only the allow-listed
    /// environment (the follow-up to the 2026-12-02 security issue): a `git`
    /// earlier on `PATH` that records its environment sees `PATH` and an
    /// ordinary `AH_*` setting, but not a host variable outside the list nor
    /// an `AH_*` name that only looks like a secret's. Revert check: without
    /// the allow-list it fails.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn a_manager_journals_git_init_gets_only_the_allow_listed_environment() {
        use ah_process_output::ReliableOutput as _;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = dir.path().join("environment");
        let git = dir.path().join("git");
        std::fs::write(&git, format!("#!/bin/sh\nenv > '{}'\n", seen.display())).expect("fake git");
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut on_path = std::ffi::OsString::from(dir.path());
        on_path.push(":");
        on_path.push(&path);
        let planted: [(&str, std::ffi::OsString); 4] = [
            ("AH_FUTURE_SECRET_TOKEN", "planted-future-token-9b1d".into()),
            ("HUB_HOST_ONLY_SETTING", "planted-host-setting-9b1d".into()),
            ("AH_JOURNAL_PLAIN_SETTING", "plain-9b1d".into()),
            ("PATH", on_path),
        ];
        let previous: Vec<_> =
            planted.iter().map(|(name, _)| (*name, std::env::var_os(name))).collect();
        for (name, value) in &planted {
            // SAFETY: `serial(env)`; restored below.
            unsafe { std::env::set_var(name, value) };
        }
        let run = journal_init_command(&dir.path().join("journal")).reliable_output();
        for (name, value) in previous {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        run.expect("run the fake git");
        let environment =
            std::fs::read_to_string(&seen).expect("the fake git recorded its environment");
        let has =
            |name: &str| environment.lines().any(|line| line.starts_with(&format!("{name}=")));
        for name in ["AH_FUTURE_SECRET_TOKEN", "HUB_HOST_ONLY_SETTING"] {
            assert!(
                !has(name),
                "the child gets only the allow-listed environment, not {name}: {environment}"
            );
        }
        assert!(has("PATH"), "PATH reaches git: {environment}");
        assert!(
            environment.lines().any(|line| line == "AH_JOURNAL_PLAIN_SETTING=plain-9b1d"),
            "an ordinary AH_* setting reaches git: {environment}"
        );
    }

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

    /// An agy Manager needs `manager.account`, since its isolated home holds
    /// no other login; claude-code-acp does not (its credential reaches it by
    /// other routes).
    #[test]
    fn an_agy_manager_needs_an_account() {
        let error =
            agy_manager_account_check(ManagerAcpAgentKind::Agy, None).expect_err("no account");
        assert!(
            format!("{error:#}").contains("manager.account"),
            "{error:#}"
        );
        assert!(agy_manager_account_check(ManagerAcpAgentKind::Agy, Some("  ")).is_err());
        assert!(agy_manager_account_check(ManagerAcpAgentKind::Agy, Some("work")).is_ok());
        assert!(agy_manager_account_check(ManagerAcpAgentKind::ClaudeCodeAcp, None).is_ok());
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

    /// A fork of a baseline launched from the command line is sandboxed as
    /// its launch configuration says: by default the local sandbox with the
    /// network allowed (operator ruling 2026-12-04), none when it says
    /// `"none"`. A launch without a launch configuration (the host's own
    /// Manager) asks for no sandbox, as before.
    #[test]
    fn a_launch_configuration_chooses_the_sandbox() {
        let choice = ManagerAgentChoice {
            agent: AgentSoftware::Claude,
            model: None,
        };
        let request = |launch_config: Option<serde_json::Value>| {
            let mut feed = serde_json::json!({
                "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
                "launch": "fork",
                "stateDir": "/state",
            });
            if let Some(config) = launch_config {
                feed["launchConfig"] = config;
            }
            let mut settings = serde_json::Map::new();
            settings.insert("managerFeed".to_string(), feed);
            manager_task_request(
                &choice,
                FixedDir {
                    path: "/var/lib/ah/manager-workdir",
                    unpinned_runs_here: true,
                },
                None,
                "evaluate".to_string(),
                "evaluation",
                settings,
                None,
            )
        };
        assert_eq!(
            request(Some(serde_json::json!({ "workdir": "/home/op/dotfiles" })))["sandbox"],
            serde_json::json!({ "allow-network": true })
        );
        assert!(
            request(Some(
                serde_json::json!({ "workdir": "/w", "sandbox": "none" })
            ))
            .get("sandbox")
            .is_none()
        );
        assert!(request(None).get("sandbox").is_none());
    }

    /// Every event fork of a baseline whose launch configuration pins an
    /// account runs on that account (`agents[].settings.account`, the REST
    /// `--account`): Claude Code's native fork works only on one account
    /// (Manager-Agent.md). Without a pin the request names no account.
    #[test]
    fn a_launch_configurations_account_pins_every_event_fork() {
        let choice = ManagerAgentChoice {
            agent: AgentSoftware::Claude,
            model: None,
        };
        let request = |launch_config: serde_json::Value| {
            let mut settings = serde_json::Map::new();
            settings.insert(
                "managerFeed".to_string(),
                serde_json::json!({
                    "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
                    "launch": "fork",
                    "stateDir": "/state",
                    "launchConfig": launch_config,
                }),
            );
            manager_task_request(
                &choice,
                FixedDir {
                    path: "/var/lib/ah/manager-workdir",
                    unpinned_runs_here: true,
                },
                None,
                "evaluate".to_string(),
                "evaluation",
                settings,
                None,
            )
        };
        let pinned = request(serde_json::json!({ "workdir": "/w", "account": "work_a" }));
        assert_eq!(pinned["agents"][0]["settings"]["account"], "work_a");
        let unpinned = request(serde_json::json!({ "workdir": "/w" }));
        assert!(unpinned["agents"][0]["settings"].get("account").is_none());
    }

    /// Every event fork of a baseline whose launch configuration names a
    /// model runs that model (`agents[].model`), whatever the host's own
    /// Manager model is: S runs the workspace's `manager.model`, and its forks
    /// must too (Manager-Agent.md § The seed script, "One model"). Without
    /// one, the host's choice stands, and without that the agent's default.
    #[test]
    fn a_launch_configurations_model_runs_every_event_fork() {
        let request = |host_model: Option<&str>, launch_config: serde_json::Value| {
            let choice = ManagerAgentChoice {
                agent: AgentSoftware::Claude,
                model: host_model.map(String::from),
            };
            let mut settings = serde_json::Map::new();
            settings.insert(
                "managerFeed".to_string(),
                serde_json::json!({
                    "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
                    "launch": "fork",
                    "stateDir": "/state",
                    "launchConfig": launch_config,
                }),
            );
            manager_task_request(
                &choice,
                FixedDir {
                    path: "/var/lib/ah/manager-workdir",
                    unpinned_runs_here: true,
                },
                None,
                "evaluate".to_string(),
                "evaluation",
                settings,
                None,
            )
        };
        let named = request(
            Some("sonnet"),
            serde_json::json!({ "workdir": "/w", "model": "opus" }),
        );
        assert_eq!(named["agents"][0]["model"], "opus");
        let named = request(
            None,
            serde_json::json!({ "workdir": "/w", "model": "opus" }),
        );
        assert_eq!(named["agents"][0]["model"], "opus");
        let unnamed = request(Some("sonnet"), serde_json::json!({ "workdir": "/w" }));
        assert_eq!(unnamed["agents"][0]["model"], "sonnet");
        let neither = request(None, serde_json::json!({ "workdir": "/w" }));
        assert_eq!(neither["agents"][0]["model"], "");
    }

    /// With `manager.model-fallback = false`, an unseeded Manager session's
    /// task request carries `settings.modelFallback = false`; a fork of a
    /// seeded baseline does not (its launch configuration's `env` decides);
    /// with the default, no request carries it.
    #[test]
    fn an_unseeded_manager_session_without_model_fallback_asks_for_none() {
        let choice = ManagerAgentChoice {
            agent: AgentSoftware::Claude,
            model: Some("opus".to_string()),
        };
        let request = |settings: serde_json::Map<String, serde_json::Value>, fallback: bool| {
            manager_task_request(
                &choice,
                FixedDir {
                    path: "/var/lib/ah/manager-workdir",
                    unpinned_runs_here: true,
                },
                None,
                "evaluate".to_string(),
                "evaluation",
                with_model_fallback(settings, fallback),
                None,
            )
        };
        let held = request(serde_json::Map::new(), false);
        assert_eq!(held["agents"][0]["settings"]["modelFallback"], false);
        let free = request(serde_json::Map::new(), true);
        assert!(
            free["agents"][0]
                .get("settings")
                .is_none_or(|s| s.get("modelFallback").is_none())
        );
        let mut seeded = serde_json::Map::new();
        seeded.insert(
            "managerFeed".to_string(),
            serde_json::json!({
                "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
                "launch": "fork",
                "stateDir": "/state",
                "launchConfig": { "workdir": "/w" },
            }),
        );
        let fork = request(seeded, false);
        assert!(fork["agents"][0]["settings"].get("modelFallback").is_none());
    }

    /// With `manager.model-fallback = false`, the long-lived ACP host's
    /// Manager session starts with `CLAUDE_CODE_NO_MODEL_FALLBACK=1` after the
    /// server's agent variables; with the default it does not.
    #[test]
    fn the_acp_hosts_session_without_model_fallback_is_held_to_its_model() {
        let mut config = crate::config::ServerConfig::default();
        config.execution.agent_env_overrides = vec![("A".to_string(), "1".to_string())];
        assert_eq!(
            manager_acp_env(&config),
            vec![("A".to_string(), "1".to_string())]
        );
        config.manager_model_fallback = false;
        assert_eq!(
            manager_acp_env(&config),
            vec![
                ("A".to_string(), "1".to_string()),
                ("CLAUDE_CODE_NO_MODEL_FALLBACK".to_string(), "1".to_string()),
            ]
        );
    }
}
