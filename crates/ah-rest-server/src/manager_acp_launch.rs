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
//! ☐ agy forks through its language server's `ForkConversation`, then
//! `session/load`, not `session/fork`. Its agent is not built yet; its
//! starter's command line is.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_agents::agent_fork::acp_host::{AcpForkHost, AcpHostConfig};
use async_trait::async_trait;

use crate::manager_acp_host::{
    AcpTurn, HostSessionRegistry, ManagerAcpAgent, ManagerAcpAgentStarter, ManagerSessionRecorder,
    StartedAgent,
};

/// How long a stopping agent is given to exit after its stdin closes,
/// before its process group is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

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

    /// The `ah` arguments that start the process whose Manager session is
    /// `session` (`notes/manager-acp-host-launch.md`).
    pub fn args(&self, session: &str) -> Vec<String> {
        let mut args: Vec<String> = [
            "agent",
            "start",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            &self.acp_command,
            "--acp-stdio",
            "--non-interactive",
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
        // Refused before anything starts.
        anyhow::ensure!(
            self.kind == ManagerAcpAgentKind::ClaudeCodeAcp,
            "the Manager's agy host is not built yet: agy forks through ForkConversation, \
             which its agent does not drive yet"
        );
        let session = uuid::Uuid::new_v4().to_string();
        if self.kind == ManagerAcpAgentKind::ClaudeCodeAcp {
            create_private_dir(&self.feed_state_dir(&session))?;
        }
        if let Some(recorder) = &self.recorder {
            recorder
                .open_manager(&session)
                .await
                .map_err(|error| error.context("could not record the Manager session"))?;
        }
        match self.launch(&session).await {
            Ok(started) => Ok(started),
            Err(error) => {
                // The row was made for a launch that did not happen.
                if let Some(recorder) = &self.recorder {
                    recorder.close(&session, ah_rest_api_contract::SessionStatus::Failed).await;
                }
                Err(error)
            }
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
    /// How the process whose Manager session is `session` is started: this
    /// server's `ah agent start`, which runs the agent and the commands it
    /// chooses in the Manager's directory. It gets only the allow-listed part
    /// of the server's environment (`server_secrets::allow_list_removals`),
    /// then the server's agent environment overrides and the Manager origin,
    /// which the allow-list does not limit. The removals are taken here, right
    /// before [`AcpForkHost::start`].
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

    /// Launch the process whose Manager session is `session`.
    async fn launch(&self, session: &str) -> anyhow::Result<StartedAgent> {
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
        Ok(StartedAgent {
            agent: Arc::new(AcpForkHostAgent {
                host,
                cwd: self.workdir.clone(),
            }),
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

/// The Manager's ACP agent over its stdio: claude-code-acp, forking with
/// `session/fork`.
pub struct AcpForkHostAgent {
    host: AcpForkHost,
    /// The directory every session is opened in.
    cwd: PathBuf,
}

#[async_trait]
impl ManagerAcpAgent for AcpForkHostAgent {
    async fn new_session(&self) -> anyhow::Result<String> {
        self.host.new_session(&self.cwd).await
    }

    /// ☐ The turn's updates are not collected: `AcpForkHost::prompt` keeps
    /// only the reply's text, so the recorder records the text and the end.
    async fn prompt(&self, session: &str, text: &str) -> anyhow::Result<AcpTurn> {
        let outcome = self.host.prompt(session, text).await?;
        Ok(AcpTurn {
            text: outcome.text,
            stop_reason: outcome.stop_reason,
            updates: Vec::new(),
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
            // Secret-looking but unclassified on this line (the base scan
            // lists it): the allow-list keeps it out all the same.
            ("MCODE_PROVIDER_API_KEY", "planted-provider-key-9a3f"),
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
        let mut starter = starter(ManagerAcpAgentKind::ClaudeCodeAcp);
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
            "MCODE_PROVIDER_API_KEY",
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

    /// The process gets the server's agent environment overrides, as every
    /// agent the executor launches does.
    #[test]
    fn the_process_gets_the_servers_agent_environment() {
        let config = starter(ManagerAcpAgentKind::ClaudeCodeAcp).host_config("m-3");
        assert_eq!(
            config.env,
            [("AH_HOME".to_string(), "/srv/ah-home".to_string())]
        );
        assert_eq!(config.program, std::path::Path::new("/opt/ah/bin/ah"));
        assert_eq!(config.working_dir, std::path::Path::new("/srv/manager"));
    }

    /// claude-code-acp starts as the agreed command line: an ACP launch that
    /// hands over its stdio, under the Manager session, on the Manager's
    /// account, with the feed stage in role `host` and a state directory of
    /// its own (`notes/manager-acp-host-launch.md`).
    #[test]
    fn claude_code_acp_starts_with_the_agreed_command_line() {
        let args = starter(ManagerAcpAgentKind::ClaudeCodeAcp).args("m-1");
        let feed = r#"{"role":"host","state_dir":"/var/lib/ah/manager-acp-host/m-1"}"#;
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
