// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The long-lived ACP host's production agent and starter
//! (`specs/Manager-Agent.md` § "The long-lived ACP agent host", "Start";
//! the command lines are in `notes/manager-acp-host-launch.md`).
//!
//! - [`AhAgentStartStarter`] starts the agent with `ah agent start
//!   --acp-stdio`, which gives this server the agent's ACP stdio. The launch
//!   selects the account, isolates the home and wraps the agent in request
//!   capture, like every other launch.
//! - [`AcpForkHostAgent`] is the [`ManagerAcpAgent`] over that stdio. It uses
//!   the multi-session ACP client
//!   [`ah_agents::agent_fork::acp_host::AcpForkHost`].
//!
//! - [`AgyForkAgent`] is agy's: agy serves no `session/fork`, so a fork is
//!   its language server's `ForkConversation` at the baseline's last step,
//!   then `session/load` and `session/set_model` of the new conversation
//!   ([`ah_agents::agent_fork::agy`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_agents::agent_fork::acp_host::{AcpForkHost, AcpHostConfig};
use ah_agents::agent_fork::agy::AgyLanguageServer;
use ah_domain_types::agent::AcpLaunchCommand;
use async_trait::async_trait;

use crate::manager_acp_host::{
    AcpTurn, HostSessionRegistry, ManagerAcpAgent, ManagerAcpAgentStarter, ManagerSessionRecorder,
    StartedAgent,
};

/// How long a stopping agent is given to exit after its stdin closes,
/// before its process group is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// How long agy is given to name its language server's port in its log
/// after the process started; the first fork waits for it.
const AGY_LANGUAGE_SERVER_WAIT: Duration = Duration::from_secs(30);

/// agy's flag naming the log its language server's port is written to.
const AGY_LOG_FILE_FLAG: &str = "--log-file";

/// The ACP agent the Manager runs, which picks how it forks and what the
/// launch carries (`manager.acp-command`'s program, `specs/Configuration.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagerAcpAgentKind {
    /// claude-code-acp: `session/fork`, with feeds answered by the proxy's feed
    /// stage (`--manager-feed` role `host`).
    ClaudeCodeAcp,
    /// agy: `ForkConversation`, with feeds that are real model turns and
    /// prefix normalization in the proxy.
    Agy,
}

/// Starts the Manager's ACP agent with `ah agent start --acp-stdio`.
#[derive(Clone)]
pub struct AhAgentStartStarter {
    /// The `ah` binary.
    pub ah: PathBuf,
    pub kind: ManagerAcpAgentKind,
    /// `manager.acp-command`: the agent's command line.
    pub acp_command: String,
    /// The Manager's fixed directory, where the agent runs `in_place`.
    pub workdir: PathBuf,
    /// `manager.account`, when set.
    pub account: Option<String>,
    /// Where each process's feed-stage state directory is made
    /// (claude-code-acp only).
    pub feed_state_root: PathBuf,
    /// Where each process's stderr is logged.
    pub log_dir: PathBuf,
    /// The limit on one ACP request. The host bounds its own requests
    /// separately; this one only has to be no shorter than a fork's turn.
    pub request_timeout: Duration,
    /// Makes the Manager session's row before the launch, which reads it
    /// ([`ManagerSessionRecorder::open_manager`]); `None` makes none.
    pub recorder: Option<Arc<dyn ManagerSessionRecorder>>,
    /// The environment overrides every agent the server spawns gets
    /// ([`crate::config::ExecutionConfig::agent_env_overrides`]): the Manager's
    /// process is one of them, so it sees the same state roots, credentials
    /// and capture settings as the executor's launches.
    pub env: Vec<(String, String)>,
}

impl AhAgentStartStarter {
    /// The feed-stage state directory of the process whose Manager session
    /// is `session`.
    pub fn feed_state_dir(&self, session: &str) -> PathBuf {
        self.feed_state_root.join(session)
    }

    /// The log agy writes for the process whose Manager session is `session`
    /// (agy only): `manager.acp-command`'s own `--log-file` when it names one,
    /// else one in [`Self::log_dir`] that [`Self::acp_command_for`] adds.
    pub fn agy_log(&self, session: &str) -> PathBuf {
        agy_log_file_arg(&self.acp_command)
            .unwrap_or_else(|| self.log_dir.join(format!("{session}.agy.log")))
    }

    /// The ACP command the process whose Manager session is `session` runs:
    /// `manager.acp-command`, and for agy with `--log-file` added when it
    /// names none, since the fork reads the language server's port from it.
    pub fn acp_command_for(&self, session: &str) -> String {
        if self.kind != ManagerAcpAgentKind::Agy || agy_log_file_arg(&self.acp_command).is_some() {
            return self.acp_command.clone();
        }
        // A command that does not parse is left as it is: the launch refuses
        // it with its own error.
        let Ok(mut command) = AcpLaunchCommand::from_command_string(&self.acp_command) else {
            return self.acp_command.clone();
        };
        command.args.push(AGY_LOG_FILE_FLAG.to_string());
        command.args.push(self.agy_log(session).display().to_string());
        command.to_command_string()
    }

    /// The `ah` arguments that start the process whose Manager session is
    /// `session` (`notes/manager-acp-host-launch.md`).
    pub fn args(&self, session: &str) -> Vec<String> {
        let mut args: Vec<String> = [
            "agent",
            "start",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            &self.acp_command_for(session),
            "--acp-stdio",
            "--non-interactive",
            // The host runs unsandboxed (notes/manager-acp-host-launch.md: "no
            // sandbox"); `ah agent start` defaults to the `local` sandbox
            // profile since Sandbox Profiles SBP-M3, and a launch that needs
            // the host names `disabled` explicitly (decided 2026-12-01,
            // `specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared
            // Flags), so it is said here.
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--cwd",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        args.push(self.workdir.display().to_string());
        // The launch's session, which names its capture directory, is the
        // Manager session.
        args.extend(["--session-id".to_string(), session.to_string()]);
        if let Some(account) = &self.account {
            args.extend(["--account".to_string(), account.clone()]);
        }
        match self.kind {
            ManagerAcpAgentKind::ClaudeCodeAcp => {
                let spec = serde_json::json!({
                    "role": "host",
                    "state_dir": self.feed_state_dir(session),
                });
                args.extend(["--manager-feed".to_string(), spec.to_string()]);
            }
            ManagerAcpAgentKind::Agy => {
                let rules = serde_json::json!({
                    "rules": ["agy_conversation_id", "agy_fork_notice"],
                });
                args.extend(["--prefix-normalization".to_string(), rules.to_string()]);
            }
        }
        args
    }

    /// The `_meta` each session is opened with: claude-code-acp sees only
    /// the MCP servers the host names (`FM-AREQ38`).
    fn session_meta(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        match self.kind {
            ManagerAcpAgentKind::ClaudeCodeAcp => serde_json::json!({
                "claudeCode": {"options": {"strictMcpConfig": true}},
            })
            .as_object()
            .cloned(),
            ManagerAcpAgentKind::Agy => None,
        }
    }
}

#[async_trait]
impl ManagerAcpAgentStarter for AhAgentStartStarter {
    async fn start(&self) -> anyhow::Result<StartedAgent> {
        let session = uuid::Uuid::new_v4().to_string();
        // claude-code-acp's capture wrapper reads the sessions the host
        // registers from a state directory of the process's own, removed
        // when the process ends (`AcpForkHostAgent::shutdown`), when its
        // launch fails, or, left by a previous run, at install
        // (`sweep_feed_state_root`).
        let feed_state = (self.kind == ManagerAcpAgentKind::ClaudeCodeAcp)
            .then(|| self.feed_state_dir(&session));
        if let Some(dir) = &feed_state {
            create_private_dir(dir)?;
        }
        // Removed if the start fails or is cancelled (the host drops a start
        // it gives up on, so this guard's drop is the only code that runs).
        let mut unlaunched = UnlaunchedFeedState(feed_state.clone());
        let started = self.start_in(session, feed_state).await?;
        unlaunched.0 = None;
        Ok(started)
    }
}

/// Removes the feed state directory of a launch that failed or was
/// cancelled, when dropped still holding it. Synchronous: the directory is
/// empty or nearly (the host registers nothing before the process runs),
/// and a drop cannot wait.
struct UnlaunchedFeedState(Option<PathBuf>);

impl Drop for UnlaunchedFeedState {
    fn drop(&mut self) {
        let Some(dir) = self.0.take() else {
            return;
        };
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(dir = %dir.display(), %error, "could not remove an unlaunched Manager ACP process's feed state");
            }
        }
    }
}

impl AhAgentStartStarter {
    /// [`ManagerAcpAgentStarter::start`] once the process's state directory
    /// (`feed_state`, claude-code-acp's) exists.
    async fn start_in(
        &self,
        session: String,
        feed_state: Option<PathBuf>,
    ) -> anyhow::Result<StartedAgent> {
        if let Some(recorder) = &self.recorder {
            recorder
                .open_manager(&session)
                .await
                .map_err(|error| error.context("could not record the Manager session"))?;
        }
        // The row was made for this launch: a launch that fails, or that the
        // host gives up on (it bounds a start by its feed limit, and drops
        // this future when it passes), fails it.
        let mut unlaunched = UnlaunchedRow {
            recorder: self.recorder.clone(),
            session: session.clone(),
        };
        match self.launch(&session, feed_state).await {
            Ok(started) => {
                unlaunched.recorder = None;
                Ok(started)
            }
            Err(error) => {
                if let Some(recorder) = unlaunched.recorder.take() {
                    recorder.close(&session, ah_rest_api_contract::SessionStatus::Failed).await;
                }
                Err(error)
            }
        }
    }
}

/// Fails the Manager session row of a launch that was cancelled before it
/// finished, when dropped while still holding the recorder. The close runs
/// on a task of its own, since a drop cannot wait; with no runtime left
/// (the server is shutting down) the row stays, and the next install ends
/// it as a leftover.
struct UnlaunchedRow {
    recorder: Option<Arc<dyn ManagerSessionRecorder>>,
    session: String,
}

impl Drop for UnlaunchedRow {
    fn drop(&mut self) {
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        let session = std::mem::take(&mut self.session);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                recorder.close(&session, ah_rest_api_contract::SessionStatus::Failed).await;
            });
        }
    }
}

/// `env` with [`ah_domain_types::ORIGIN_FRONT_END_ENV`] set to `manager`
/// (`specs/Session-Lifecycle.md` FES-AREQ10): the Manager's session records
/// it, and so does every worker its agent starts with an `ah` launcher.
fn manager_origin_env(env: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = env
        .iter()
        .filter(|(key, _)| key != ah_domain_types::ORIGIN_FRONT_END_ENV)
        .cloned()
        .collect();
    env.push((
        ah_domain_types::ORIGIN_FRONT_END_ENV.to_string(),
        ah_domain_types::OriginFrontEnd::Manager.to_string(),
    ));
    env
}

impl AhAgentStartStarter {
    /// How the process whose Manager session is `session` is started.
    /// The launch of the Manager's agent: this server's `ah agent start`,
    /// which runs the agent and the commands it chooses in the Manager's
    /// directory. It gets only the allow-listed part of the server's
    /// environment (`server_secrets::allow_list_removals`, security follow-up
    /// layer 1), then the server's agent environment overrides and the Manager
    /// origin, which the allow-list does not limit. The removals are taken here,
    /// right before [`AcpForkHost::start`].
    fn host_config(&self, session: &str) -> AcpHostConfig {
        AcpHostConfig {
            program: self.ah.clone(),
            args: self.args(session),
            env: manager_origin_env(&self.env),
            env_remove: ah_core::server_secrets::allow_list_removals(),
            working_dir: self.workdir.clone(),
            stderr_log: Some(self.log_dir.join(format!("{session}.stderr.log"))),
            request_timeout: self.request_timeout,
        }
    }

    /// Launch the process whose Manager session is `session`, with
    /// `feed_state` its state directory, when it has one.
    async fn launch(
        &self,
        session: &str,
        feed_state: Option<PathBuf>,
    ) -> anyhow::Result<StartedAgent> {
        let session = session.to_string();
        std::fs::create_dir_all(&self.log_dir).map_err(|error| {
            anyhow::anyhow!("could not create {}: {error}", self.log_dir.display())
        })?;
        let mut host = AcpForkHost::start(self.host_config(&session))
            .await
            .map_err(|error| error.context("could not start the Manager's ACP agent"))?;
        if let Some(meta) = self.session_meta() {
            host = host.with_session_meta(meta);
        }
        let agent: Arc<dyn ManagerAcpAgent> = match self.kind {
            ManagerAcpAgentKind::ClaudeCodeAcp => Arc::new(AcpForkHostAgent {
                host,
                cwd: self.workdir.clone(),
                feed_state,
            }),
            ManagerAcpAgentKind::Agy => Arc::new(AgyForkAgent::new(
                host,
                self.workdir.clone(),
                self.agy_log(&session),
            )),
        };
        Ok(StartedAgent {
            agent,
            manager_session: session,
        })
    }
}

/// Registers the host's sessions with the proxy's feed stage, as files in
/// the state directory of the process whose Manager session they belong
/// to ([`AhAgentStartStarter::feed_state_dir`]), which the process's capture
/// wrapper reads (`ah_domain_types::manager_feed::register_host_session`).
#[derive(Debug, Clone)]
pub struct StateDirRegistry {
    /// [`AhAgentStartStarter::feed_state_root`].
    pub feed_state_root: PathBuf,
}

impl StateDirRegistry {
    async fn register(
        &self,
        manager_session: &str,
        session: ah_domain_types::manager_feed::HostSession,
    ) -> anyhow::Result<()> {
        let state_dir = self.feed_state_root.join(manager_session);
        // A small file written atomically: off the async runtime's threads.
        tokio::task::spawn_blocking(move || {
            ah_domain_types::manager_feed::register_host_session(&state_dir, &session).map_err(
                |error| {
                    anyhow::anyhow!(
                        "could not register {} in {}: {error}",
                        session.conversation(),
                        state_dir.display()
                    )
                },
            )
        })
        .await
        .map_err(|error| anyhow::anyhow!("the feed-stage registration panicked: {error}"))?
    }
}

#[async_trait]
impl HostSessionRegistry for StateDirRegistry {
    async fn register_baseline(
        &self,
        manager_session: &str,
        conversation: &str,
    ) -> anyhow::Result<()> {
        let session = ah_domain_types::manager_feed::HostSession::Baseline {
            conversation: conversation.to_string(),
        };
        self.register(manager_session, session).await
    }

    async fn register_fork(
        &self,
        manager_session: &str,
        fork: &str,
        baseline: &str,
    ) -> anyhow::Result<()> {
        let session = ah_domain_types::manager_feed::HostSession::Fork {
            conversation: fork.to_string(),
            baseline: baseline.to_string(),
        };
        self.register(manager_session, session).await
    }
}

/// Make `dir` (and any missing parents), and restrict `dir` itself to this
/// user.
fn create_private_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)
        .map_err(|error| anyhow::anyhow!("could not create {}: {error}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| anyhow::anyhow!("could not restrict {}: {error}", dir.display()))?;
    }
    Ok(())
}

/// Remove a process's feed state directory, off the async runtime's threads.
/// Best effort: a directory that cannot be removed is reported and left for
/// the next install's sweep.
async fn remove_feed_state_dir(dir: &Path) {
    let dir = dir.to_path_buf();
    let removed = tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err((dir, error)),
        _ => Ok(()),
    })
    .await;
    if let Ok(Err((dir, error))) = removed {
        tracing::warn!(dir = %dir.display(), %error, "could not remove a Manager ACP process's feed state");
    }
}

/// Remove every process's feed state directory under `root` (the ACP host's
/// [`AhAgentStartStarter::feed_state_root`]). Called at install, before the
/// host starts a process: what is there then was left by a previous run,
/// whose processes have ended or are ended as leftovers, and whose
/// registrations nothing reads any more. Best effort, like
/// [`remove_feed_state_dir`].
pub fn sweep_feed_state_root(root: &Path) {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            tracing::warn!(root = %root.display(), %error, "could not list the Manager ACP host's feed state");
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let removed = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(error) = removed {
            tracing::warn!(path = %path.display(), %error, "could not remove a previous run's Manager feed state");
        }
    }
}

/// The Manager's ACP agent over its stdio: claude-code-acp, forking with
/// `session/fork`.
pub struct AcpForkHostAgent {
    host: AcpForkHost,
    /// The directory every session is opened in.
    cwd: PathBuf,
    /// The process's feed state directory, removed once it has stopped.
    feed_state: Option<PathBuf>,
}

#[async_trait]
impl ManagerAcpAgent for AcpForkHostAgent {
    async fn new_session(&self) -> anyhow::Result<String> {
        self.host.new_session(&self.cwd).await
    }

    async fn prompt(&self, session: &str, text: &str) -> anyhow::Result<AcpTurn> {
        let outcome = self.host.prompt(session, text).await?;
        Ok(AcpTurn {
            text: outcome.text,
            stop_reason: outcome.stop_reason,
            updates: outcome.updates,
        })
    }

    async fn fork(&self, baseline: &str) -> anyhow::Result<String> {
        self.host.fork_session(baseline, &self.cwd).await
    }

    async fn close(&self, session: &str) {
        if let Err(error) = self.host.close_session(session).await {
            tracing::warn!(%session, "could not close a Manager ACP session: {error:#}");
        }
    }

    fn is_alive(&self) -> bool {
        !self.host.output_closed()
    }

    async fn shutdown(&self) {
        if let Err(error) = self.host.shutdown(SHUTDOWN_GRACE).await {
            tracing::warn!("could not stop the Manager's ACP agent: {error:#}");
        }
        // Once the process (and with it its capture wrapper) has stopped,
        // nothing reads its registrations any more.
        if let Some(dir) = &self.feed_state {
            remove_feed_state_dir(dir).await;
        }
    }
}

/// The value of `--log-file` in an agy command line, when it has one
/// (`--log-file <path>` or `--log-file=<path>`).
fn agy_log_file_arg(command: &str) -> Option<PathBuf> {
    let command = AcpLaunchCommand::from_command_string(command).ok()?;
    let mut words = command.args.iter();
    while let Some(word) = words.next() {
        if word == AGY_LOG_FILE_FLAG {
            return words.next().map(PathBuf::from);
        }
        if let Some(path) =
            word.strip_prefix(AGY_LOG_FILE_FLAG).and_then(|rest| rest.strip_prefix('='))
        {
            return Some(PathBuf::from(path));
        }
    }
    None
}

/// The Manager's ACP agent when it is agy, which serves no `session/fork`:
/// a fork is made through the language server the agy process runs
/// (`specs/Manager-Agent.md` § "The long-lived ACP agent host", "Forks
/// through the agent's own fork").
pub struct AgyForkAgent {
    host: AcpForkHost,
    /// The directory every session is opened in.
    cwd: PathBuf,
    /// The log naming the language server's port.
    log: PathBuf,
    /// The language server, found on the first fork.
    server: tokio::sync::OnceCell<AgyLanguageServer>,
}

impl AgyForkAgent {
    /// The agent over `host`, an `agy acp` process started with
    /// `--log-file <log>`, opening every session in `cwd`.
    pub fn new(host: AcpForkHost, cwd: PathBuf, log: PathBuf) -> Self {
        Self {
            host,
            cwd,
            log,
            server: tokio::sync::OnceCell::new(),
        }
    }

    /// The model `session` runs on, when agy reported it.
    pub fn session_model(&self, session: &str) -> Option<String> {
        self.host.session_model(session)
    }

    async fn server(&self) -> anyhow::Result<&AgyLanguageServer> {
        self.server
            .get_or_try_init(|| AgyLanguageServer::from_log(&self.log, AGY_LANGUAGE_SERVER_WAIT))
            .await
    }
}

#[async_trait]
impl ManagerAcpAgent for AgyForkAgent {
    async fn new_session(&self) -> anyhow::Result<String> {
        self.host.new_session(&self.cwd).await
    }

    async fn prompt(&self, session: &str, text: &str) -> anyhow::Result<AcpTurn> {
        let outcome = self.host.prompt(session, text).await?;
        Ok(AcpTurn {
            text: outcome.text,
            stop_reason: outcome.stop_reason,
            updates: outcome.updates,
        })
    }

    /// `ForkConversation` at the baseline's last step, `session/load` of the
    /// new conversation, and, since a loaded conversation starts on agy's
    /// default model, `session/set_model` to the baseline's model when agy
    /// reports one and the fork is not on it.
    async fn fork(&self, baseline: &str) -> anyhow::Result<String> {
        let fork = self.server().await?.fork_conversation(baseline, &self.cwd).await?;
        self.host.load_session(&fork, &self.cwd).await?;
        if let Some(model) = self.host.session_model(baseline) {
            if self.host.session_model(&fork).as_deref() != Some(model.as_str()) {
                self.host.set_model(&fork, &model).await?;
            }
        }
        Ok(fork)
    }

    /// Delete the fork's conversation, then drop it from the ACP client.
    async fn close(&self, session: &str) {
        match self.server().await {
            Ok(server) => {
                if let Err(error) = server.delete_conversation(session).await {
                    tracing::warn!(%session, "could not delete a Manager agy fork: {error:#}");
                }
            }
            Err(error) => {
                tracing::warn!(%session, "could not reach agy's language server: {error:#}");
            }
        }
        if let Err(error) = self.host.close_session(session).await {
            tracing::warn!(%session, "could not close a Manager ACP session: {error:#}");
        }
    }

    fn is_alive(&self) -> bool {
        !self.host.output_closed()
    }

    async fn shutdown(&self) {
        if let Err(error) = self.host.shutdown(SHUTDOWN_GRACE).await {
            tracing::warn!("could not stop the Manager's ACP agent: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn starter(kind: ManagerAcpAgentKind) -> AhAgentStartStarter {
        AhAgentStartStarter {
            ah: "/opt/ah/bin/ah".into(),
            kind,
            acp_command: "claude-code-acp".into(),
            workdir: "/srv/manager".into(),
            account: Some("work".into()),
            feed_state_root: "/var/lib/ah/manager-acp-host".into(),
            log_dir: "/var/log/ah/manager-acp-host".into(),
            request_timeout: Duration::from_secs(1800),
            recorder: None,
            env: vec![("AH_HOME".into(), "/srv/ah-home".into())],
        }
    }

    /// The process gets the server's agent environment overrides, as every
    /// agent the executor launches does.
    #[test]
    fn the_process_gets_the_servers_agent_environment() {
        let config = starter(ManagerAcpAgentKind::ClaudeCodeAcp).host_config("m-3");
        // And the Manager origin its session and workers record (FES-AREQ10).
        assert_eq!(
            config.env,
            [
                ("AH_HOME".to_string(), "/srv/ah-home".to_string()),
                (
                    ah_domain_types::ORIGIN_FRONT_END_ENV.to_string(),
                    "manager".to_string()
                ),
            ]
        );
        assert_eq!(config.program, std::path::Path::new("/opt/ah/bin/ah"));
        assert_eq!(config.working_dir, std::path::Path::new("/srv/manager"));
    }

    /// The Manager's agent gets only the allow-listed part of the server's
    /// environment: no server secret (one the start-up removal left in place
    /// too), no host variable outside the list, no `AH_*` name that only looks
    /// like a secret's, and not systemd's `CREDENTIALS_DIRECTORY`. It does get
    /// what its `ah` reads to find the hub's state (`PATH`, `HOME`, ordinary
    /// `AH_*` settings such as `AH_HUB_STATE_DIR` and `AH_SOCKET_DIR`), the Nix
    /// locale and time-zone paths (`LOCALE_ARCHIVE`, `TZDIR`), and the
    /// server's agent environment overrides with the Manager origin. A
    /// stand-in agent records its environment. Revert check: without the
    /// removals it fails.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn the_managers_agent_gets_only_the_allow_listed_environment() {
        use std::os::unix::fs::PermissionsExt as _;
        const PLANTED: &[(&str, &str)] = &[
            ("AH_VAULT_PASSPHRASE", "planted-server-secret-9a3f"),
            ("AH_FUTURE_SECRET_TOKEN", "planted-future-token-9a3f"),
            ("HUB_HOST_ONLY_SETTING", "planted-host-setting-9a3f"),
            ("CREDENTIALS_DIRECTORY", "/planted/credentials-9a3f"),
            ("AH_HUB_STATE_DIR", "/planted/hub-state-9a3f"),
            ("AH_SOCKET_DIR", "/planted/sockets-9a3f"),
            ("LOCALE_ARCHIVE", "/planted/locale-archive-9a3f"),
            ("TZDIR", "/planted/zoneinfo-9a3f"),
        ];
        let dir = tempfile::tempdir().expect("a temporary directory");
        let record = dir.path().join("environment");
        let agent = dir.path().join("agent.sh");
        std::fs::write(&agent, format!("#!/bin/sh\nenv > '{}'\n", record.display()))
            .expect("write the stand-in agent");
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in agent executable");
        let mut starter = starter(ManagerAcpAgentKind::Agy);
        starter.ah = agent;
        starter.workdir = dir.path().to_path_buf();
        starter.log_dir = dir.path().to_path_buf();
        starter.request_timeout = Duration::from_secs(10);
        let previous: Vec<_> = PLANTED
            .iter()
            .map(|(name, _)| (*name, ah_proc_contain::server_secrets::var_os(name)))
            .collect();
        for (name, value) in PLANTED {
            // SAFETY: `serial(env)`; restored below.
            unsafe { std::env::set_var(name, value) };
        }
        // The stand-in exits after recording, so the ACP handshake fails; only
        // the record matters.
        let started = AcpForkHost::start(starter.host_config("m-env")).await;
        for (name, value) in previous {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        drop(started);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let environment = loop {
            match std::fs::read_to_string(&record) {
                Ok(text) if !text.is_empty() => break text,
                _ if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                other => panic!("the stand-in agent recorded no environment: {other:?}"),
            }
        };
        let has =
            |name: &str| environment.lines().any(|line| line.starts_with(&format!("{name}=")));
        for name in [
            "AH_VAULT_PASSPHRASE",
            "AH_FUTURE_SECRET_TOKEN",
            "HUB_HOST_ONLY_SETTING",
            "CREDENTIALS_DIRECTORY",
        ] {
            assert!(
                !has(name),
                "the Manager's agent gets only the allow-listed environment, not {name}: \
                 {environment}"
            );
        }
        assert!(
            has("PATH"),
            "PATH reaches the Manager's agent: {environment}"
        );
        if std::env::var_os("HOME").is_some() {
            assert!(
                has("HOME"),
                "HOME reaches the Manager's agent: {environment}"
            );
        }
        for line in [
            "AH_HUB_STATE_DIR=/planted/hub-state-9a3f",
            "AH_SOCKET_DIR=/planted/sockets-9a3f",
            "LOCALE_ARCHIVE=/planted/locale-archive-9a3f",
            "TZDIR=/planted/zoneinfo-9a3f",
            "AH_HOME=/srv/ah-home",
        ] {
            assert!(
                environment.lines().any(|have| have == line),
                "the Manager's agent gets {line}: {environment}"
            );
        }
        assert!(
            environment
                .lines()
                .any(|line| line == format!("{}=manager", ah_domain_types::ORIGIN_FRONT_END_ENV)),
            "the Manager origin reaches the Manager's agent: {environment}"
        );
    }

    /// claude-code-acp starts as the agreed command line: an ACP launch that
    /// hands over its stdio, under the Manager session, on the Manager's
    /// account, with the feed stage in role `host` and a state directory of
    /// its own (`notes/manager-acp-host-launch.md`).
    #[test]
    fn claude_code_acp_starts_with_the_agreed_command_line() {
        let args = starter(ManagerAcpAgentKind::ClaudeCodeAcp).args("m-1");
        // The state directory is joined with the host's separator.
        let state_dir = std::path::Path::new("/var/lib/ah/manager-acp-host").join("m-1");
        let feed = serde_json::json!({"role": "host", "state_dir": state_dir}).to_string();
        let feed = feed.as_str();
        assert_eq!(
            args,
            [
                "agent",
                "start",
                "--agent",
                "acp",
                "--acp-agent-cmd",
                "claude-code-acp",
                "--acp-stdio",
                "--non-interactive",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--cwd",
                "/srv/manager",
                "--session-id",
                "m-1",
                "--account",
                "work",
                "--manager-feed",
                feed,
            ]
        );
    }

    /// agy registers nothing with the feed stage; its requests are
    /// normalized instead.
    #[test]
    fn agy_starts_with_prefix_normalization_and_no_feed_stage() {
        let mut agy = starter(ManagerAcpAgentKind::Agy);
        agy.account = None;
        let args = agy.args("m-2");
        assert!(!args.iter().any(|arg| arg == "--manager-feed" || arg == "--account"));
        let at = args.iter().position(|arg| arg == "--prefix-normalization").expect("normalized");
        assert_eq!(
            args[at + 1],
            r#"{"rules":["agy_conversation_id","agy_fork_notice"]}"#
        );
    }

    /// agy's command gets a log file in the log directory, which the fork
    /// reads the language server's port from; a command that names its own
    /// keeps it, and claude-code-acp's command is left as configured.
    #[test]
    fn agy_logs_where_its_fork_reads_the_language_servers_port() {
        let mut agy = starter(ManagerAcpAgentKind::Agy);
        agy.acp_command = "agy acp --disable-telemetry".into();
        let args = agy.args("m-4");
        let at = args.iter().position(|arg| arg == "--acp-agent-cmd").expect("command");
        let command = AcpLaunchCommand::from_command_string(&args[at + 1]).expect("parses");
        assert_eq!(command.binary, std::path::Path::new("agy"));
        // Joined with the host's separator.
        let log = std::path::Path::new("/var/log/ah/manager-acp-host")
            .join("m-4.agy.log")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            command.args,
            ["acp", "--disable-telemetry", "--log-file", log.as_str()]
        );
        assert_eq!(
            agy.agy_log("m-4"),
            std::path::Path::new("/var/log/ah/manager-acp-host/m-4.agy.log")
        );

        for own in [
            "agy acp --log-file /srv/agy.log",
            "agy acp --log-file=/srv/agy.log",
        ] {
            agy.acp_command = own.into();
            assert_eq!(agy.acp_command_for("m-4"), own);
            assert_eq!(agy.agy_log("m-4"), std::path::Path::new("/srv/agy.log"));
        }

        let claude = starter(ManagerAcpAgentKind::ClaudeCodeAcp);
        assert_eq!(claude.acp_command_for("m-4"), "claude-code-acp");
    }

    /// Records only which sessions were opened and closed: the test is about
    /// the starter's bookkeeping, not the store, which
    /// `manager_acp_recorder`'s tests run against the real one.
    #[derive(Default)]
    struct OpenCloseRecorder {
        opened: std::sync::Mutex<Vec<String>>,
        closed: std::sync::Mutex<Vec<(String, ah_rest_api_contract::SessionStatus)>>,
    }

    #[async_trait]
    impl ManagerSessionRecorder for OpenCloseRecorder {
        async fn open_manager(&self, session: &str) -> anyhow::Result<()> {
            self.opened.lock().unwrap().push(session.to_string());
            Ok(())
        }
        async fn open_fork(&self, _: &str, _: &str) -> anyhow::Result<String> {
            anyhow::bail!("not used")
        }
        async fn record_prompt(&self, _: &str, _: &str) -> anyhow::Result<()> {
            Ok(())
        }
        async fn record_turn(&self, _: &str, _: &AcpTurn) -> anyhow::Result<()> {
            Ok(())
        }
        async fn close(&self, session: &str, status: ah_rest_api_contract::SessionStatus) {
            self.closed.lock().unwrap().push((session.to_string(), status));
        }
        async fn events(&self, _: &str) -> anyhow::Result<Vec<ah_rest_api_contract::SessionEvent>> {
            Ok(Vec::new())
        }
        async fn status(
            &self,
            _: &str,
        ) -> anyhow::Result<Option<ah_rest_api_contract::SessionStatus>> {
            Ok(None)
        }
        async fn subscribe(
            &self,
            _: &str,
        ) -> Option<tokio::sync::broadcast::Receiver<ah_rest_api_contract::SessionEvent>> {
            None
        }
        fn now_ms(&self) -> u64 {
            0
        }
    }

    /// A launch the host gives up on (its agent never answers `initialize`,
    /// and the start's future is dropped at the host's limit) fails the
    /// Manager session row it made, rather than leaving it running.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_the_host_gives_up_on_fails_its_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Stands in for `ah`: keeps its output open and never answers. The
        // host kills its process group when the start is dropped.
        let ah = dir.path().join("ah");
        std::fs::write(&ah, "#!/bin/sh\nexec sleep 600\n").expect("script");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ah, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let recorder = Arc::new(OpenCloseRecorder::default());
        let mut starter = starter(ManagerAcpAgentKind::ClaudeCodeAcp);
        starter.ah = ah;
        starter.workdir = dir.path().to_path_buf();
        starter.feed_state_root = dir.path().join("feed");
        starter.log_dir = dir.path().join("logs");
        starter.recorder = Some(recorder.clone());
        let given_up = tokio::time::timeout(Duration::from_millis(500), starter.start()).await;
        assert!(
            given_up.is_err(),
            "the scripted agent never answers: {:?}",
            given_up.map(|started| started.map(|started| started.manager_session))
        );
        let opened = recorder.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 1, "the row was made before the launch");
        // The close runs on a task of its own.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let closed = recorder.closed.lock().unwrap().clone();
            if !closed.is_empty() {
                assert_eq!(
                    closed,
                    [(
                        opened[0].clone(),
                        ah_rest_api_contract::SessionStatus::Failed
                    )]
                );
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the row was never failed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The abandoned process's feed state went with it; its root was made
        // for it, so the directory did exist.
        assert!(
            dir.path().join("feed").is_dir(),
            "the feed state root was made"
        );
        assert!(
            !dir.path().join("feed").join(&opened[0]).exists(),
            "an abandoned launch leaves no feed state"
        );
    }

    /// A stand-in `ah` in `dir` that answers every JSON-RPC request on its
    /// stdin with an `initialize`-shaped result carrying the request's id:
    /// enough for the host to start and stop a process. A real agent would
    /// need a provider; what is tested is the launch's own bookkeeping.
    // Unix only: the stand-in is a `/bin/sh` script.
    #[cfg(unix)]
    fn answering_ah(dir: &Path) -> PathBuf {
        let ah = dir.join("ah");
        std::fs::write(
            &ah,
            "#!/bin/sh\nwhile IFS= read -r line; do\n  \
             id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n  \
             [ -n \"$id\" ] && printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"loadSession\":true,\"sessionCapabilities\":{\"fork\":{}}}}}\\n' \"$id\"\n\
             done\n",
        )
        .expect("script");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&ah, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        ah
    }

    /// A claude-code-acp process's feed state directory is made for it and
    /// removed once it has stopped (`specs/Manager-Agent.md` § The long-lived
    /// ACP agent host, "The wrapper's role").
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stopped_process_leaves_no_feed_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut starter = starter(ManagerAcpAgentKind::ClaudeCodeAcp);
        starter.ah = answering_ah(dir.path());
        starter.workdir = dir.path().to_path_buf();
        starter.feed_state_root = dir.path().join("feed");
        starter.log_dir = dir.path().join("logs");
        starter.recorder = None;
        let started = tokio::time::timeout(Duration::from_secs(30), starter.start())
            .await
            .expect("the stand-in answers")
            .expect("the process starts");
        let state = dir.path().join("feed").join(&started.manager_session);
        assert!(state.is_dir(), "the running process has its feed state");
        started.agent.shutdown().await;
        assert!(
            !state.exists(),
            "the stopped process's feed state was removed"
        );
    }

    /// At install, what a previous run left under the feed state root is
    /// removed, files and directories alike; a root that does not exist yet
    /// is not an error.
    #[test]
    fn the_install_sweep_removes_a_previous_runs_feed_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("acp-host");
        sweep_feed_state_root(&root);
        assert!(!root.exists(), "nothing is made for an absent root");
        std::fs::create_dir_all(root.join("a/sessions")).expect("dir");
        std::fs::write(root.join("a/sessions/x.json"), "{}").expect("file");
        std::fs::create_dir_all(root.join("b")).expect("dir");
        std::fs::write(root.join("stray"), "").expect("file");
        sweep_feed_state_root(&root);
        assert!(root.is_dir(), "the root itself stays");
        assert_eq!(std::fs::read_dir(&root).expect("list").count(), 0);
    }

    /// Only claude-code-acp's sessions carry the strict MCP option.
    #[test]
    fn claude_code_acp_sessions_see_only_the_hosts_mcp_servers() {
        let meta = starter(ManagerAcpAgentKind::ClaudeCodeAcp).session_meta().expect("meta");
        assert_eq!(
            serde_json::Value::Object(meta),
            serde_json::json!({"claudeCode": {"options": {"strictMcpConfig": true}}})
        );
        assert!(starter(ManagerAcpAgentKind::Agy).session_meta().is_none());
    }

    /// The registry writes what the feed stage reads, in the state
    /// directory the starter gave the process (real files, the proxy's own
    /// reader).
    #[tokio::test]
    async fn registrations_land_where_the_processs_feed_stage_reads_them() {
        use ah_domain_types::manager_feed::{HostSession, read_host_session};
        let root = tempfile::tempdir().expect("tempdir");
        let registry = StateDirRegistry {
            feed_state_root: root.path().to_path_buf(),
        };
        let baseline = "6f9a1c2e-1111-4222-8333-944455556666";
        let fork = "7a0b2d3f-2222-4333-9444-a55566667777";
        let state_dir = root.path().join("m-1");
        create_private_dir(&state_dir).expect("state dir");
        registry.register_baseline("m-1", baseline).await.expect("baseline");
        registry.register_fork("m-1", fork, baseline).await.expect("fork");
        assert_eq!(
            read_host_session(&state_dir, baseline).expect("read"),
            Some(HostSession::Baseline {
                conversation: baseline.to_string()
            })
        );
        assert_eq!(
            read_host_session(&state_dir, fork).expect("read"),
            Some(HostSession::Fork {
                conversation: fork.to_string(),
                baseline: baseline.to_string()
            })
        );
        // Another process's state directory holds none of them.
        let other = root.path().join("m-2");
        create_private_dir(&other).expect("other");
        assert_eq!(read_host_session(&other, baseline).expect("read"), None);
    }
}
