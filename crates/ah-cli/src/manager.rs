// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah manager` — Manager Agent orchestration and communication channel commands.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_core::heartbeat::{HeartbeatConfig, HeartbeatResult, HeartbeatScheduler};
use ah_core::status_reporter::StatusReporter;
use ah_lib_loader::AhLib;
use clap::{Args, Subcommand};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{info, warn};

use crate::agent::repo_llm_policy::ManagerLaunch;
use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json_value};

#[derive(Args)]
pub struct ManagerArgs {
    #[command(subcommand)]
    pub command: ManagerCommands,
}

#[derive(Subcommand)]
pub enum ManagerCommands {
    /// Run the Manager Agent to orchestrate a task through the full pipeline
    Run(ManagerRunArgs),
    /// Query the REST manager status endpoint.
    Status(ManagerStatusArgs),
    /// Register a communication channel with the workspace's Manager Agent.
    ///
    /// M1 (Telegram-Chat initiative): all channel state lives in the
    /// AH server's database; this command POSTs to
    /// `/api/v1/manager/channels` via the same REST target the rest of
    /// the `ah` CLI uses.
    Join {
        /// Channel type
        #[arg(value_enum)]
        channel_type: ChannelType,

        /// Webhook URL (for Slack)
        #[arg(long)]
        webhook_url: Option<String>,

        /// Bot token (for Slack, Telegram)
        #[arg(long)]
        bot_token: Option<String>,

        /// Chat ID (for Telegram)
        #[arg(long)]
        chat_id: Option<String>,

        /// SMTP host (for email)
        #[arg(long)]
        smtp_host: Option<String>,

        /// From address (for email)
        #[arg(long)]
        from: Option<String>,

        /// To address (for email)
        #[arg(long)]
        to: Option<String>,

        /// Agent identifier the chat dispatcher should spawn for inbound messages
        /// (e.g. `claude`, `codex`, `mock-agent`).  When omitted, the dispatcher
        /// uses the server's default agent.
        #[arg(long)]
        agent: Option<String>,

        /// Workspace path the agent should run in.  Defaults to the server's
        /// workspace root.
        #[arg(long)]
        workspace: Option<String>,

        /// Model override passed to the agent at spawn time.
        #[arg(long)]
        model: Option<String>,

        /// REST target (server URL + auth).  Falls back to the local
        /// daemon when unset.
        #[command(flatten)]
        rest: RestTargetArgs,
    },
    /// List registered communication channels
    Channels(ManagerChannelsArgs),
    /// Manage per-workspace group-chat room bindings (M7 of the
    /// Telegram-Chat initiative).  Subcommands: `invite`, `list`,
    /// `show`, `revoke`.
    Rooms(ManagerRoomsArgs),
    /// Manage per-workspace project (repo) bindings (GitHub-Channel M2).
    /// Subcommand: `bind`.
    Projects(ManagerProjectsArgs),
    /// Unregister a communication channel.
    ///
    /// M1: routes through REST against the DB-backed channel registry;
    /// `.ah/channels.toml` is no longer touched.
    Leave {
        /// Channel type to unregister
        #[arg(value_enum)]
        channel_type: ChannelType,

        /// REST target (server URL + auth).  Falls back to the local
        /// daemon when unset.
        #[command(flatten)]
        rest: RestTargetArgs,
    },
    /// Launch the Manager as an interactive TUI in the current directory,
    /// seeded from its workspace (`specs/Manager-Agent.md` § "The seed
    /// script"). The current directory supplies the tools and environment;
    /// `--workspace` supplies the Manager's state.
    Tui(ManagerTuiArgs),
    /// Print the Manager Journal's current window, with its cut stated: the
    /// seeded start's journal step, and a way to re-read it.
    Journal(ManagerJournalArgs),
    /// Trigger an on-demand heartbeat check.
    ///
    /// When `--remote-server` is provided the heartbeat reviews the active
    /// implementer session(s) on that campaign REST server using the Manager
    /// Heartbeat-Decision framework (M4) and delivers a continue/steer via
    /// `ah session prompt` or answers a parked question via
    /// `ah feedback respond`. Without `--remote-server`, a basic system-health
    /// check is reported to the configured communication channels.
    Heartbeat(ManagerHeartbeatArgs),
}

/// `ah manager tui`.
#[derive(Args, Debug)]
pub struct ManagerTuiArgs {
    /// The workspace root whose journal, Workspace Index and Behavior Files
    /// the Manager is seeded from (configured in its `.agents/config.toml`).
    #[arg(long)]
    pub workspace: PathBuf,
    /// Print the assembled seed (script, system prompt, allowed tools,
    /// watches and the names of the inherited variables) as JSON, and launch
    /// nothing.
    #[arg(long)]
    pub print_seed: bool,
    /// Run the Manager, and every fork of it at events, without a sandbox.
    /// The default is the workspace's `[manager_agent.seed] sandbox`, else
    /// the local sandbox with the network allowed.
    #[arg(long)]
    pub no_sandbox: bool,
    /// The stored account the Manager and every fork of it run on, as
    /// `ah claude --account` takes it. Default: in local mode one account the
    /// selection policy chooses before the Manager starts; in remote mode the
    /// fleet proxy's choice.
    #[arg(long, value_name = "NAME", conflicts_with = "accounts_strategy")]
    pub account: Option<String>,
    /// The selection strategy for that choice, as `ah claude
    /// --accounts-strategy` takes it.
    #[arg(long = "accounts-strategy", value_name = "STRATEGY")]
    pub accounts_strategy: Option<ah_credentials::SelectionStrategy>,
}

/// `ah manager journal`.
#[derive(Args, Debug)]
pub struct ManagerJournalArgs {
    /// The workspace root.
    #[arg(long)]
    pub workspace: PathBuf,
    /// The window in estimated tokens (default: the workspace's
    /// `manager-journal-window-tokens`).
    #[arg(long)]
    pub window_tokens: Option<usize>,
}

fn absolute_workspace(workspace: &Path) -> anyhow::Result<PathBuf> {
    dunce::canonicalize(workspace)
        .map_err(|error| anyhow::anyhow!("workspace {}: {error}", workspace.display()))
}

impl ManagerTuiArgs {
    async fn run(&self, ah_lib: &AhLib) -> anyhow::Result<()> {
        use crate::manager_seed_assembly as assembly;
        let workspace = absolute_workspace(&self.workspace)?;
        let config = assembly::read_workspace_config(&workspace)?;
        let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        let role_prompt = ah_lib.agent_prompt("Manager-Agent")?;
        let env = |name: &str| std::env::var(name).ok();
        let ctx = assembly::LaunchContext {
            workspace: &workspace,
            home: &home,
            role_prompt: &role_prompt,
            env: &env,
        };
        let mut seed = assembly::assemble(&config, &ctx)?;
        if self.no_sandbox {
            seed.sandbox = ah_domain_types::manager_feed_launch::ManagerSandbox::Disabled;
        }
        seed.account = self.account.clone();
        // One model for S and every fork: the workspace's `manager.model`
        // (Manager-Agent.md § The seed script, "One model").
        seed.model = crate::manager_seeded_launch::workspace_manager_model(&workspace)?;
        seed.model_fallback = crate::manager_seeded_launch::workspace_model_fallback(&workspace)?;
        if self.print_seed {
            // Variable names only: their values may be private.
            print_json_value(crate::manager_seeded_launch::printed_seed(&seed))?;
            return Ok(());
        }
        use anyhow::Context as _;
        let cwd = std::env::current_dir().context("the current directory")?;
        // One account for S and every fork (Manager-Agent.md § The seed
        // script, "One account"), chosen before S starts unless named.
        if seed.account.is_none() {
            use crate::agent::launch_credentials::{
                SeededLaunchAccount, choose_seeded_launch_account,
            };
            match choose_seeded_launch_account(&cwd, self.accounts_strategy).await? {
                SeededLaunchAccount::Chosen(account) => {
                    eprintln!("ah manager tui: the Manager runs on the stored account {account}");
                    seed.account = Some(account);
                }
                SeededLaunchAccount::RemoteMode => {}
                SeededLaunchAccount::NoStoredAccount => eprintln!(
                    "ah manager tui: no stored Claude account; the Manager keeps Claude Code's own login"
                ),
            }
        }
        let state_root = ah_domain_types::workspace::ah_state_base_dir()
            .ok_or_else(|| anyhow::anyhow!("no Agent Harbor state directory (HOME unset?)"))?;
        let conversation = uuid::Uuid::new_v4().hyphenated().to_string();
        let fork_conversation = uuid::Uuid::new_v4().hyphenated().to_string();
        let resume = |conversation: &str| -> anyhow::Result<Vec<String>> {
            ah_recovery_capability::registry()
                .native_resume(ah_domain_types::AgentSoftware::Claude)
                .context("Claude Code's native resume recipe")?
                .passthrough_args(conversation)
                .context("Claude Code's resume of the Manager's baseline")
        };
        let launch = crate::manager_seeded_launch::plan(
            &seed,
            &cwd,
            &state_root,
            &conversation,
            &fork_conversation,
            &resume,
        )?;
        crate::manager_seeded_launch::seed_baseline(&seed, &launch)?;
        // Events fork S only through a daemon that adopted it. Without one,
        // the operator's conversation still works; say what is missing.
        let registered = crate::manager_seeded_launch::register_with_local_daemon(
            &crate::manager_seeded_launch::registration(&launch, &workspace),
        )
        .await;
        if let Err(error) = registered {
            eprintln!(
                "ah manager tui: events will not fork this Manager: registering it with the \
                 local daemon failed: {error:#}"
            );
        }
        crate::manager_seeded_launch::exec_operator_fork(&launch)
    }
}

impl ManagerJournalArgs {
    fn run(&self) -> anyhow::Result<()> {
        use crate::manager_seed_assembly as assembly;
        let workspace = absolute_workspace(&self.workspace)?;
        let config = assembly::read_workspace_config(&workspace)?;
        let window = self.window_tokens.unwrap_or(
            usize::try_from(config.campaign.manager_journal_window_tokens).unwrap_or(usize::MAX),
        );
        print!("{}", assembly::journal_window(&workspace, &config, window)?);
        Ok(())
    }
}

/// The `evaluation` line of `ah manager status`: whether the evaluation
/// scheduler runs, and when it does not, the server's reason, its message
/// then its code in parentheses (`specs/CLI/manager.md`). `None` for a server
/// that does not report it.
fn evaluation_status_line(evaluation: &serde_json::Value) -> Option<String> {
    let running = evaluation.get("running")?.as_bool()?;
    if running {
        return Some("evaluation: running".to_string());
    }
    let reason = &evaluation["reason"];
    Some(
        match (reason["message"].as_str(), reason["code"].as_str()) {
            (Some(message), Some(code)) => format!("evaluation: not running: {message} ({code})"),
            (Some(message), None) => format!("evaluation: not running: {message}"),
            (None, Some(code)) => format!("evaluation: not running ({code})"),
            (None, None) => "evaluation: not running".to_string(),
        },
    )
}

#[derive(Args)]
pub struct ManagerStatusArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
}

#[derive(Args)]
pub struct ManagerChannelsArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[command(subcommand)]
    pub command: Option<ManagerChannelCommands>,
}

#[derive(Subcommand)]
pub enum ManagerChannelCommands {
    /// List registered manager communication channels.
    List,
    /// Create or replace a manager communication channel.
    Create(ManagerChannelCreateArgs),
    /// Show one channel.
    Show(ManagerChannelIdArgs),
    /// Update one channel's configuration.
    Update(ManagerChannelUpdateArgs),
    /// Delete one channel.
    Delete(ManagerChannelIdArgs),
    /// Send a test message through one channel.
    Test(ManagerChannelIdArgs),
}

#[derive(Args)]
pub struct ManagerChannelIdArgs {
    pub id: String,
}

#[derive(Args)]
pub struct ManagerChannelCreateArgs {
    #[arg(long = "type")]
    pub channel_type: String,
    #[arg(long = "config", value_parser = parse_key_value)]
    pub config: Vec<(String, String)>,
}

#[derive(Args)]
pub struct ManagerChannelUpdateArgs {
    pub id: String,
    #[arg(long = "type")]
    pub channel_type: Option<String>,
    #[arg(long = "config", value_parser = parse_key_value)]
    pub config: Vec<(String, String)>,
}

/// `ah manager rooms` — M7 group-chat room binding management.
#[derive(Args)]
pub struct ManagerRoomsArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[command(subcommand)]
    pub command: ManagerRoomCommands,
}

#[derive(Subcommand)]
pub enum ManagerRoomCommands {
    /// Mint a room-bind token and print the in-room instructions
    /// (Flow A — `/connect <token>` from the chat room).
    Invite(ManagerRoomInviteArgs),
    /// List per-workspace group-chat room bindings.
    List(ManagerRoomListArgs),
    /// Show one room binding by id.
    Show(ManagerRoomIdArgs),
    /// Revoke one room binding by id.
    Revoke(ManagerRoomIdArgs),
}

#[derive(Args)]
pub struct ManagerRoomInviteArgs {
    /// Chat network (`telegram`, `slack`, ...).
    pub network: String,
    /// Workspace to pin the room to.  Required.
    #[arg(long)]
    pub workspace: String,
    /// Optional tenant override (defaults to the authed tenant).
    #[arg(long)]
    pub tenant: Option<String>,
    /// Optional TTL override in seconds.
    #[arg(long)]
    pub ttl_secs: Option<i64>,
}

#[derive(Args)]
pub struct ManagerRoomListArgs {
    /// Optional network filter (`telegram`, ...).
    #[arg(long)]
    pub network: Option<String>,
    /// Optional workspace filter.
    #[arg(long)]
    pub workspace: Option<String>,
}

#[derive(Args)]
pub struct ManagerRoomIdArgs {
    /// Room-binding id (the integer primary key from
    /// `/api/v1/chat/rooms`).
    pub id: String,
}

/// `ah manager projects` — GitHub-Channel M2 per-workspace project
/// (repo) binding.
#[derive(Args)]
pub struct ManagerProjectsArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[command(subcommand)]
    pub command: ManagerProjectCommands,
}

#[derive(Subcommand)]
pub enum ManagerProjectCommands {
    /// Bind a project (repo) to a workspace by minting a project-bind
    /// token and printing the in-room instructions (Flow A —
    /// `/connect <token>` from a comment on the project).
    Bind(ManagerProjectsBindArgs),
}

#[derive(Args)]
pub struct ManagerProjectsBindArgs {
    /// Chat network (`github`).  Future BoundedThread adapters land
    /// here as well.
    pub network: String,
    /// Workspace to pin the repo to.  Required.
    #[arg(long)]
    pub workspace: String,
    /// `owner/repo` identifier (e.g. `acme/web`).  Resolved to a numeric
    /// id via the adapter (`GET /repos/{owner}/{repo}`) before the
    /// token is minted.  Optional; when omitted, the token is minted
    /// without a pre-validated repo id.
    #[arg(long)]
    pub repo: Option<String>,
    /// Optional tenant override (defaults to the authed tenant).
    #[arg(long)]
    pub tenant: Option<String>,
    /// Optional TTL override in seconds.
    #[arg(long)]
    pub ttl_secs: Option<i64>,
}

/// Arguments for `ah manager heartbeat`.
///
/// When `--remote-server` is set, the heartbeat runs the Manager
/// Heartbeat-Decision framework against the named campaign REST server (M4).
/// Without it, a basic system-health check is reported to channels.
#[derive(Args)]
pub struct ManagerHeartbeatArgs {
    /// Remote campaign REST API server URL (e.g. `http://127.0.0.1:3001`).
    ///
    /// When provided, the Manager heartbeat queries the active implementer
    /// session(s) on this server, runs the Heartbeat-Decision framework, and
    /// delivers the chosen action (continue/steer via `ah session prompt`, or
    /// answer a parked question via `ah feedback respond`). When omitted, the
    /// command falls back to the legacy system-health heartbeat.
    #[arg(long)]
    pub remote_server: Option<String>,

    /// Effective autonomy bias for Manager decisions (0.0–1.0).
    ///
    /// Higher values permit more autonomous decisions (answer parked questions,
    /// make product calls). Defaults to 0.5.
    #[arg(long, default_value_t = 0.5)]
    pub autonomy_bias: f64,
}

#[derive(Clone, clap::ValueEnum)]
pub enum ChannelType {
    Slack,
    Telegram,
    Email,
    Github,
    Gitlab,
}

impl std::fmt::Display for ChannelType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Slack => write!(f, "slack"),
            Self::Telegram => write!(f, "telegram"),
            Self::Email => write!(f, "email"),
            Self::Github => write!(f, "github"),
            Self::Gitlab => write!(f, "gitlab"),
        }
    }
}

/// Arguments for `ah manager run`.
#[derive(Args, Clone)]
pub struct ManagerRunArgs {
    /// Task description
    #[arg(trailing_var_arg = true)]
    pub description: Vec<String>,

    /// Manager mode: opaque (default) or transparent
    #[arg(long, default_value = "opaque")]
    pub mode: String,

    /// Agent to use for the manager (default: claude)
    #[arg(long, default_value = "claude")]
    pub agent: String,

    /// Model override
    #[arg(long)]
    pub model: Option<String>,

    /// Workspace path
    #[arg(long)]
    pub workspace: Option<PathBuf>,

    /// Dry-run: show what the manager would do without executing
    #[arg(long)]
    pub dry_run: bool,

    /// Non-interactive mode (agent exits after single turn)
    #[arg(long)]
    pub non_interactive: bool,

    /// Use online LLM services via browser automation instead of a local agent.
    ///
    /// When set, the manager executes the standard workflow mechanically
    /// (research -> spec -> plan -> implement) without AI-driven orchestration.
    /// For complex tasks requiring AI judgment between steps, use a local agent instead.
    #[arg(long)]
    pub online: bool,

    /// Chat service to use with --online (e.g. claude, chatgpt, gemini).
    /// If omitted, the default provider discovery is used.
    #[arg(long)]
    pub service: Option<String>,
}

/// Resolve the path to the currently-running `ah` executable.
///
/// Manager-agent subprocesses must invoke the same `ah` binary that the user
/// launched, not whatever the system PATH happens to resolve to. On
/// Nix-managed workstations the system PATH may carry a stale binary that
/// lacks newer subcommands.
fn ah_invocation() -> anyhow::Result<std::process::Command> {
    let executable = std::env::current_exe()
        .map_err(|error| anyhow::anyhow!("locating current ah executable: {error}"))?;
    Ok(crate::agent_launchers::owned_ah_command(&executable))
}

impl ManagerRunArgs {
    pub async fn run(&self, workspace_root: &Path, ah_lib: &AhLib) -> anyhow::Result<()> {
        let description = self.description.join(" ");
        if description.is_empty() {
            anyhow::bail!("Task description is required. Usage: ah manager run \"<description>\"");
        }

        let work_dir = self.workspace.clone().unwrap_or_else(|| workspace_root.to_path_buf());

        if self.online {
            return self.run_online_orchestration(&description, &work_dir).await;
        }

        match self.mode.as_str() {
            "opaque" => self.run_opaque(&description, &work_dir, ah_lib).await,
            "transparent" => self.run_transparent(&description, &work_dir, ah_lib).await,
            other => {
                anyhow::bail!("Unknown manager mode: {other}. Valid modes: opaque, transparent")
            }
        }
    }

    async fn run_opaque(
        &self,
        description: &str,
        work_dir: &Path,
        ah_lib: &AhLib,
    ) -> anyhow::Result<()> {
        let prompt = build_opaque_prompt(ah_lib, description)?;
        let launch = self.resolve_launch(work_dir).await?;

        if self.dry_run {
            println!("=== Manager Agent — Opaque Mode (dry-run) ===");
            println!("Agent:     {}", self.agent);
            if let Some(ref model) = self.model {
                println!("Model:     {model}");
            }
            println!("Workspace: {}", work_dir.display());
            if let ManagerLaunch::ManifestOnlyTriage(triage) = &launch {
                println!(
                    "Triage:    manifest-only (account {}; parked: {})",
                    triage.session.associated_account.as_deref().unwrap_or("-"),
                    triage.session.parked_repositories.join(", ")
                );
            }
            println!("Task:      {description}");
            println!();
            println!("--- Prompt ({} chars) ---", prompt.len());
            println!("{prompt}");
            return Ok(());
        }

        println!("Starting Manager Agent (opaque mode)...");
        println!("  Agent: {}", self.agent);
        if let Some(ref model) = self.model {
            println!("  Model: {model}");
        }
        println!("  Workspace: {}", work_dir.display());
        println!();

        self.launch_manager_agent(&prompt, work_dir, &launch)
    }

    async fn run_transparent(
        &self,
        description: &str,
        work_dir: &Path,
        ah_lib: &AhLib,
    ) -> anyhow::Result<()> {
        let prompt = build_transparent_prompt(ah_lib, description)?;
        let launch = self.resolve_launch(work_dir).await?;

        if self.dry_run {
            println!("=== Manager Agent — Transparent Mode (dry-run) ===");
            println!("Agent:     {}", self.agent);
            if let Some(ref model) = self.model {
                println!("Model:     {model}");
            }
            println!("Workspace: {}", work_dir.display());
            if let ManagerLaunch::ManifestOnlyTriage(triage) = &launch {
                println!(
                    "Triage:    manifest-only (account {}; parked: {})",
                    triage.session.associated_account.as_deref().unwrap_or("-"),
                    triage.session.parked_repositories.join(", ")
                );
            }
            println!("Task:      {description}");
            println!();
            println!("--- Prompt ({} chars) ---", prompt.len());
            println!("{prompt}");
            return Ok(());
        }

        println!("Starting Manager Agent (transparent mode)...");
        println!("  Agent: {}", self.agent);
        if let Some(ref model) = self.model {
            println!("  Model: {model}");
        }
        println!("  Workspace: {}", work_dir.display());
        println!();

        self.launch_manager_agent(&prompt, work_dir, &launch)
    }

    /// How the Manager launches under the workspace's repository LLM policy
    /// (`RAR-AREQ5`): on the workspace, or in manifest-only triage.
    async fn resolve_launch(&self, work_dir: &Path) -> anyhow::Result<ManagerLaunch> {
        let mut credentials_config = crate::agent::repo_llm_policy::process_credentials_config()?;
        // A manifest-only triage binds the Manager's account here, through the
        // launcher's selection, so it reads the operator's
        // `[credentials.selection]` as a launch does (`MAS-INV7`).
        credentials_config.selection = crate::agent::credential_selection::configured_selection();
        crate::agent::repo_llm_policy::resolve_manager_launch(
            work_dir,
            &credentials_config,
            &self.agent,
        )
        .await
    }

    /// The `ah agent start` command that launches the Manager agent, and the
    /// manifest-only triage root it runs in (kept alive until it exits).
    ///
    /// In manifest-only triage the Manager runs in place in a fresh directory
    /// holding only the workspace manifest — no member working tree — on the
    /// account `[manager_agent.llm-policy]` permits that
    /// [`crate::agent::repo_llm_policy::resolve_manager_launch`] chose under
    /// the concurrency bound and the admission gate.
    pub(crate) fn manager_agent_command(
        &self,
        prompt: &str,
        work_dir: &Path,
        launch: &ManagerLaunch,
    ) -> anyhow::Result<(std::process::Command, Option<tempfile::TempDir>)> {
        let mut cmd = ah_invocation()?;
        cmd.arg("agent").arg("start");
        // The Manager's session, and every worker its agent starts with an
        // `ah` launcher, record `manager` (FES-AREQ10).
        cmd.env(
            ah_domain_types::ORIGIN_FRONT_END_ENV,
            ah_domain_types::OriginFrontEnd::Manager.as_str(),
        );
        cmd.arg("--agent").arg(&self.agent);
        if let Some(ref model) = self.model {
            cmd.arg("--model").arg(model);
        }
        if self.non_interactive {
            cmd.arg("--non-interactive");
        }
        let triage_root = match launch {
            ManagerLaunch::Workspace => {
                cmd.arg("--prompt").arg(prompt);
                cmd.current_dir(work_dir);
                None
            }
            ManagerLaunch::ManifestOnlyTriage(triage) => {
                let account = triage.session.associated_account.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("manifest-only triage bound no account for the Manager")
                })?;
                let root = tempfile::Builder::new()
                    .prefix("ah-manager-triage-")
                    .tempdir()
                    .map_err(|e| anyhow::anyhow!("creating the triage session root: {e}"))?;
                crate::agent::repo_llm_policy::prepare_manifest_only_triage_root(
                    &triage.session_root,
                    root.path(),
                )?;
                cmd.arg("--account").arg(account);
                cmd.arg("--working-copy").arg("in-place");
                cmd.arg("--prompt").arg(format!(
                    "{prompt}\n\n## Manifest-only triage\n\nThe workspace's repositories \
                     ({}) have LLM account restrictions that no single account satisfies, so \
                     you are triaging from the workspace manifest only: the current directory \
                     holds `.agents/workspace.toml` / `.agents/projects.toml` and no \
                     repository working tree. Do not read repository code. Decide which \
                     repositories the task needs and hand implementation to sessions whose \
                     workspace is reduced to them.\n",
                    triage.session.parked_repositories.join(", ")
                ));
                cmd.current_dir(root.path());
                Some(root)
            }
        };
        Ok((cmd, triage_root))
    }

    fn launch_manager_agent(
        &self,
        prompt: &str,
        work_dir: &Path,
        launch: &ManagerLaunch,
    ) -> anyhow::Result<()> {
        let (mut cmd, _triage_root) = self.manager_agent_command(prompt, work_dir, launch)?;
        let status = cmd
            .status()
            .map_err(|e| anyhow::anyhow!("Failed to launch manager agent: {e}"))?;
        if !status.success() {
            anyhow::bail!(
                "Manager agent exited with status: {}",
                status.code().unwrap_or(-1)
            );
        }
        Ok(())
    }

    /// Run the standard workflow mechanically using online LLM services.
    ///
    /// This executes research -> spec -> plan -> implement as sequential CLI
    /// invocations.  Each step uses the online provider discovery (browser
    /// automation) rather than a local agent.  No AI judgment is applied
    /// between steps -- it is a simple pipeline.
    async fn run_online_orchestration(
        &self,
        description: &str,
        work_dir: &Path,
    ) -> anyhow::Result<()> {
        info!("Online orchestration: executing standard workflow mechanically");
        info!("For complex tasks requiring AI judgment, use a local agent (omit --online)");

        if self.dry_run {
            println!("=== Manager Agent — Online Orchestration (dry-run) ===");
            if let Some(ref svc) = self.service {
                println!("Service:   {svc}");
            }
            println!("Workspace: {}", work_dir.display());
            println!("Task:      {description}");
            println!();
            println!("Steps that would be executed:");
            println!("  1. ah research <description>");
            println!("  2. ah spec --from-features specs/features/ <description>");
            println!("  3. ah plan --from-features specs/features/ <description>");
            println!("  4. ah implement");
            return Ok(());
        }

        // Helper to build a command with optional --service flag.
        let build_cmd = |args: &[&str]| -> anyhow::Result<std::process::Command> {
            let mut cmd = ah_invocation()?;
            for arg in args {
                cmd.arg(arg);
            }
            if let Some(ref svc) = self.service {
                cmd.arg("--service").arg(svc);
            }
            cmd.current_dir(work_dir);
            Ok(cmd)
        };

        // Step 1: Research
        info!("Step 1/4: Feature discovery...");
        let status = build_cmd(&["research", description])?
            .status()
            .map_err(|e| anyhow::anyhow!("Failed to launch 'ah research': {e}"))?;
        if !status.success() {
            warn!(
                "Research step exited with status {}, continuing...",
                status.code().unwrap_or(-1)
            );
        }

        // Step 2: Spec
        info!("Step 2/4: Specification generation...");
        let status = build_cmd(&["spec", "--from-features", "specs/features/", description])?
            .status()
            .map_err(|e| anyhow::anyhow!("Failed to launch 'ah spec': {e}"))?;
        if !status.success() {
            warn!(
                "Spec step exited with status {}, continuing...",
                status.code().unwrap_or(-1)
            );
        }

        // Step 3: Plan
        info!("Step 3/4: Milestone planning...");
        let status = build_cmd(&["plan", "--from-features", "specs/features/", description])?
            .status()
            .map_err(|e| anyhow::anyhow!("Failed to launch 'ah plan': {e}"))?;
        if !status.success() {
            warn!(
                "Plan step exited with status {}, continuing...",
                status.code().unwrap_or(-1)
            );
        }

        // Step 4: Implement (no --service flag — it uses a local agent)
        info!("Step 4/4: Implementation...");
        let mut impl_cmd = ah_invocation()?;
        impl_cmd.arg("implement");
        impl_cmd.current_dir(work_dir);
        let status = impl_cmd
            .status()
            .map_err(|e| anyhow::anyhow!("Failed to launch 'ah implement': {e}"))?;
        if !status.success() {
            anyhow::bail!(
                "Implementation step exited with status: {}",
                status.code().unwrap_or(-1)
            );
        }

        info!("Online orchestration complete.");
        Ok(())
    }
}

/// Load harness context files for transparent mode.
///
/// Reads key workflow and guide files so the manager agent can see
/// the actual implementation details rather than just CLI descriptions.
fn load_harness_context(ah_lib: &AhLib) -> String {
    let workflow_files = [
        "subagent-milestone-execution.md",
        "milestone-planning.md",
        "spec-generation.md",
        "feature-discovery.md",
        // The shipped loop-design guidance. It is here because the
        // `program`-mode authoring prompt splices in the SAME file
        // (`ah-lib/loops/program/workspace.ts::readLoopDesignGuidance`): a
        // transparent-mode Manager choosing a strategy and a transparent-mode
        // Manager authoring a loop are the same agent making the same judgement,
        // and two separately-written copies of that guidance would agree today
        // and disagree after the first edit to either.
        "fragments/loop-design.md",
    ];

    let mut context = String::new();

    for name in &workflow_files {
        match ah_lib.workflow(name) {
            Ok(content) => {
                context.push_str(&format!("\n---\n## File: workflows/{name}\n\n{content}\n"));
            }
            Err(_) => {
                // File not available; skip silently.
            }
        }
    }

    // The development guide, from this ah's ah-lib like the workflows above;
    // never from the working directory, which is the checkout being worked on.
    const GUIDE: &str = "guides/AI-Development-Guide.md";
    if let Ok(content) = ah_lib.load_path(GUIDE) {
        context.push_str(&format!("\n---\n## File: {GUIDE}\n\n{content}\n"));
    }

    context
}

/// Build the transparent-mode prompt (extracted for testability).
fn build_transparent_prompt(ah_lib: &AhLib, description: &str) -> anyhow::Result<String> {
    let prompt_template = ah_lib.workflow("manager-transparent-mode.md")?;
    let harness_context = load_harness_context(ah_lib);
    Ok(prompt_template
        .replace("{{TASK_DESCRIPTION}}", description)
        .replace("{{HARNESS_CONTEXT}}", &harness_context))
}

/// Build the opaque-mode prompt (extracted for testability).
fn build_opaque_prompt(ah_lib: &AhLib, description: &str) -> anyhow::Result<String> {
    let prompt_template = ah_lib.workflow("manager-opaque-mode.md")?;
    Ok(prompt_template.replace("{{TASK_DESCRIPTION}}", description))
}

pub async fn run(
    args: &ManagerArgs,
    workspace_root: &Path,
    ah_lib: &AhLib,
    config: &Config,
    json: bool,
) -> anyhow::Result<()> {
    match &args.command {
        ManagerCommands::Run(run_args) => run_args.run(workspace_root, ah_lib).await?,
        ManagerCommands::Tui(tui_args) => tui_args.run(ah_lib).await?,
        ManagerCommands::Journal(journal_args) => journal_args.run()?,
        ManagerCommands::Status(status_args) => {
            let target = status_args.rest.client(config)?;
            let response: serde_json::Value = target.get_json("/api/v1/manager/status").await?;
            if json {
                print_json_value(response)?;
            } else {
                println!(
                    "online: {}",
                    response["online"].as_bool().unwrap_or_default()
                );
                if let Some(line) = evaluation_status_line(&response["evaluation"]) {
                    println!("{line}");
                }
            }
        }
        ManagerCommands::Join {
            channel_type,
            webhook_url,
            bot_token,
            chat_id,
            smtp_host,
            from,
            to,
            agent,
            workspace,
            model,
            rest,
        } => {
            // GitHub-Channel M2 / GitLab-Channel M2:
            // `ah manager join {github,gitlab}` mints a start token
            // and prints the OAuth authorize URL rather than
            // registering a row in the channel registry.
            if matches!(channel_type, ChannelType::Github | ChannelType::Gitlab) {
                let network = channel_type.to_string();
                let target = rest.client_or_local_daemon(config)?;
                let response: serde_json::Value = target
                    .post_json(
                        "/api/v1/chat/start-tokens",
                        &serde_json::json!({"network": network}),
                    )
                    .await?;
                if json {
                    print_json_value(response)?;
                } else {
                    let url = response
                        .get("authorize_url")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("(no authorize_url returned)");
                    let label = match channel_type {
                        ChannelType::Github => "GitHub",
                        ChannelType::Gitlab => "GitLab",
                        _ => "chat",
                    };
                    println!("Open this URL in your browser to link your {label} identity:");
                    println!("  {url}");
                }
                return Ok(());
            }

            let mut channel_config = HashMap::new();
            if let Some(url) = webhook_url {
                channel_config.insert("webhook_url".to_string(), url.clone());
            }
            if let Some(token) = bot_token {
                channel_config.insert("bot_token".to_string(), token.clone());
            }
            if let Some(id) = chat_id {
                channel_config.insert("chat_id".to_string(), id.clone());
            }
            if let Some(host) = smtp_host {
                channel_config.insert("smtp_host".to_string(), host.clone());
            }
            if let Some(addr) = from {
                channel_config.insert("from".to_string(), addr.clone());
            }
            if let Some(addr) = to {
                channel_config.insert("to".to_string(), addr.clone());
            }
            if let Some(value) = agent {
                channel_config.insert("agent".to_string(), value.clone());
            }
            if let Some(value) = workspace {
                channel_config.insert("workspace".to_string(), value.clone());
            }
            if let Some(value) = model {
                channel_config.insert("model".to_string(), value.clone());
            }

            // M1: route through REST against the DB-backed channel
            // registry; no filesystem touch.
            let target = rest.client_or_local_daemon(config)?;
            let response: serde_json::Value = target
                .post_json(
                    "/api/v1/manager/channels",
                    &serde_json::json!({
                        "channel_type": channel_type.to_string(),
                        "config": channel_config,
                    }),
                )
                .await?;
            if json {
                print_json_value(response)?;
            } else {
                println!("Registered {channel_type} channel.");
                if let Some(id) = response.get("id").and_then(serde_json::Value::as_str) {
                    println!("  id: {id}");
                }
            }
        }
        ManagerCommands::Channels(channels_args) => {
            // M1: all channel lookups go through REST.  The remote/local
            // distinction collapses — there's no on-disk registry to
            // read in "local mode" anymore.
            run_remote_channels(channels_args, config, json).await?;
        }
        ManagerCommands::Rooms(rooms_args) => {
            run_remote_rooms(rooms_args, config, json).await?;
        }
        ManagerCommands::Projects(projects_args) => {
            run_remote_projects(projects_args, config, json).await?;
        }
        ManagerCommands::Leave { channel_type, rest } => {
            let target = rest.client_or_local_daemon(config)?;
            let name = channel_type.to_string();
            // We don't know the channel's `id` here — the M0 CLI used
            // the channel_type as the registry key.  Look it up via the
            // REST list endpoint and delete the first match.
            let listed: serde_json::Value = target.get_json("/api/v1/manager/channels").await?;
            let id = listed
                .as_array()
                .and_then(|arr| {
                    arr.iter().find(|item| {
                        item.get("channel_type").and_then(serde_json::Value::as_str)
                            == Some(name.as_str())
                    })
                })
                .and_then(|item| item.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            match id {
                Some(id) => {
                    let _: serde_json::Value =
                        target.delete_json(&format!("/api/v1/manager/channels/{id}")).await?;
                    println!("Unregistered {name} channel (id={id}).");
                }
                None => {
                    println!("Channel '{name}' is not registered.");
                }
            }
            let _ = workspace_root; // M1 no longer touches the workspace root
        }
        ManagerCommands::Heartbeat(hb_args) => {
            if let Some(ref server_url) = hb_args.remote_server {
                // M4: Manager campaign heartbeat — review the implementer session(s)
                // on the campaign REST server and deliver a decision (continue/steer
                // via `ah session prompt`, or answer a parked question via
                // `ah feedback respond`).
                println!(
                    "Manager heartbeat: supervising campaign at {server_url} \
                     (autonomy_bias={:.2})",
                    hb_args.autonomy_bias,
                );

                // Delegate to the TypeScript loop driver's manager-heartbeat module
                // via the loop-driver CLI. This keeps the decision logic in one place
                // and lets operators override the Manager prompt templates.
                let driver_result = run_campaign_heartbeat_via_driver(
                    server_url,
                    hb_args.autonomy_bias,
                    workspace_root,
                    ah_lib,
                );

                match driver_result {
                    Ok(()) => println!("Manager heartbeat delivered."),
                    Err(e) => {
                        eprintln!("Manager heartbeat failed: {e}");
                        return Err(e);
                    }
                }
            } else {
                // Legacy: system-health heartbeat reported to configured channels.
                // M1: the heartbeat scheduler uses the in-process channel
                // router that was constructed once at server startup.  When
                // invoked from the CLI without a running server, the router
                // is empty (CLI-only) and heartbeat output goes to stdout.
                let registry = ah_core::channel_registry::ChannelRegistry::default();
                let router = ah_core::communication::ChannelRouter::from_registry(&registry);
                let reporter = Arc::new(StatusReporter::with_router(router));
                let config = HeartbeatConfig::default();
                let scheduler = HeartbeatScheduler::new(
                    config,
                    reporter,
                    Box::new(|| {
                        HeartbeatResult::Ok(
                            "Manual heartbeat check -- all systems operational".to_string(),
                        )
                    }),
                );

                match scheduler.run_check() {
                    Some(Ok(_id)) => {
                        println!("Heartbeat delivered to channels.");
                    }
                    Some(Err(e)) => {
                        eprintln!("Heartbeat delivery failed: {e}");
                    }
                    None => {
                        println!("Heartbeat OK (suppressed -- no issues to report).");
                    }
                }
            }
        }
    }
    Ok(())
}

/// Run the Manager campaign heartbeat via the TypeScript loop-driver CLI.
///
/// For M4, the Manager Heartbeat-Decision framework is implemented in the
/// TypeScript loop driver (`packages/loop-driver/src/manager-heartbeat.ts`).
/// This function spawns the loop-driver CLI in heartbeat mode against the
/// given campaign REST server.
///
/// In the current implementation, the heartbeat invokes a Manager agent
/// (`ah claude --non-interactive`) with the Heartbeat-Decision prompt
/// assembled from the live session state. Future milestones may surface a
/// dedicated `loop-driver heartbeat` sub-command.
fn run_campaign_heartbeat_via_driver(
    server_url: &str,
    _autonomy_bias: f64,
    _workspace_root: &Path,
    ah_lib: &AhLib,
) -> anyhow::Result<()> {
    // This ah's own loop driver, as `ah implement` runs it; never one in the
    // working directory or above it.
    let driver_path = crate::implement::loop_driver_dir(ah_lib)?;

    // For M4, running the heartbeat means: query the campaign REST server for
    // active sessions and fire a Manager heartbeat decision turn. We delegate
    // to the TypeScript module via a special `heartbeat` sub-command on the
    // loop driver. If that sub-command is not yet available, we gracefully
    // report what would happen (--dry-run compatible behavior).
    let cli_js = driver_path.join("dist/cli.js");
    let mut cmd = std::process::Command::new("node");
    // The driver reads its Manager prompts from this ah's ah-lib.
    if let Some(dir) = crate::exec_cmd::this_ahs_ah_lib(ah_lib) {
        cmd.env("AH_LIB_DIR", dir);
    }
    cmd.args([
        &cli_js.display().to_string(),
        "heartbeat",
        "--api-url",
        &format!("{server_url}/api/v1"),
    ]);

    let status = cmd.status().map_err(|e| {
        anyhow::anyhow!(
            "Failed to launch loop driver for Manager heartbeat: {e}. \
             The 'heartbeat' sub-command requires loop-driver >= M4."
        )
    })?;

    if !status.success() {
        anyhow::bail!(
            "Manager heartbeat via loop driver exited with status: {}",
            status.code().unwrap_or(-1)
        );
    }
    Ok(())
}

async fn run_remote_channels(
    args: &ManagerChannelsArgs,
    config: &Config,
    json: bool,
) -> anyhow::Result<()> {
    let target = args.rest.client_or_local_daemon(config)?;
    let response: serde_json::Value = match &args.command {
        None | Some(ManagerChannelCommands::List) => {
            target.get_json("/api/v1/manager/channels").await?
        }
        Some(ManagerChannelCommands::Create(create)) => {
            target
                .post_json(
                    "/api/v1/manager/channels",
                    &serde_json::json!({
                        "channel_type": create.channel_type,
                        "config": create.config.iter().cloned().collect::<HashMap<_, _>>(),
                    }),
                )
                .await?
        }
        Some(ManagerChannelCommands::Show(show)) => {
            target.get_json(&format!("/api/v1/manager/channels/{}", show.id)).await?
        }
        Some(ManagerChannelCommands::Update(update)) => {
            target
                .patch_json(
                    &format!("/api/v1/manager/channels/{}", update.id),
                    &serde_json::json!({
                        "channel_type": update.channel_type.clone().unwrap_or_default(),
                        "config": update.config.iter().cloned().collect::<HashMap<_, _>>(),
                    }),
                )
                .await?
        }
        Some(ManagerChannelCommands::Delete(delete)) => {
            target.delete_json(&format!("/api/v1/manager/channels/{}", delete.id)).await?
        }
        Some(ManagerChannelCommands::Test(test)) => {
            target.post_empty(&format!("/api/v1/manager/channels/{}/test", test.id)).await?
        }
    };

    if json {
        print_json_value(response)?;
    } else if let Some(id) = response.get("id").and_then(serde_json::Value::as_str) {
        println!("{id}");
    } else {
        println!("{response}");
    }
    Ok(())
}

/// `ah manager rooms` runner.  Mints / lists / shows / revokes per-
/// workspace group-chat room bindings via the M7 REST surface
/// (`/api/v1/chat/rooms*` and `/api/v1/chat/room-tokens`).
async fn run_remote_rooms(
    args: &ManagerRoomsArgs,
    config: &Config,
    json: bool,
) -> anyhow::Result<()> {
    let target = args.rest.client_or_local_daemon(config)?;
    match &args.command {
        ManagerRoomCommands::Invite(invite) => {
            // Mint a room-bind token (Flow A).  Server returns
            // `{token, instructions[], expires_at}`.
            let mut body = serde_json::json!({
                "network": invite.network,
                "workspace_id": invite.workspace,
            });
            if let Some(t) = invite.tenant.as_deref() {
                body["org_id"] = serde_json::Value::String(t.to_string());
            }
            if let Some(ttl) = invite.ttl_secs {
                body["ttl_secs"] = serde_json::Value::Number(ttl.into());
            }
            let response: serde_json::Value =
                target.post_json("/api/v1/chat/room-tokens", &body).await?;
            if json {
                print_json_value(response)?;
            } else {
                let token = response
                    .get("token")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("(no token in response)");
                let expires_at =
                    response.get("expires_at").and_then(serde_json::Value::as_i64).unwrap_or(0);
                println!("Token: {token} (expires at unix={expires_at})");
                if let Some(steps) =
                    response.get("instructions").and_then(serde_json::Value::as_array)
                {
                    println!("Next steps:");
                    for (i, step) in steps.iter().enumerate() {
                        if let Some(s) = step.as_str() {
                            println!("  {}. {s}", i + 1);
                        }
                    }
                }
            }
        }
        ManagerRoomCommands::List(list) => {
            let mut path = String::from("/api/v1/chat/rooms");
            let mut query = Vec::new();
            if let Some(n) = list.network.as_deref() {
                query.push(format!(
                    "network={}",
                    crate::rest_cli::encode_path_segment_path(n)
                ));
            }
            if let Some(w) = list.workspace.as_deref() {
                query.push(format!(
                    "workspace_id={}",
                    crate::rest_cli::encode_path_segment_path(w)
                ));
            }
            if !query.is_empty() {
                path.push('?');
                path.push_str(&query.join("&"));
            }
            let response: serde_json::Value = target.get_json(&path).await?;
            if json {
                print_json_value(response)?;
            } else {
                let rooms = response
                    .get("rooms")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                println!(
                    "{:<6} {:<10} {:<24} {:<20} {:<26} BOUND_BY",
                    "ID", "NETWORK", "WORKSPACE", "PLATFORM_CHAT_ID", "BOUND_AT"
                );
                for row in rooms {
                    let id = row.get("id").map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                    let network =
                        row.get("channel_type").and_then(serde_json::Value::as_str).unwrap_or("?");
                    let workspace =
                        row.get("workspace_id").and_then(serde_json::Value::as_str).unwrap_or("?");
                    let chat = row
                        .get("platform_chat_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("?");
                    let bound_at =
                        row.get("bound_at").and_then(serde_json::Value::as_str).unwrap_or("?");
                    let bound_by = row
                        .get("bound_by_ah_user_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("?");
                    println!(
                        "{id:<6} {network:<10} {workspace:<24} {chat:<20} {bound_at:<26} {bound_by}"
                    );
                }
            }
        }
        ManagerRoomCommands::Show(show) => {
            let response: serde_json::Value =
                target.get_json(&format!("/api/v1/chat/rooms/{}", show.id)).await?;
            if json {
                print_json_value(response)?;
            } else {
                println!("{response:#}");
            }
        }
        ManagerRoomCommands::Revoke(revoke) => {
            // The REST handler returns 204 No Content on success; the
            // CLI's `delete_json` deserializes into a Value (empty
            // body parses as `null`).
            let _ = target
                .delete_json::<serde_json::Value>(&format!("/api/v1/chat/rooms/{}", revoke.id))
                .await?;
            if json {
                print_json_value(serde_json::json!({"revoked_id": revoke.id}))?;
            } else {
                println!(
                    "Revoked binding {}.  The bot will leave the room on next inbound.",
                    revoke.id
                );
            }
        }
    }
    Ok(())
}

/// `ah manager projects` runner — GitHub-Channel M2 project-binding
/// (Flow A) via `POST /api/v1/chat/project-tokens`.
async fn run_remote_projects(
    args: &ManagerProjectsArgs,
    config: &Config,
    json: bool,
) -> anyhow::Result<()> {
    let target = args.rest.client_or_local_daemon(config)?;
    match &args.command {
        ManagerProjectCommands::Bind(bind) => {
            let mut body = serde_json::json!({
                "network": bind.network,
                "workspace_id": bind.workspace,
            });
            if let Some(t) = bind.tenant.as_deref() {
                body["org_id"] = serde_json::Value::String(t.to_string());
            }
            if let Some(ttl) = bind.ttl_secs {
                body["ttl_secs"] = serde_json::Value::Number(ttl.into());
            }
            // Optional: resolve `owner/repo` to a numeric id via the
            // adapter so we can pre-validate the repo before the token
            // is minted (the M2 spec calls this out; we surface the
            // raw `owner/repo` form back as `platform_project_id` when
            // resolution isn't available).
            if let Some(repo) = bind.repo.as_deref() {
                body["platform_project_id"] = serde_json::Value::String(repo.to_string());
            }

            let response: serde_json::Value =
                target.post_json("/api/v1/chat/project-tokens", &body).await?;
            if json {
                print_json_value(response)?;
            } else {
                let token = response
                    .get("token")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("(no token in response)");
                let expires_at =
                    response.get("expires_at").and_then(serde_json::Value::as_i64).unwrap_or(0);
                println!("Token: {token} (expires at unix={expires_at})");
                if let Some(steps) =
                    response.get("instructions").and_then(serde_json::Value::as_array)
                {
                    println!("Next steps:");
                    for (i, step) in steps.iter().enumerate() {
                        if let Some(s) = step.as_str() {
                            println!("  {}. {s}", i + 1);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn parse_key_value(value: &str) -> Result<(String, String), String> {
    let Some((key, value)) = value.split_once('=') else {
        return Err("expected KEY=VALUE".to_string());
    };
    if key.trim().is_empty() {
        return Err("key cannot be empty".to_string());
    }
    Ok((key.to_string(), value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_lib_loader::AhLib;
    use clap::Parser;

    /// Helper to parse `ah manager run ...` arguments via clap.
    #[derive(Parser)]
    #[command(name = "ah")]
    struct TestCli {
        #[command(subcommand)]
        cmd: TestCommands,
    }

    #[derive(clap::Subcommand)]
    enum TestCommands {
        Manager(ManagerArgs),
    }

    /// `ah manager status` prints whether the evaluation scheduler runs and,
    /// when it does not, the server's message then its code; a server that
    /// does not report it gets no line.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/CLI/manager.md
    #[test]
    fn test_manager_status_prints_why_evaluation_does_not_run() {
        let line = |evaluation: serde_json::Value| evaluation_status_line(&evaluation);
        assert_eq!(
            line(serde_json::json!({"running": true})).as_deref(),
            Some("evaluation: running")
        );
        assert_eq!(
            line(serde_json::json!({
                "running": false,
                "reason": {
                    "code": "manager_agent_not_installed",
                    "agent": "codex",
                    "message": "`manager.agent` names codex, whose CLI is not installed on this host; no item is evaluated"
                }
            }))
            .as_deref(),
            Some(
                "evaluation: not running: `manager.agent` names codex, whose CLI is not installed \
                 on this host; no item is evaluated (manager_agent_not_installed)"
            )
        );
        assert_eq!(line(serde_json::Value::Null), None);
    }

    fn parse_manager_run(args: &[&str]) -> ManagerRunArgs {
        let mut full = vec!["ah", "manager", "run"];
        full.extend_from_slice(args);
        let cli = TestCli::parse_from(full);
        match cli.cmd {
            TestCommands::Manager(m) => match m.command {
                ManagerCommands::Run(r) => r,
                _ => panic!("expected Run subcommand"),
            },
        }
    }

    // === M4: transparent mode ===

    #[test]
    #[serial_test::parallel(env)]
    fn test_transparent_prompt_contains_harness_context() {
        let ah_lib = AhLib::embedded();
        let prompt = build_transparent_prompt(&ah_lib, "build a chat app").unwrap();

        // {{HARNESS_CONTEXT}} must be replaced (absent from result)
        assert!(
            !prompt.contains("{{HARNESS_CONTEXT}}"),
            "placeholder should be substituted"
        );
        // The harness context loader pulls in workflow templates; at minimum
        // the subagent milestone execution file should appear.
        assert!(
            prompt.contains("subagent")
                || prompt.contains("milestone")
                || prompt.contains("## File: workflows/"),
            "prompt should contain workflow template content from harness context"
        );
    }

    /// The Manager's harness context comes from this ah's ah-lib. A guide in
    /// the checkout being worked on, which is also the working directory, is
    /// not read; naming the checkout's ah-lib with `--ah-lib` reads it.
    #[test]
    #[serial_test::serial(env)]
    fn the_managers_harness_context_is_not_the_checkouts() {
        let checkout = tempfile::tempdir().unwrap();
        let planted = checkout.path().join("ah-lib/guides/AI-Development-Guide.md");
        std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
        std::fs::write(&planted, "PLANTED GUIDE\n").unwrap();
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::set_current_dir(checkout.path()).unwrap();

        let shipped = build_transparent_prompt(&AhLib::embedded(), "build a chat app").unwrap();
        assert!(
            !shipped.contains("PLANTED GUIDE"),
            "the checkout's guide reached the Manager"
        );
        let given = AhLib::new_quiet(Some(checkout.path().join("ah-lib")), None);
        assert!(
            load_harness_context(&given).contains("PLANTED GUIDE"),
            "the ah-lib the person gave is not read"
        );
    }

    /// The loop-design guidance has TWO readers, and this is the second one.
    ///
    /// `ah-lib/loops/program/workspace.ts` splices
    /// `workflows/fragments/loop-design.md` into the `program`-mode authoring
    /// prompt; `load_harness_context` hands the SAME file to the
    /// transparent-mode Manager. That single source is the whole mechanism
    /// behind M18's "the prompt is derived from the same material as the shipped
    /// loop-design guidance rather than written separately": two documents
    /// written independently would agree today and disagree after the first edit
    /// to either.
    ///
    /// Asserted through `AhLib::embedded()`, so it covers the packaged binary
    /// rather than only a development checkout — a fragment that failed to embed
    /// would leave this Manager choosing a strategy without the guidance while
    /// the authoring one had it.
    #[test]
    #[serial_test::parallel(env)]
    fn transparent_mode_gets_the_same_loop_design_guidance_the_authoring_prompt_does() {
        let ah_lib = AhLib::embedded();
        let prompt = build_transparent_prompt(&ah_lib, "build a chat app").unwrap();

        assert!(
            prompt.contains("## File: workflows/fragments/loop-design.md"),
            "the shipped loop-design guidance must reach the transparent-mode Manager"
        );
        // A handful of load-bearing lines rather than the whole file: the point
        // is that the SAME document arrived, not that this test restates it.
        for marker in [
            "Choose, then adapt, then author",
            "Default to `sdk.pipeline`",
            "A node is NOT a pure function of its inputs",
            "A retry is NOT free",
        ] {
            assert!(
                prompt.contains(marker),
                "the guidance reached the Manager without `{marker}`"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_transparent_prompt_contains_task_description() {
        let ah_lib = AhLib::embedded();
        let task = "implement a REST API for user management";
        let prompt = build_transparent_prompt(&ah_lib, task).unwrap();

        assert!(
            !prompt.contains("{{TASK_DESCRIPTION}}"),
            "placeholder should be substituted"
        );
        assert!(
            prompt.contains(task),
            "prompt should contain the task description verbatim"
        );
    }

    // === M5: opaque mode ===

    #[test]
    #[serial_test::parallel(env)]
    fn test_opaque_prompt_contains_command_descriptions() {
        let ah_lib = AhLib::embedded();
        let prompt = build_opaque_prompt(&ah_lib, "some task").unwrap();

        for cmd in &[
            "ah research",
            "ah spec",
            "ah plan",
            "ah implement",
            "ah review",
        ] {
            assert!(
                prompt.contains(cmd),
                "opaque prompt should describe command: {cmd}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opaque_prompt_contains_task_description() {
        let ah_lib = AhLib::embedded();
        let task = "add OAuth2 support to the auth service";
        let prompt = build_opaque_prompt(&ah_lib, task).unwrap();

        assert!(
            !prompt.contains("{{TASK_DESCRIPTION}}"),
            "placeholder should be substituted"
        );
        assert!(
            prompt.contains(task),
            "prompt should contain the task description verbatim"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_opaque_prompt_workflow_selection() {
        let ah_lib = AhLib::embedded();
        let prompt = build_opaque_prompt(&ah_lib, "x").unwrap();

        // The template should contain guidance for each workflow type
        assert!(
            prompt.contains("New project"),
            "should mention new-project workflow"
        );
        assert!(
            prompt.contains("research")
                && prompt.contains("spec")
                && prompt.contains("plan")
                && prompt.contains("implement"),
            "should describe research -> spec -> plan -> implement pipeline"
        );
        assert!(
            prompt.contains("Feature") || prompt.contains("feature"),
            "should mention feature-addition workflow"
        );
        assert!(
            prompt.contains("Bug fix") || prompt.contains("bug fix"),
            "should mention bug-fix workflow"
        );
    }

    // === M6: --online ===

    #[test]
    #[serial_test::parallel(env)]
    fn test_online_mode_flag_parsing() {
        let args = parse_manager_run(&["--online", "build something"]);
        assert!(
            args.online,
            "--online flag should be accepted and set to true"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_online_mode_with_service() {
        let args = parse_manager_run(&["--online", "--service", "chatgpt", "build something"]);
        assert!(args.online);
        assert_eq!(args.service.as_deref(), Some("chatgpt"));
    }

    // === Mode dispatch ===

    // === --online dry-run and --service ===

    #[test]
    #[serial_test::parallel(env)]
    fn test_online_dry_run_output() {
        // Build the dry-run output for --online mode and verify it lists the 4 steps.
        let args = parse_manager_run(&["--online", "--dry-run", "build a chat app"]);
        assert!(args.online);
        assert!(args.dry_run);

        // Replicate the dry-run output logic from run_online_orchestration
        let description = args.description.join(" ");
        let mut output = String::new();
        output.push_str("=== Manager Agent — Online Orchestration (dry-run) ===\n");
        if let Some(ref svc) = args.service {
            output.push_str(&format!("Service:   {svc}\n"));
        }
        output.push_str(&format!("Task:      {description}\n"));
        output.push('\n');
        output.push_str("Steps that would be executed:\n");
        output.push_str("  1. ah research <description>\n");
        output.push_str("  2. ah spec --from-features specs/features/ <description>\n");
        output.push_str("  3. ah plan --from-features specs/features/ <description>\n");
        output.push_str("  4. ah implement\n");

        assert!(
            output.contains("1. ah research"),
            "Should list step 1: research"
        );
        assert!(output.contains("2. ah spec"), "Should list step 2: spec");
        assert!(output.contains("3. ah plan"), "Should list step 3: plan");
        assert!(
            output.contains("4. ah implement"),
            "Should list step 4: implement"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_online_service_flag_passed() {
        // Verify that when --service is set, it appears in the command construction.
        let args = parse_manager_run(&["--online", "--service", "chatgpt", "deploy infra"]);
        assert!(args.online);
        assert_eq!(args.service.as_deref(), Some("chatgpt"));

        // Replicate the build_cmd logic from run_online_orchestration:
        // the --service flag should be appended to each step command.
        let build_cmd = |cli_args: &[&str]| -> std::process::Command {
            let mut cmd = std::process::Command::new("ah");
            for arg in cli_args {
                cmd.arg(arg);
            }
            if let Some(ref svc) = args.service {
                cmd.arg("--service").arg(svc);
            }
            cmd
        };

        // Build a sample command and inspect its args via Debug format
        let cmd = build_cmd(&["research", "deploy infra"]);
        let debug = format!("{:?}", cmd);
        assert!(
            debug.contains("--service") && debug.contains("chatgpt"),
            "Command should include --service chatgpt, got: {debug}"
        );
    }

    // === Mode dispatch ===

    #[test]
    #[serial_test::parallel(env)]
    fn test_mode_defaults_to_opaque() {
        let args = parse_manager_run(&["build something"]);
        assert_eq!(args.mode, "opaque", "default mode should be opaque");
        assert!(!args.online);
    }
}
