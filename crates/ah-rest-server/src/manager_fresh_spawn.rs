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
use ah_domain_types::AgentSoftware;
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
            "workspace_path": self.workdir,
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
                    tracing::warn!(session, "a Manager session to end has no task");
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
    if choice.agent == AgentSoftware::Acp {
        anyhow::bail!(
            "`manager.agent` names an ACP agent, but names no ACP command to launch it with"
        );
    }
    let agent = ManagerAgent::of(choice.agent, None);
    let host = Arc::new(FreshSpawnHost::new(
        state.clone(),
        choice.clone(),
        &spawn.workdir,
    )?);
    let leftovers = host.leftover_sessions().await?;
    let mut mechanisms =
        ManagerMechanisms::default().with(agent, Mechanism::FreshSpawn, host.clone());
    // Claude Code's Manager runs on the proxy-fed baseline (operator,
    // 2026-11-14), which it declares before the fresh spawn, launching
    // through the same host so its sessions are made the same way.
    // claude-code-acp declares it too, but launches over ACP and has no host
    // for it yet; it keeps the fresh spawn.
    if agent == ManagerAgent::ClaudeCode {
        let baseline = crate::manager_proxy_fed::ProxyFedBaselineHost::new(
            host.clone(),
            Arc::new(crate::manager_proxy_fed::CaptureDirLedger),
            spawn.feed_state.clone(),
            config.manager_account.clone(),
        )?;
        mechanisms = mechanisms.with(agent, Mechanism::ProxyFedBaseline, Arc::new(baseline));
    }
    let manager = SessionSpawnManagerLlm::for_agent(
        &mechanisms,
        agent,
        config.inbox_claims.clone(),
        spawn.seed.clone(),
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

#[cfg(test)]
mod tests {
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
}
