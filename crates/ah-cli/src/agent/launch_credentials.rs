// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account selection for an agent process that is not a launcher's: an ACP
//! server's adapter (`specs/ACP.md` § "Credentials", approved 2026-11-12).
//!
//! Before Agent Harbor starts any third-party agent process, in every mode, it
//! runs the same account selection. The launchers (`ah <agent>`,
//! `ah agent start`, `ah acp client`, and through them a REST or daemon task)
//! run it in [`AgentStartArgs::run`]. This module runs the very same code for
//! an ACP adapter (`claude-agent-acp`, `codex-acp`, …) that an ACP server
//! starts itself:
//!
//! - **The selection** is [`AgentStartArgs::select_launch_account`], made for
//!   the launch a host-home, unsandboxed, non-interactive
//!   `ah agent start --agent <served agent>` would be. The served agent is the
//!   one the adapter bridges to (`remote_llm_proxy::acp_bridge`). Remote mode
//!   is decided for the adapter as for the ACP client's bridged agent
//!   (decision Q96): an adapter remote mode cannot serve is refused.
//! - **The launch** ([`AdapterSelection::prepare_launch`]): in local mode the
//!   chosen account is projected as for a `--home-isolation host` launch
//!   ([`AgentStartArgs::project_host_home_credentials`]) and handed to the
//!   adapter in its environment; in remote mode the adapter is wrapped in the
//!   device relay ([`remote_llm_proxy::prepare_agent_command`]), whose
//!   process the server then runs in the adapter's place. A Cursor CLI
//!   adapter is asked first, at the start of the selection, before anything
//!   reaches the proxy
//!   ([`ah_agents::agent_init::refuse_another_program_named_cursor_agent`]);
//!   the relay wraps the command that answered.
//!
//! [`AdapterSelection::pool_key`] names the account, so the server keys its
//! adapter processes by (agent, account).
//!
//! An operator may pin the server to one stored account (`--account`,
//! `specs/ACP.md` § "An operator's account pin", approved 2026-11-17). The
//! selection is then made for the same launch with that `--account`, through
//! the launcher's own label handling
//! ([`AgentStartArgs::bind_explicit_account`]) and resolution, and it never
//! falls back: a pin that cannot be honoured fails the session.

use std::path::{Path, PathBuf};

use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_domain_types::{AcpLaunchCommand, AgentSoftware};
use anyhow::Context as _;

use super::account_resolution::ResolvedCredentials;
use super::remote_llm_proxy;
use super::start::{AgentStartArgs, HomeIsolationMode};

/// How an adapter process gets its credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialMode {
    /// The proxy host chose the account; the adapter runs behind the device
    /// relay with a placeholder credential.
    Remote,
    /// A stored account of this host was chosen and is projected into the
    /// adapter's environment.
    Local,
    /// No account could be chosen (no active account, an agent Agent Harbor
    /// cannot project, or an adapter that names no agent it knows): the
    /// adapter keeps its own login, as it would without Agent Harbor.
    AgentLogin,
}

impl CredentialMode {
    /// The mode's name in logs and pool keys.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Remote => "remote",
            Self::Local => "local",
            Self::AgentLogin => "agent login",
        }
    }
}

/// The account part of an adapter pool key: one adapter process serves one
/// account, so sessions on different accounts never share one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccountKey {
    /// How the account reaches the adapter.
    pub mode: CredentialMode,
    /// The account's name (the proxy host's, in remote mode); `None` when the
    /// adapter keeps its own login or the proxy host named none.
    pub account: Option<String>,
}

impl std::fmt::Display for AccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.account {
            Some(account) => write!(f, "{}:{account}", self.mode.as_str()),
            None => f.write_str(self.mode.as_str()),
        }
    }
}

/// What an ACP server asks of the selection for one session.
#[derive(Debug, Clone)]
pub struct AdapterSelectionRequest<'a> {
    /// The adapter the session was routed to.
    pub adapter: &'a AcpLaunchCommand,
    /// The session's working directory as the client gave it, whose governed
    /// repositories' LLM policy narrows the choice.
    pub cwd: Option<&'a Path>,
    /// The ACP session the selection is made for; names the capture session
    /// in remote mode.
    pub session_id: &'a str,
    /// The operator's account pin (the server's `--account`), as given: the
    /// session runs on that account or is not started.
    pub account: Option<&'a str>,
}

/// The selection made for one session, before anything is started.
pub struct AdapterSelection {
    key: AccountKey,
    served_agent: Option<AgentSoftware>,
    adapter: AcpLaunchCommand,
    session_id: String,
    cwd: Option<PathBuf>,
    /// The launch the selection was made for; `None` when the adapter names
    /// no agent Agent Harbor knows.
    launch: Option<Box<AgentStartArgs>>,
    resolved: ResolvedCredentials,
}

/// How to start an adapter process with the selected account: the command
/// (the adapter itself, or in remote mode the relay that runs it) and the
/// environment it gets over the server's own.
#[derive(Debug, Clone)]
pub struct PreparedAdapterLaunch {
    /// The program and arguments to run.
    pub command: AcpLaunchCommand,
    /// Variables to set.
    pub env_vars: Vec<(String, String)>,
    /// Variables to remove from what the process would inherit.
    pub env_remove: Vec<String>,
    /// The account the process actually carries: the projected one in local
    /// mode (`None` when an implicitly chosen account could not be projected
    /// and the adapter fell back to its own login), the proxy host's in
    /// remote mode.
    pub account: Option<String>,
}

impl AdapterSelection {
    /// The pool key's account part ([`AccountKey`]).
    pub fn pool_key(&self) -> &AccountKey {
        &self.key
    }

    /// The agent the adapter serves, when Agent Harbor knows it.
    pub fn served_agent(&self) -> Option<AgentSoftware> {
        self.served_agent
    }

    /// Prepare the adapter process: project the local account, or wrap the
    /// adapter in the device relay. Called only when no adapter of this
    /// account is running yet; the caller starts the process.
    pub async fn prepare_launch(mut self) -> anyhow::Result<PreparedAdapterLaunch> {
        let Some(launch) = self.launch.as_mut() else {
            return Ok(PreparedAdapterLaunch {
                command: self.adapter,
                env_vars: Vec::new(),
                env_remove: Vec::new(),
                account: None,
            });
        };
        let home = ah_core::resolve_real_user_home()
            .context("could not determine the HOME an ACP adapter runs with")?;
        if let Some(remote) = launch.remote_llm_proxy.take() {
            return prepare_remote_launch(
                &remote,
                &self.adapter,
                &home,
                self.cwd.as_deref(),
                &self.session_id,
                self.key.account.clone(),
            )
            .await;
        }
        let config = AgentLaunchConfig::new(&home);
        let (config, projected) =
            launch.project_host_home_credentials(config, &self.resolved).await?;
        let (env_vars, env_remove) =
            adapter_environment(self.served_agent, &config).await.with_context(|| {
                format!(
                    "prepare the selected account for the ACP adapter `{}`",
                    self.adapter.to_command_string()
                )
            })?;
        Ok(PreparedAdapterLaunch {
            command: self.adapter,
            env_vars,
            env_remove,
            account: projected,
        })
    }
}

/// Select the account an ACP server's adapter runs the session on
/// (`specs/ACP.md` § "Credentials"). Nothing is started; a failure is the
/// session's failure, and no adapter is started for it.
pub async fn select_for_adapter(
    request: AdapterSelectionRequest<'_>,
) -> anyhow::Result<AdapterSelection> {
    // A Cursor CLI adapter is asked first, before remote mode is decided, an
    // account is chosen or the proxy hears of the session, as the server
    // starts it: on its PATH, in its directory. The command that answered is
    // the one launched, or wrapped in the device relay.
    let adapter = ah_agents::agent_init::refuse_another_program_named_cursor_agent(
        request.adapter,
        &ah_agents::agent_init::AgentInitConfig::new(),
    )
    .await?;
    let command = adapter.to_command_string();
    // Remote mode is decided for the adapter as for the ACP client's bridged
    // agent (decision Q96): `acp` or the served agent in `direct-agents`
    // launches it directly, and an adapter remote mode cannot serve is
    // refused rather than started without the proxy.
    let remote_launch = remote_llm_proxy::resolve_for_launch(
        request.cwd,
        None,
        AgentSoftware::Acp,
        Some(&command),
        None,
        true,
    )
    .with_context(|| format!("decide remote LLM proxy mode for the ACP adapter `{command}`"))?;
    let served_agent = remote_llm_proxy::acp_bridge::bridged_agent(&command).or_else(|| {
        remote_launch.as_ref().map(remote_llm_proxy::RemoteLlmProxyLaunch::served_agent)
    });
    let Some(served_agent) = served_agent else {
        // An adapter of no known agent has no account to carry the pin; it
        // is refused rather than left to its own login, which would be
        // another account than the one pinned.
        if let Some(account) = request.account {
            anyhow::bail!(
                "the ACP adapter `{command}` names no agent Agent Harbor knows, so it cannot run \
                 on the pinned account {account:?}; the session is not started on any other login"
            );
        }
        // Unreachable in remote mode, which refuses an unknown adapter above.
        tracing::info!(
            adapter = %command,
            "The ACP adapter names no agent Agent Harbor knows; it keeps its own login"
        );
        return Ok(AdapterSelection {
            key: AccountKey {
                mode: CredentialMode::AgentLogin,
                account: None,
            },
            served_agent: None,
            adapter,
            session_id: request.session_id.to_string(),
            cwd: request.cwd.map(Path::to_path_buf),
            launch: None,
            resolved: ResolvedCredentials::EnvironmentFallback,
        });
    };

    let mut launch = Box::new(adapter_launch_args(
        served_agent,
        request.cwd,
        request.account,
    ));
    launch
        .bind_explicit_account()
        .with_context(|| format!("pin the account of the ACP adapter `{command}`"))?;
    let selection = launch
        .select_launch_account(
            remote_launch,
            crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path(),
        )
        .await
        .with_context(|| format!("select the account for the ACP adapter `{command}`"))?;
    let key = match (&launch.remote_llm_proxy, &selection.resolved_credentials) {
        (Some(remote), _) => AccountKey {
            mode: CredentialMode::Remote,
            account: remote.selected_account().map(str::to_string),
        },
        (None, ResolvedCredentials::Account(account)) => AccountKey {
            mode: CredentialMode::Local,
            account: Some(account.name.clone()),
        },
        (None, ResolvedCredentials::EnvironmentFallback) => AccountKey {
            mode: CredentialMode::AgentLogin,
            account: None,
        },
    };
    Ok(AdapterSelection {
        key,
        served_agent: Some(served_agent),
        adapter,
        session_id: request.session_id.to_string(),
        cwd: request.cwd.map(Path::to_path_buf),
        launch: Some(launch),
        resolved: selection.resolved_credentials,
    })
}

/// The one stored account a seeded Manager launch runs S and every fork on
/// (`specs/Manager-Agent.md` § "The seed script", "One account").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeededLaunchAccount {
    /// The account the selection policy chose.
    Chosen(String),
    /// Remote mode: the fleet proxy chooses and keeps continuations on one
    /// account, so nothing is pinned here.
    RemoteMode,
    /// Claude Code has no stored account: it keeps its own login.
    NoStoredAccount,
}

/// Choose the seeded Manager launch's one account in `cwd`, as a host-home
/// launch of Claude Code without `--account` chooses (`strategy`, else the
/// configured one, `balanced` for the prompting default), before anything is
/// started. The sandbox posture does not narrow the choice: a sandboxed
/// host-home launch carries any account an unsandboxed one does.
///
/// # Errors
///
/// An unreadable proxy configuration, or a selection the policy refuses.
pub async fn choose_seeded_launch_account(
    cwd: &Path,
    strategy: Option<ah_credentials::SelectionStrategy>,
) -> anyhow::Result<SeededLaunchAccount> {
    // Remote mode: the fleet proxy chooses, and keeps each continuation
    // on the account that served the conversation (decision Q119).
    let remote = remote_llm_proxy::resolve_for_launch(
        Some(cwd),
        None,
        AgentSoftware::Claude,
        None,
        None,
        false,
    )
    .context("decide remote LLM proxy mode for the Manager")?;
    if remote.is_some() {
        return Ok(SeededLaunchAccount::RemoteMode);
    }
    let mut launch = adapter_launch_args(AgentSoftware::Claude, Some(cwd), None);
    launch.accounts_strategy = strategy;
    let selection = launch
        .select_launch_account(
            None,
            crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path(),
        )
        .await
        .context("select the Manager's account")?;
    let ResolvedCredentials::Account(account) = &selection.resolved_credentials else {
        return Ok(SeededLaunchAccount::NoStoredAccount);
    };
    Ok(SeededLaunchAccount::Chosen(account.name.clone()))
}

/// Release the host-home projections this process made for its adapters: a
/// refresh an adapter wrote is re-imported and a projection home nobody else
/// uses is deleted. Never fails; a home left behind is reclaimed by the next
/// host-home launch.
pub async fn release_adapter_projections() {
    AgentStartArgs::release_adapter_host_home_projections().await;
}

/// The launch an adapter's selection is made for: `ah agent start --agent
/// <served agent> --home-isolation host --non-interactive` without a sandbox,
/// in `cwd`, and with `--account` only when the operator pinned one. An
/// adapter runs with the server's HOME and outside any sandbox, and nobody is
/// there to answer a prompt, so without a pin the account is chosen by the
/// selection policy (`specs/Credentials-Management.md` § "Stored accounts with
/// the host HOME"). The served agent is named, as `--agent` names it, so a pin
/// is narrowed to that agent's accounts and a label of another agent's account
/// is refused ([`AgentStartArgs::pinned_account_agent`]).
fn adapter_launch_args(
    agent: AgentSoftware,
    cwd: Option<&Path>,
    account: Option<&str>,
) -> AgentStartArgs {
    use clap::Parser as _;

    #[derive(clap::Parser)]
    struct Launch {
        #[command(flatten)]
        args: AgentStartArgs,
    }
    let mut args = Launch::parse_from(["ah"]).args;
    args.agent = agent;
    args.home_isolation = HomeIsolationMode::Host;
    args.sandbox_selection = crate::sandbox_selection::SandboxSelectionArgs::disabled();
    args.non_interactive = true;
    args.cwd = cwd.map(Path::to_path_buf);
    args.launch_affinity.agent_pinned = true;
    args.account = account.map(str::to_string);
    args.accounts_strategy = None;
    // Read from the server's environment by the flags' `env` defaults, and
    // not the adapter's: an access-point session has no session row, and the
    // adapter's own command is what is launched, not a bridged one.
    args.session_id = None;
    args.acp_agent_cmd = None;
    args
}

/// The environment an adapter is started with for the account `config`
/// projected: the projection's variables, and for Claude's claude.ai login the
/// access token in `ANTHROPIC_AUTH_TOKEN` with every other spelling of the
/// credential removed (an adapter does not read the projected credential file
/// Claude Code's own launch names). Returns the variables to set and those to
/// remove. Shared with the ACP client (`ah agent start --agent acp`), whose
/// bridged adapter gets its selected account the same way.
pub(super) async fn adapter_environment(
    served_agent: Option<AgentSoftware>,
    config: &AgentLaunchConfig,
) -> anyhow::Result<(Vec<(String, String)>, Vec<String>)> {
    let mut env_vars = config.env_vars.clone();
    let mut env_remove = Vec::new();
    if served_agent == Some(AgentSoftware::Claude) {
        if let Some(token) = ah_agents::claude::selected_account_access_token(config)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?
        {
            let role = ah_agents::llm_credentials::CLAUDE_API_KEY_ROLE;
            let other_spellings: Vec<&str> =
                role.vars.iter().chain(role.equivalents).copied().collect();
            env_vars.retain(|(name, _)| {
                name != ah_agents::claude::PROJECTED_CREDENTIALS_FILE_ENV
                    && !other_spellings.contains(&name.as_str())
            });
            env_remove.extend(
                other_spellings
                    .into_iter()
                    .filter(|name| *name != "ANTHROPIC_AUTH_TOKEN")
                    .map(str::to_string),
            );
            env_vars.push(("ANTHROPIC_AUTH_TOKEN".to_string(), token));
        }
    }
    Ok((env_vars, env_remove))
}

/// Wrap the adapter in the device relay for a remote-mode session, as the ACP
/// client's bridged agent is wrapped (decision Q96): the relay holds the
/// device token and the adapter inherits `HTTPS_PROXY`, the trust variables
/// and the placeholder.
async fn prepare_remote_launch(
    remote: &remote_llm_proxy::RemoteLlmProxyLaunch,
    adapter: &AcpLaunchCommand,
    home: &Path,
    cwd: Option<&Path>,
    session_id: &str,
    selected: Option<String>,
) -> anyhow::Result<PreparedAdapterLaunch> {
    // Behind the relay the ACP spawn sees only the relay: `adapter` is the
    // command that answered the question `select_for_adapter` asked first.
    let mut config = AgentLaunchConfig::new(home);
    if let Some(cwd) = cwd {
        config = config.working_dir(cwd.to_path_buf());
    }
    let config = remote_llm_proxy::launch_config(config);
    let executor = AdapterExecutor {
        command: adapter.clone(),
    };
    let relay = remote_llm_proxy::prepare_agent_command(
        remote,
        &executor,
        AgentSoftware::Acp,
        config,
        Some(session_id),
        None,
        remote_llm_proxy::RelayPlacement::for_launch(false, false, cfg!(windows)),
    )
    .await
    .with_context(|| {
        format!(
            "wrap the ACP adapter `{}` in the remote LLM proxy's device relay",
            adapter.to_command_string()
        )
    })?;
    Ok(PreparedAdapterLaunch {
        account: selected,
        ..launch_of_command(relay.as_std())
    })
}

/// A prepared command as the ACP spawn takes it: the program, its arguments
/// and its environment changes. The working directory is not carried: the
/// server sets the adapter's own.
fn launch_of_command(command: &std::process::Command) -> PreparedAdapterLaunch {
    let mut env_vars = Vec::new();
    let mut env_remove = Vec::new();
    for (name, value) in command.get_envs() {
        let name = name.to_string_lossy().into_owned();
        match value {
            Some(value) => env_vars.push((name, value.to_string_lossy().into_owned())),
            None => env_remove.push(name),
        }
    }
    PreparedAdapterLaunch {
        command: AcpLaunchCommand {
            binary: PathBuf::from(command.get_program()),
            args: command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect(),
        },
        env_vars,
        env_remove,
        account: None,
    }
}

/// The adapter as [`remote_llm_proxy::prepare_agent_command`] prepares an
/// agent: its own command with the launch's environment. It is the ACP
/// client's bridged agent minus the client, so the remote launch treats it
/// exactly as that (`AgentSoftware::Acp` with the adapter as the bridge).
struct AdapterExecutor {
    command: AcpLaunchCommand,
}

#[async_trait::async_trait]
impl AgentExecutor for AdapterExecutor {
    fn name(&self) -> &'static str {
        "acp-adapter"
    }

    async fn detect_version(&self) -> ah_agents::AgentResult<ah_agents::AgentVersion> {
        // An adapter's version is not its agent's (decision Q96): unknown.
        Err(ah_agents::AgentError::VersionDetectionFailed(
            "an ACP adapter's version is not its agent's".to_string(),
        ))
    }

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> ah_agents::AgentResult<tokio::process::Command> {
        let mut command = tokio::process::Command::new(&self.command.binary);
        command.args(&self.command.args);
        for (name, value) in &config.env_vars {
            command.env(name, value);
        }
        Ok(command)
    }

    async fn get_user_api_key(&self) -> ah_agents::AgentResult<Option<String>> {
        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> ah_agents::AgentResult<PathBuf> {
        Ok(home_dir.to_path_buf())
    }

    async fn import_session(
        &self,
        _session_archive: &Path,
        _home_dir: &Path,
    ) -> ah_agents::AgentResult<()> {
        Ok(())
    }

    fn parse_output(
        &self,
        _raw_output: &[u8],
    ) -> ah_agents::AgentResult<Vec<ah_agents::AgentEvent>> {
        Ok(Vec::new())
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.to_path_buf()
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests of the pieces that need no registry or server. The
    //! selection itself runs end to end in
    //! `crates/ah-cli/tests/access_point_account_selection.rs`.

    use super::*;

    #[test]
    fn account_keys_name_the_mode_and_the_account() {
        let local = AccountKey {
            mode: CredentialMode::Local,
            account: Some("work".to_string()),
        };
        let remote = AccountKey {
            mode: CredentialMode::Remote,
            account: Some("work".to_string()),
        };
        let own = AccountKey {
            mode: CredentialMode::AgentLogin,
            account: None,
        };
        assert_eq!(local.to_string(), "local:work");
        assert_eq!(remote.to_string(), "remote:work");
        assert_eq!(own.to_string(), "agent login");
        assert_ne!(
            local, remote,
            "a local and a remote account never share an adapter"
        );
    }

    /// The relay command is carried to the ACP spawn with its program, its
    /// arguments and its environment changes, removals included.
    #[test]
    fn a_prepared_command_becomes_the_adapter_launch() {
        let mut command = std::process::Command::new("/opt/relay");
        command
            .args(["raw-tls-mitm-launch", "--", "claude-agent-acp"])
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env_remove("ANTHROPIC_API_KEY");
        let launch = launch_of_command(&command);
        assert_eq!(launch.command.binary, PathBuf::from("/opt/relay"));
        assert_eq!(
            launch.command.args,
            ["raw-tls-mitm-launch", "--", "claude-agent-acp"]
        );
        assert_eq!(
            launch.env_vars,
            [("HTTPS_PROXY".to_string(), "http://127.0.0.1:1".to_string())]
        );
        assert_eq!(launch.env_remove, ["ANTHROPIC_API_KEY"]);
    }

    /// A selection for an adapter is made as for a host-home, unsandboxed,
    /// non-interactive launch of the served agent, whatever the server's own
    /// environment says about sessions and bridged commands.
    #[test]
    #[serial_test::serial(env)]
    fn the_selection_is_a_host_home_unsandboxed_non_interactive_launch() {
        let _session = EnvGuard::set("AH_SESSION_ID", "outer-session");
        let _bridge = EnvGuard::set("AH_ACP_AGENT_CMD", "codex-acp");
        let args = adapter_launch_args(AgentSoftware::Claude, Some(Path::new("/work")), None);
        assert_eq!(args.agent, AgentSoftware::Claude);
        assert_eq!(args.home_isolation, HomeIsolationMode::Host);
        assert!(
            args.sandbox_selection.no_sandbox,
            "the adapter runs unsandboxed"
        );
        assert!(args.non_interactive);
        assert_eq!(args.cwd.as_deref(), Some(Path::new("/work")));
        assert_eq!(
            args.account, None,
            "an adapter's account is always selected"
        );
        assert_eq!(args.accounts_strategy, None);
        assert_eq!(args.session_id, None);
        assert_eq!(args.acp_agent_cmd, None);
        assert!(
            args.launch_affinity.agent_pinned,
            "the adapter names its agent, as `--agent` does"
        );
    }

    /// An operator's pin is the launch's `--account`, bound as a launcher
    /// binds it: a label of the served agent's account is reduced to the bare
    /// name and narrows the lookup to that agent, a bare name is narrowed to
    /// the served agent, and a label of another agent's account is refused,
    /// naming both agents (`specs/ACP.md` § "An operator's account pin").
    #[test]
    #[serial_test::serial(env)]
    fn a_pin_is_the_launchs_account_narrowed_to_the_served_agent() {
        let mut labelled = adapter_launch_args(AgentSoftware::Claude, None, Some("claude:pinned"));
        labelled.bind_explicit_account().expect("the served agent's label binds");
        assert_eq!(labelled.account.as_deref(), Some("pinned"));
        assert_eq!(
            labelled.launch_affinity.explicit_account_agent,
            Some(AgentSoftware::Claude)
        );
        assert_eq!(labelled.accounts_strategy, None, "a pin takes no strategy");

        let mut bare = adapter_launch_args(AgentSoftware::Claude, None, Some("pinned"));
        bare.bind_explicit_account().expect("a bare name binds");
        assert_eq!(bare.account.as_deref(), Some("pinned"));
        assert_eq!(
            bare.launch_affinity.explicit_account_agent,
            Some(AgentSoftware::Claude),
            "a bare pin is looked up among the served agent's accounts only"
        );

        let mut foreign = adapter_launch_args(AgentSoftware::Claude, None, Some("codex:pinned"));
        let error = foreign
            .bind_explicit_account()
            .expect_err("another agent's label is refused")
            .to_string();
        assert!(
            error.contains("names a codex account") && error.contains("needs a claude account"),
            "the refusal names both agents: {error}"
        );

        let mut malformed = adapter_launch_args(AgentSoftware::Claude, None, Some(""));
        assert!(
            malformed.bind_explicit_account().is_err(),
            "an empty pin names no account"
        );
    }

    /// Restores a process environment variable on drop.
    struct EnvGuard {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            // Serialised by `serial_test::serial(env)`.
            std::env::set_var(name, value);
            Self { name, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }
}
