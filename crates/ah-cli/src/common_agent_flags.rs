// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared agent flags and MCP convenience flag definitions.
//!
//! These structs are reused across direct agent launcher commands (`ah codex`,
//! `ah claude`, …), `ah code`, and `ah review` to avoid duplicating common
//! flag definitions.
//!
//! ## Responsibilities of direct launcher commands
//!
//! Each launcher command (`ah codex`, `ah claude`, etc.) handles:
//!
//! 1. **Agent configuration** — selecting the right agent type, model, MCP
//!    servers, and passing through extra flags.
//! 2. **Sandbox setup** — sandbox is **enabled by default** (unlike `ah agent
//!    start` where it's opt-in). Use `--no-sandbox` to disable.
//! 3. **Session recording** — the command wraps execution with recording and
//!    persists the recording (equivalent to `ah agent record`).
//!
//! Launcher commands are **not** responsible for workspace snapshot/branch
//! setup — that is handled by the TUI/task system that invokes these commands.
//!
//! The ultimate goal is for the existing `ah agent record "ah agent start ..."`
//! flow to be replaced with `ah agent record "ah codex ..."`. This refactoring
//! will only be done after integration tests verify behavioral parity.

use std::path::PathBuf;

use clap::Args;

use ah_domain_types::mcp::{McpServerConfig, McpTransportType};
use ah_domain_types::{
    AgentSoftware, AgentUiStyle, AutoAnswerCategory, OutputFormat, TaskExecutorEngine,
};

use crate::agent::start::{AgentStartArgs, HomeIsolationMode};
use crate::tui::FsSnapshotsType;

// ---------------------------------------------------------------------------
// MCP convenience flags
// ---------------------------------------------------------------------------

/// Well-known MCP servers that can be enabled with short boolean flags.
#[derive(Args, Clone, Debug, Default)]
pub struct McpConvenienceFlags {
    /// Add Puppeteer MCP server (browser automation)
    #[arg(long)]
    pub puppeteer: bool,

    /// Add GitHub MCP server
    #[arg(long)]
    pub github: bool,

    /// Add Context7 MCP server (library documentation)
    #[arg(long)]
    pub context7: bool,

    /// Add Linear MCP server (issue tracker)
    #[arg(long)]
    pub linear: bool,

    /// Add Jira / Atlassian MCP server (issue tracker)
    #[arg(long)]
    pub jira: bool,

    /// Add Slack MCP server
    #[arg(long)]
    pub slack: bool,

    /// Add Discord MCP server
    #[arg(long)]
    pub discord: bool,

    /// Add Microsoft Teams MCP server
    #[arg(long)]
    pub teams: bool,
}

impl McpConvenienceFlags {
    /// Convert enabled flags into a list of `McpServerConfig` entries.
    pub fn to_mcp_servers(&self) -> Vec<McpServerConfig> {
        let mut servers = Vec::new();

        if self.puppeteer {
            servers.push(npx_server(
                "puppeteer",
                "@anthropic-ai/mcp-server-puppeteer",
            ));
        }
        if self.github {
            servers.push(npx_server("github", "@modelcontextprotocol/server-github"));
        }
        if self.context7 {
            servers.push(npx_server("context7", "@anthropic-ai/mcp-server-context7"));
        }
        if self.linear {
            servers.push(npx_server("linear", "@anthropic-ai/mcp-server-linear"));
        }
        if self.jira {
            servers.push(npx_server("jira", "@anthropic-ai/mcp-server-atlassian"));
        }
        if self.slack {
            servers.push(npx_server("slack", "@anthropic-ai/mcp-server-slack"));
        }
        if self.discord {
            servers.push(npx_server("discord", "@anthropic-ai/mcp-server-discord"));
        }
        if self.teams {
            servers.push(npx_server("teams", "@anthropic-ai/mcp-server-teams"));
        }

        servers
    }
}

/// Parse the `--shield-patterns <on|off>` toggle.
///
/// Accepts the documented `on`/`off` spelling as well as the common boolean
/// aliases for convenience.
fn parse_on_off(s: &str) -> Result<bool, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" | "y" => Ok(true),
        "off" | "false" | "no" | "0" | "n" => Ok(false),
        other => Err(format!(
            "invalid value '{other}' for --shield-patterns, expected on or off"
        )),
    }
}

/// Built-in `--llm-api` aliases → base URL. Local backends first, then the
/// well-known cloud providers (mirrors the proxy's provider base URLs). User
/// `[[llm-provider]]` presets take precedence over these.
fn builtin_llm_api_alias(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "ollama" => "http://localhost:11434/v1",
        "llamacpp" | "llama-server" | "llama-cpp" => "http://localhost:8080/v1",
        "openai" => "https://api.openai.com/v1",
        "anthropic" => "https://api.anthropic.com",
        "openrouter" => "https://openrouter.ai/api/v1",
        "google" | "gemini" => "https://generativelanguage.googleapis.com/v1beta",
        "cursor" => "https://api2.cursor.sh",
        "github" | "copilot" => "https://api.github.com",
        _ => return None,
    })
}

/// The built-in `--llm-api` alias names, for help/error text.
const BUILTIN_LLM_API_ALIASES: &str =
    "ollama, llamacpp, openai, anthropic, openrouter, google, cursor, github";

/// Helper: build a stdio-transport MCP server launched via `npx -y <package>`.
fn npx_server(name: &str, package: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        transport_type: McpTransportType::Stdio,
        command: Some("npx".to_string()),
        args: Some(vec!["-y".to_string(), package.to_string()]),
        url: None,
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    }
}

// ---------------------------------------------------------------------------
// Common agent flags
// ---------------------------------------------------------------------------

/// Flags shared across all direct agent launcher commands.
///
/// Sandbox is **enabled by default** in these commands, unlike `ah agent start`
/// where it is opt-in. Use `--no-sandbox` to disable.
#[derive(Args, Clone, Debug)]
pub struct CommonAgentFlags {
    /// Model to use for the agent
    #[arg(long)]
    pub model: Option<String>,

    /// Model to use specifically for Grok agent (overrides --model)
    #[arg(long = "grok-model")]
    pub grok_model: Option<String>,

    /// Launch the cloud-hosted variant of the agent (via browser automation).
    ///
    /// Supported by: Codex (cloud-codex), Copilot (cloud-copilot),
    /// Cursor (cloud-cursor). Gemini cloud variant is available as Jules.
    /// Errors for agents without cloud variants.
    #[arg(long)]
    pub cloud: bool,

    /// Launch the ACP (Agent Control Protocol) flavour of the agent.
    ///
    /// Only supported by agents with native ACP support: Codex, Claude,
    /// Opencode, Goose, Grok. Errors for agents without ACP support.
    #[arg(long)]
    pub acp: bool,

    /// Disable the sandbox (sandbox is enabled by default).
    ///
    /// Without sandbox, the agent runs directly on the host with full access
    /// to the filesystem and network. Use with caution.
    #[arg(long)]
    pub no_sandbox: bool,

    /// Sandbox type when sandbox is enabled
    #[arg(long, default_value = "local")]
    pub sandbox_type: String,

    /// Allow network access in sandbox
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_network: Option<bool>,

    /// Allow container access in sandbox
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_containers: Option<bool>,

    /// Allow VM workloads in sandbox
    #[arg(long = "allow-vms", value_parser = crate::agent::start::parse_bool)]
    pub allow_vms: Option<bool>,

    /// Allow KVM access in sandbox
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_kvm: Option<bool>,

    /// Path to MCP configuration file (JSON format)
    #[arg(long = "mcp-config", value_name = "PATH")]
    pub mcp_config: Option<PathBuf>,

    /// Credential account to use for authentication
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// Strategy for selecting an account when multiple are available and
    /// `--account` is not given. Overrides `accounts.toml` for this
    /// invocation. One of: `default` | `round-robin` | `highest-limit` |
    /// `auto`. See `specs/Public/Credentials-Management.md` for the
    /// policy description. Has no effect when `--account` pins a single
    /// account.
    #[arg(long = "accounts-strategy", value_name = "STRATEGY")]
    pub accounts_strategy: Option<ah_credentials::SelectionStrategy>,

    /// Custom LLM API endpoint: a URL, a `[[llm-provider]]` preset name, or a
    /// built-in alias (ollama, llamacpp, openai, anthropic, openrouter, google,
    /// cursor, github). A matched preset/alias also supplies its default
    /// model/api-key unless overridden by `--model`/`--llm-api-key`.
    #[arg(long, value_name = "ALIAS|URL")]
    pub llm_api: Option<String>,

    /// API key for custom LLM API
    #[arg(long, value_name = "KEY")]
    pub llm_api_key: Option<String>,

    /// Non-interactive mode: agent executes a single turn and exits
    #[arg(long)]
    pub non_interactive: bool,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Relative output files to collect from a VM/devcontainer session after
    /// the agent exits. Internal coordinator surface used by `ah review`.
    #[arg(long = "collect-output-file", value_name = "REL_PATH", hide = true)]
    pub collect_output_files: Vec<PathBuf>,

    /// Enable web search capabilities
    #[arg(long)]
    pub web: bool,

    /// Enable desktop automation session.
    /// Use without a value for auto-allocation, or specify a session name.
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "auto")]
    pub desktop: Option<String>,

    /// Enable browser automation with the named profile (default: "default")
    #[arg(long, value_name = "PROFILE", num_args = 0..=1, default_missing_value = "default")]
    pub browser: Option<String>,

    /// Output format: text (default), basic-text, json, or stream-json
    #[arg(long, default_value = "text")]
    pub output_format: OutputFormat,

    /// Agent UI style: native (default) or ah
    #[arg(long, value_name = "native|ah", default_value = "native")]
    pub agent_ui_style: AgentUiStyle,

    /// LLM API proxy URL to use for routing requests
    #[arg(long, value_name = "URL")]
    pub llm_api_proxy_url: Option<String>,

    /// VM orchestrator backend (auto, tart, lima, qemu, hyperv, virtualbox)
    #[arg(long, default_value = "auto")]
    pub vm_orchestrator: String,

    /// Guest OS to target when picking a VM orchestrator (auto, macos, linux)
    #[arg(long, default_value = "auto")]
    pub vm_guest_os: String,

    /// Name of an existing VM to use for VM-based sandboxing
    #[arg(long)]
    pub vm_name: Option<String>,

    /// Allow sharing the desktop session with another agent
    #[arg(long)]
    pub allow_desktop_sharing: bool,

    /// Install desktop automation skill file (for agents that support skills)
    #[arg(long)]
    pub use_desktop_skill: bool,

    /// Working copy mode for filesystem isolation.
    ///
    /// Defaults to `auto`, which per
    /// `specs/Public/FS-Snapshots/FS-Snapshots-Overview.md` §"Configuration"
    /// means "guarantee source isolation via CoW overlay when available, fall
    /// back to a worktree with a diagnostic otherwise" (i.e. never `in-place`).
    /// Accepted values: `auto|cow-overlay|worktree|in-place`. The legacy alias
    /// `isolated` is still accepted for backward compatibility and decodes to
    /// `auto`.
    #[arg(long, value_enum, default_value = "auto")]
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,

    /// Filesystem snapshot provider.
    ///
    /// Defaults to `auto`, which per
    /// `specs/Public/FS-Snapshots/FS-Snapshots-Overview.md` §"Provider
    /// Selection (Auto)" evaluates providers in the order ZFS → Btrfs →
    /// AgentHarborFS → Git and picks the highest-scoring one. When a CoW overlay is
    /// requested but only Git qualifies, the orchestrator falls back to a
    /// worktree and emits a diagnostic.
    /// Accepted values: `auto|zfs|btrfs|agentharborfs|git|disable`.
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Controls whether third-party agents run with an Agent Harbor managed HOME.
    #[arg(long = "home-isolation", value_enum, default_value = "isolated")]
    pub home_isolation: HomeIsolationMode,

    /// Restore workspace from filesystem snapshot
    #[arg(long, conflicts_with = "starting_point")]
    pub from_snapshot: Option<String>,

    /// Starting point mode for workspace provisioning
    #[arg(long = "starting-point", value_name = "MODE|ID")]
    pub starting_point: Option<ah_domain_types::starting_point::StartingPointMode>,

    /// Task execution engine (native or agent-harbor)
    #[arg(
        long = "task-executor",
        value_enum,
        default_value = "native",
        value_name = "ENGINE"
    )]
    pub task_executor: TaskExecutorEngine,

    /// Categories Agent Harbor may answer automatically (via the Manager)
    /// instead of asking a human. Comma-separated set of
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`).
    /// Precedence-participating (`Option<Vec<_>>`, no clap default); the default
    /// is engine-derived and applied after config merge. For the direct agent
    /// launchers the engine stays `native`, so the default is `none`.
    #[arg(
        long = "auto-answer",
        value_enum,
        value_delimiter = ',',
        value_name = "SET"
    )]
    pub auto_answer: Option<Vec<AutoAnswerCategory>>,

    /// Add an Extra to the effective set for this launch, as
    /// `name[@version][:key=value[,key=value…]]` (the optional inline suffix sets
    /// per-task EX13 option overrides). Repeatable. Resolved AFTER the config
    /// layers merge by the EX12 enablement resolver
    /// ([`crate::extras_resolve::resolve_enablement`], LIVE at launch via
    /// [`crate::agent::extras_launch::resolve_launch_enablement`]): the effective
    /// session-affecting set = merged `extras.<name>.enabled` union + `--with` /
    /// `--without` + disabled/entitlement clamps, mirroring `--auto-answer`. See
    /// `specs/Public/Extras.md`.
    #[arg(long = "with", value_name = "EXTRA")]
    pub with_extras: Vec<String>,

    /// Remove an Extra (by name, version-agnostic) from the effective set for
    /// this launch. Repeatable. Removals always win. See `--with`.
    #[arg(long = "without", value_name = "EXTRA")]
    pub without_extras: Vec<String>,

    /// **EX14** — attach a session-affecting Extra to a specific ROLE (a
    /// session-loop sub-agent or a review role) for this launch. Format
    /// `ROLE:EXTRA[:key=value]`; repeatable. Only `affects_sessions = true`
    /// Extras are eligible per-role. See `specs/Public/Extras.md` §"Per-Role &
    /// Sub-Agent Extras".
    #[arg(long = "role-with", value_name = "ROLE:EXTRA")]
    pub role_with_extras: Vec<String>,

    /// **EX14** — remove a named Extra from a ROLE's set for this launch. Format
    /// `ROLE:EXTRA`; repeatable. See `--role-with`.
    #[arg(long = "role-without", value_name = "ROLE:EXTRA")]
    pub role_without_extras: Vec<String>,

    /// Disable AHR session recording (recording is ON by default)
    #[arg(long)]
    pub no_record: bool,

    /// Disable Agent Harbor monitoring features while preserving basic launch/recording.
    #[arg(long = "no-monitoring")]
    pub no_monitoring: bool,

    /// Disable the session viewer overlay (viewer is ON by default)
    #[arg(long)]
    pub no_viewer: bool,

    /// Outbound Secret Shielding mode for this invocation, overriding config.
    ///
    /// One of `off | on | strict`. `strict` fails closed on outbound bodies it
    /// cannot fully scan and is rejected together with `--no-monitoring` because
    /// the proxy must be in path. See
    /// `specs/Public/Outbound-Secret-Shielding.md`.
    #[arg(long = "secret-shield", value_name = "off|on|strict")]
    pub secret_shield: Option<ah_config_types::secret_shielding::SecretShieldMode>,

    /// Add a known secret value (or read it from `@FILE`) to shield for this
    /// invocation. Repeatable.
    #[arg(long = "shield-secret", value_name = "VALUE|@FILE")]
    pub shield_secret: Vec<String>,

    /// Add secret-bearing files (e.g. `.env`, `*.pem`) whose values should be
    /// shielded for this invocation. Repeatable.
    #[arg(long = "shield-from", value_name = "PATH|GLOB")]
    pub shield_from: Vec<String>,

    /// Toggle the detect-secrets-style backstop for undeclared secrets for this
    /// invocation (`on` | `off`).
    #[arg(long = "shield-patterns", value_name = "on|off", value_parser = parse_on_off)]
    pub shield_patterns: Option<bool>,

    /// Comma-separated allowlist of privileged commands that may run with `sudo`
    /// without prompting (still audited). Supplying this ARMS the sudo broker.
    /// See `specs/Public/Sandboxing/Sudo-Broker.md`.
    #[arg(long = "allowed-sudo-commands", value_name = "PATTERNS")]
    pub allowed_sudo_commands: Option<String>,

    /// Permit the agent to request additional privileged commands at runtime via
    /// `ah agent request-sudo`. Supplying this ARMS the sudo broker.
    #[arg(long = "allow-dynamic-sudo")]
    pub allow_dynamic_sudo: bool,

    /// Default elevation identity for approved sudo commands (default `root`).
    #[arg(long = "sudo-run-as", value_name = "USER")]
    pub sudo_run_as: Option<String>,

    /// Force the per-session `sudo -v` backend even if a privileged daemon
    /// exists (sets `sudo.use-daemon = false`).
    #[arg(long = "no-sudo-daemon")]
    pub no_sudo_daemon: bool,

    /// Permit the agent to request runtime access to a network domain via
    /// `ah agent request-domain`. Arms the egress broker (EG0). Security-critical
    /// (monotonic policy floor). See specs/Public/Sandboxing/Egress-Broker.md.
    #[arg(long = "allow-dynamic-domains")]
    pub allow_dynamic_domains: bool,

    /// MCP convenience flags (--puppeteer, --github, --context7, etc.)
    #[command(flatten)]
    pub mcp: McpConvenienceFlags,
}

impl CommonAgentFlags {
    /// Whether direct-launcher recording should avoid the interactive viewer.
    pub(crate) fn recording_headless(&self) -> bool {
        self.no_viewer || self.non_interactive
    }

    /// Build the per-invocation Outbound Secret Shielding override from the
    /// `--secret-shield` / `--shield-secret` / `--shield-from` /
    /// `--shield-patterns` flags.
    ///
    /// Returns `None` when none of the flags were supplied (so the resolved
    /// config is left entirely to the user/project/org layers). When at least
    /// one flag is set, the returned config carries only the explicitly-provided
    /// values; merging it onto the base config via
    /// [`SecretShieldingConfig::merge`](ah_config_types::secret_shielding::SecretShieldingConfig::merge)
    /// overrides the scalar fields and appends the CLI-declared secret sources
    /// for one invocation.
    ///
    /// A `--shield-secret @FILE` argument reads the whole (trimmed) file
    /// contents at parse time; a plain `--shield-secret VALUE` adds the literal.
    pub fn secret_shielding_override(
        &self,
    ) -> anyhow::Result<Option<ah_config_types::secret_shielding::SecretShieldingConfig>> {
        use ah_config_types::secret_shielding::{SecretShieldingConfig, SecretSource};

        if self.secret_shield.is_none()
            && self.shield_secret.is_empty()
            && self.shield_from.is_empty()
            && self.shield_patterns.is_none()
        {
            return Ok(None);
        }

        let mut values = Vec::new();
        for entry in &self.shield_secret {
            if let Some(path) = entry.strip_prefix('@') {
                let contents = std::fs::read_to_string(path).map_err(|e| {
                    anyhow::anyhow!("failed to read --shield-secret file '{path}': {e}")
                })?;
                let trimmed = contents.trim();
                if !trimmed.is_empty() {
                    values.push(trimmed.to_string());
                }
            } else if !entry.is_empty() {
                values.push(entry.clone());
            }
        }

        let mut secrets = Vec::new();
        if !values.is_empty() || !self.shield_from.is_empty() {
            secrets.push(SecretSource {
                from_files: self.shield_from.clone(),
                from_env: Vec::new(),
                values,
                min_length: None,
            });
        }

        Ok(Some(SecretShieldingConfig {
            mode: self.secret_shield,
            patterns: self.shield_patterns,
            secrets,
        }))
    }

    /// Convert these common flags into a full `AgentStartArgs` for the given agent type.
    ///
    /// Sandbox is enabled by default unless `--no-sandbox` is set.
    ///
    /// Returns `Err` if `--acp` is requested but the agent doesn't support it.
    /// Resolve a `--llm-api` value that is an *alias* (not a URL) into a concrete
    /// endpoint, using the user's `[[llm-provider]]` presets (by name) first and
    /// then the built-in aliases. A matched preset also fills `--model` and
    /// `--llm-api-key` when those weren't given explicitly.
    ///
    /// Call this from the launcher command handler (where user config is loaded)
    /// before [`Self::into_agent_start_args`]. Values containing `://` are left
    /// untouched (already a URL); an unknown alias is a hard error.
    pub fn resolve_llm_api_alias(
        &mut self,
        presets: &[ah_config_types::llm_provider::LlmProviderPreset],
    ) -> anyhow::Result<()> {
        let Some(value) = self.llm_api.clone() else {
            return Ok(());
        };
        if value.contains("://") {
            return Ok(()); // already a URL
        }
        // 1. User [[llm-provider]] preset by name (takes precedence).
        if let Some(preset) = presets.iter().find(|p| p.name.eq_ignore_ascii_case(&value)) {
            self.llm_api = Some(preset.base_url.clone());
            if self.model.is_none() {
                if let Some(model) = &preset.model {
                    self.model = Some(model.clone());
                }
            }
            if self.llm_api_key.is_none() {
                if let Some(key) = preset.resolve_api_key().map_err(|e| {
                    anyhow::anyhow!("resolving api key for [[llm-provider]] '{value}': {e}")
                })? {
                    self.llm_api_key = Some(key);
                }
            }
            return Ok(());
        }
        // 2. Built-in alias.
        if let Some(url) = builtin_llm_api_alias(&value) {
            self.llm_api = Some(url.to_string());
            return Ok(());
        }
        anyhow::bail!(
            "unknown --llm-api '{value}': expected a URL, a [[llm-provider]] preset name, or a built-in alias ({BUILTIN_LLM_API_ALIASES})"
        );
    }

    pub fn into_agent_start_args(self, agent: AgentSoftware) -> anyhow::Result<AgentStartArgs> {
        // 1. Resolve --cloud first: map to cloud variant of the agent
        let agent_after_cloud = if self.cloud {
            match agent {
                AgentSoftware::Codex => AgentSoftware::CloudCodex,
                AgentSoftware::Copilot => AgentSoftware::CloudCopilot,
                AgentSoftware::CursorCli => AgentSoftware::CloudCursor,
                // Jules is the cloud variant of Gemini
                AgentSoftware::Gemini => AgentSoftware::CloudJules,
                other => anyhow::bail!(
                    "--cloud is not supported for {}. Agents with cloud variants: Codex, Copilot, Cursor, Gemini (as Jules)",
                    other.display_name()
                ),
            }
        } else {
            agent
        };

        // 2. Then resolve --acp (which wraps in ACP mode)
        let (effective_agent, acp_agent_cmd) = if self.acp {
            if !agent_after_cloud.supports_acp() {
                anyhow::bail!(
                    "--acp is not supported for {}. Agents with ACP support: Codex, Claude, Opencode, Goose, Grok",
                    agent_after_cloud.display_name()
                );
            }
            (
                AgentSoftware::Acp,
                Some(agent_after_cloud.to_acp_command_string()),
            )
        } else {
            (agent_after_cloud, None)
        };

        // Collect MCP servers from convenience flags
        let mcp_servers = self.mcp.to_mcp_servers();

        // Sandbox is ON by default for launcher commands
        let sandbox_enabled = !self.no_sandbox;

        Ok(AgentStartArgs {
            agent: effective_agent,
            account: self.account,
            accounts_strategy: self.accounts_strategy,
            output_format: self.output_format,
            non_interactive: self.non_interactive,
            agent_ui_style: self.agent_ui_style,
            strict_output_spec: false,
            llm_api: self.llm_api,
            llm_api_key: self.llm_api_key,
            llm_api_proxy_url: self.llm_api_proxy_url,
            working_copy: self.working_copy,
            fs_snapshots: self.fs_snapshots,
            home_isolation: self.home_isolation,
            cwd: self.cwd,
            collect_output_files: self.collect_output_files,
            acp_agent_cmd,
            from_snapshot: self.from_snapshot,
            starting_point: self.starting_point,
            sandbox: sandbox_enabled,
            sandbox_type: self.sandbox_type,
            vm_orchestrator: self.vm_orchestrator,
            vm_guest_os: self.vm_guest_os,
            vm_name: self.vm_name,
            allow_network: self.allow_network,
            allow_containers: self.allow_containers,
            allow_vms: self.allow_vms,
            allow_kvm: self.allow_kvm,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: self.web,
            model: self.model,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            grok_model: self.grok_model,
            mount_rw: Vec::new(),
            overlay: Vec::new(),
            prompt: None, // Set by the caller (launcher macro or code.rs)
            agent_flags: None,
            mcp_config: self.mcp_config,
            // Inherit task manager socket and session ID from env vars.
            // When a launcher command (ah codex, ah acp client, etc.) is spawned
            // inside `ah agent record`, the recorder sets AH_TASK_MANAGER_SOCKET
            // and AH_SESSION_ID so the inner process can forward structured events.
            // AgentStartArgs normally reads these via clap `env = "..."` annotations,
            // but manual construction here bypasses clap, so we read them directly.
            task_manager_socket: std::env::var("AH_TASK_MANAGER_SOCKET")
                .ok()
                .map(std::path::PathBuf::from),
            session_id: std::env::var("AH_SESSION_ID").ok(),
            task_executor: self.task_executor,
            auto_answer: self.auto_answer,
            nodejs_interpreter: "auto".to_string(),
            with_desktop: self.desktop,
            allow_desktop_sharing: self.allow_desktop_sharing,
            use_desktop_skill: self.use_desktop_skill,
            with_extras: self.with_extras,
            without_extras: self.without_extras,
            role_with_extras: self.role_with_extras,
            role_without_extras: self.role_without_extras,
            ah_lib: ah_lib_loader::AhLib::default(),
            extra_mcp_servers: mcp_servers,
            no_record: self.no_record,
            no_monitoring: self.no_monitoring,
            no_viewer: self.no_viewer,
            allowed_sudo_commands: self.allowed_sudo_commands,
            allow_dynamic_sudo: self.allow_dynamic_sudo,
            sudo_run_as: self.sudo_run_as,
            no_sudo_daemon: self.no_sudo_daemon,
            allow_dynamic_domains: self.allow_dynamic_domains,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: create default `CommonAgentFlags` for testing.
    fn default_flags() -> CommonAgentFlags {
        CommonAgentFlags {
            model: None,
            grok_model: None,
            cloud: false,
            acp: false,
            no_sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_vms: None,
            allow_kvm: None,
            mcp_config: None,
            account: None,
            accounts_strategy: None,
            llm_api: None,
            llm_api_key: None,
            non_interactive: false,
            cwd: None,
            collect_output_files: Vec::new(),
            web: false,
            desktop: None,
            browser: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            llm_api_proxy_url: None,
            vm_orchestrator: "auto".to_string(),
            vm_guest_os: "auto".to_string(),
            vm_name: None,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            working_copy: ah_fs_snapshots::WorkingCopyMode::Isolated,
            fs_snapshots: FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            from_snapshot: None,
            starting_point: None,
            task_executor: TaskExecutorEngine::Native,
            auto_answer: None,
            with_extras: Vec::new(),
            without_extras: Vec::new(),
            role_with_extras: Vec::new(),
            role_without_extras: Vec::new(),
            no_record: false,
            no_monitoring: false,
            no_viewer: false,
            secret_shield: None,
            shield_secret: Vec::new(),
            shield_from: Vec::new(),
            shield_patterns: None,
            allowed_sudo_commands: None,
            allow_dynamic_sudo: false,
            sudo_run_as: None,
            no_sudo_daemon: false,
            allow_dynamic_domains: false,
            mcp: McpConvenienceFlags::default(),
        }
    }

    #[test]
    fn llm_api_url_is_passed_through_unchanged() {
        let mut f = default_flags();
        f.llm_api = Some("http://high-mem-server.local:18081/v1".to_string());
        f.resolve_llm_api_alias(&[]).unwrap();
        assert_eq!(
            f.llm_api.as_deref(),
            Some("http://high-mem-server.local:18081/v1")
        );
    }

    #[test]
    fn llm_api_builtin_alias_resolves() {
        let mut f = default_flags();
        f.llm_api = Some("ollama".to_string());
        f.resolve_llm_api_alias(&[]).unwrap();
        assert_eq!(f.llm_api.as_deref(), Some("http://localhost:11434/v1"));
    }

    #[test]
    fn llm_api_user_preset_wins_and_fills_model() {
        use ah_config_types::llm_provider::LlmProviderPreset;
        let presets = vec![
            LlmProviderPreset::new("local", "http://high-mem-server.local:18081/v1")
                .with_model("local-default"),
        ];
        let mut f = default_flags();
        f.llm_api = Some("local".to_string());
        f.resolve_llm_api_alias(&presets).unwrap();
        assert_eq!(
            f.llm_api.as_deref(),
            Some("http://high-mem-server.local:18081/v1")
        );
        assert_eq!(f.model.as_deref(), Some("local-default"));
    }

    #[test]
    fn llm_api_explicit_model_beats_preset_model() {
        use ah_config_types::llm_provider::LlmProviderPreset;
        let presets =
            vec![LlmProviderPreset::new("local", "http://x/v1").with_model("local-default")];
        let mut f = default_flags();
        f.llm_api = Some("local".to_string());
        f.model = Some("explicit-model".to_string());
        f.resolve_llm_api_alias(&presets).unwrap();
        assert_eq!(f.model.as_deref(), Some("explicit-model"));
    }

    #[test]
    fn llm_api_unknown_alias_errors() {
        let mut f = default_flags();
        f.llm_api = Some("definitely-not-a-provider".to_string());
        assert!(f.resolve_llm_api_alias(&[]).is_err());
    }

    // -----------------------------------------------------------------------
    // MCP convenience flag tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_flags_default_produces_no_servers() {
        let flags = McpConvenienceFlags::default();
        assert!(flags.to_mcp_servers().is_empty());
    }

    #[test]
    fn mcp_flags_github_produces_github_server() {
        let flags = McpConvenienceFlags {
            github: true,
            ..Default::default()
        };
        let servers = flags.to_mcp_servers();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "github");
        assert_eq!(servers[0].command.as_deref(), Some("npx"));
        assert_eq!(servers[0].transport_type, McpTransportType::Stdio);
        assert_eq!(
            servers[0].args.as_deref(),
            Some(
                &[
                    "-y".to_string(),
                    "@modelcontextprotocol/server-github".to_string()
                ][..]
            )
        );
    }

    #[test]
    fn mcp_flags_multiple_produces_multiple_servers() {
        let flags = McpConvenienceFlags {
            github: true,
            context7: true,
            slack: true,
            ..Default::default()
        };
        let servers = flags.to_mcp_servers();
        assert_eq!(servers.len(), 3);
        let names: Vec<&str> = servers.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"github"));
        assert!(names.contains(&"context7"));
        assert!(names.contains(&"slack"));
    }

    // -----------------------------------------------------------------------
    // ACP mode tests
    // -----------------------------------------------------------------------

    #[test]
    fn acp_mode_claude_produces_acp_agent() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags
            .into_agent_start_args(AgentSoftware::Claude)
            .expect("Claude should support ACP");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
        assert_eq!(args.acp_agent_cmd.as_deref(), Some("claude-code-acp"));
    }

    #[test]
    fn acp_mode_codex_produces_acp_agent() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags
            .into_agent_start_args(AgentSoftware::Codex)
            .expect("Codex should support ACP");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
        assert_eq!(args.acp_agent_cmd.as_deref(), Some("codex-acp"));
    }

    #[test]
    fn acp_mode_copilot_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        match flags.into_agent_start_args(AgentSoftware::Copilot) {
            Ok(_) => panic!("Expected an error for Copilot ACP mode"),
            Err(e) => {
                let err_msg = e.to_string();
                assert!(
                    err_msg.contains("--acp is not supported"),
                    "Expected ACP error message, got: {err_msg}",
                );
            }
        }
    }

    #[test]
    fn acp_mode_gemini_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        let result = flags.into_agent_start_args(AgentSoftware::Gemini);
        assert!(result.is_err(), "Expected an error for Gemini ACP mode");
    }

    #[test]
    fn acp_mode_opencode_produces_acp_agent() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags
            .into_agent_start_args(AgentSoftware::Opencode)
            .expect("Opencode supports ACP");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
        // Opencode ACP command is "opencode-local acp"
        let cmd = args.acp_agent_cmd.unwrap();
        assert!(
            cmd.contains("opencode"),
            "Expected opencode in ACP command, got: {cmd}"
        );
    }

    #[test]
    fn acp_mode_goose_produces_acp_agent() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags.into_agent_start_args(AgentSoftware::Goose).expect("Goose supports ACP");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
        let cmd = args.acp_agent_cmd.unwrap();
        assert!(
            cmd.contains("goose"),
            "Expected goose in ACP command, got: {cmd}"
        );
    }

    #[test]
    fn acp_mode_grok_produces_acp_agent() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags.into_agent_start_args(AgentSoftware::Grok).expect("Grok supports ACP");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
        assert_eq!(args.acp_agent_cmd.as_deref(), Some("grok agent stdio"));
    }

    #[test]
    fn grok_model_flag_overrides_generic_model() {
        let mut flags = default_flags();
        flags.model = Some("generic-model".to_string());
        flags.grok_model = Some("grok-composer-2.5-fast".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Grok).unwrap();
        assert_eq!(args.grok_model.as_deref(), Some("grok-composer-2.5-fast"));
    }

    #[test]
    fn acp_mode_amp_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        assert!(flags.into_agent_start_args(AgentSoftware::Amp).is_err());
    }

    #[test]
    fn acp_mode_cursor_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        assert!(flags.into_agent_start_args(AgentSoftware::CursorCli).is_err());
    }

    #[test]
    fn acp_mode_qwen_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        assert!(flags.into_agent_start_args(AgentSoftware::Qwen).is_err());
    }

    // -----------------------------------------------------------------------
    // Cloud mode tests
    // -----------------------------------------------------------------------

    #[test]
    fn cloud_flag_maps_codex_to_cloud_codex() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudCodex);
    }

    #[test]
    fn cloud_flag_maps_copilot_to_cloud_copilot() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::Copilot).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudCopilot);
    }

    #[test]
    fn cloud_flag_maps_cursor_to_cloud_cursor() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::CursorCli).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudCursor);
    }

    #[test]
    fn cloud_flag_maps_gemini_to_jules() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::Gemini).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudJules);
    }

    #[test]
    fn cloud_flag_errors_for_unsupported_agent() {
        let mut flags = default_flags();
        flags.cloud = true;
        assert!(flags.into_agent_start_args(AgentSoftware::Goose).is_err());
    }

    #[test]
    fn cloud_and_acp_flags_combined() {
        let mut flags = default_flags();
        flags.cloud = true;
        flags.acp = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        // Cloud + ACP: agent is Acp, acp_agent_cmd is the cloud adapter's ACP command
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
    }

    // -----------------------------------------------------------------------
    // Sandbox default tests
    // -----------------------------------------------------------------------

    #[test]
    fn sandbox_enabled_by_default() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(args.sandbox, "Sandbox should be enabled by default");
    }

    #[test]
    fn launcher_grok_sandbox_on_by_default() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Grok).unwrap();

        assert!(
            args.sandbox,
            "ah grok should inherit launcher semantics with sandbox enabled by default"
        );
        assert_eq!(
            args.sandbox_type, "local",
            "ah grok should default to the local sandbox profile"
        );
    }

    #[test]
    fn sandbox_disabled_with_no_sandbox_flag() {
        let mut flags = default_flags();
        flags.no_sandbox = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            !args.sandbox,
            "Sandbox should be disabled when --no-sandbox is set"
        );
    }

    // -----------------------------------------------------------------------
    // Flag passthrough tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_servers_passed_through_to_agent_start_args() {
        let mut flags = default_flags();
        flags.mcp.github = true;
        let args = flags.into_agent_start_args(AgentSoftware::Claude).unwrap();
        assert_eq!(args.extra_mcp_servers.len(), 1);
        assert_eq!(args.extra_mcp_servers[0].name, "github");
    }

    // -----------------------------------------------------------------------
    // Sandbox control flag propagation tests (M1)
    // -----------------------------------------------------------------------

    #[test]
    fn allow_network_flag_propagated() {
        let mut flags = default_flags();
        flags.allow_network = Some(true);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.allow_network,
            Some(true),
            "allow_network should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn allow_containers_flag_propagated() {
        let mut flags = default_flags();
        flags.allow_containers = Some(true);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.allow_containers,
            Some(true),
            "allow_containers should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn allow_vms_flag_propagated() {
        let mut flags = default_flags();
        flags.allow_vms = Some(false);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.allow_vms,
            Some(false),
            "allow_vms should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn allow_kvm_flag_propagated() {
        let mut flags = default_flags();
        flags.allow_kvm = Some(true);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.allow_kvm,
            Some(true),
            "allow_kvm should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn sandbox_type_propagated() {
        let mut flags = default_flags();
        flags.sandbox_type = "vm".to_string();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.sandbox_type, "vm",
            "sandbox_type should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn web_flag_sets_allow_web_search() {
        let mut flags = default_flags();
        flags.web = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.allow_web_search,
            "web flag should set allow_web_search to true in AgentStartArgs"
        );
    }

    // -----------------------------------------------------------------------
    // Session recording verification tests (M2)
    // -----------------------------------------------------------------------

    #[test]
    fn session_id_not_set_by_default() {
        // Temporarily remove env vars that into_agent_start_args now reads
        let saved = std::env::var("AH_SESSION_ID").ok();
        std::env::remove_var("AH_SESSION_ID");

        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.session_id.is_none(),
            "session_id should be None when env var is not set"
        );

        // Restore
        if let Some(val) = saved {
            std::env::set_var("AH_SESSION_ID", val);
        }
    }

    #[test]
    fn task_manager_socket_not_set_by_default() {
        // Temporarily remove env vars that into_agent_start_args now reads
        let saved = std::env::var("AH_TASK_MANAGER_SOCKET").ok();
        std::env::remove_var("AH_TASK_MANAGER_SOCKET");

        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.task_manager_socket.is_none(),
            "task_manager_socket should be None when env var is not set"
        );

        // Restore
        if let Some(val) = saved {
            std::env::set_var("AH_TASK_MANAGER_SOCKET", val);
        }
    }

    #[test]
    fn cwd_flag_propagated() {
        let mut flags = default_flags();
        flags.cwd = Some(PathBuf::from("/tmp/test"));
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.cwd,
            Some(PathBuf::from("/tmp/test")),
            "cwd should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn home_isolation_flag_propagated() {
        let mut flags = default_flags();
        flags.home_isolation = HomeIsolationMode::Host;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.home_isolation,
            HomeIsolationMode::Host,
            "home_isolation should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn no_monitoring_flag_propagated() {
        let mut flags = default_flags();
        flags.no_monitoring = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.no_monitoring,
            "no_monitoring should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn model_flag_propagated() {
        let mut flags = default_flags();
        flags.model = Some("gpt-4o".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.model.as_deref(),
            Some("gpt-4o"),
            "model should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn llm_api_flag_propagated() {
        let mut flags = default_flags();
        flags.llm_api = Some("http://localhost:8080".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.llm_api.as_deref(),
            Some("http://localhost:8080"),
            "llm_api should be propagated to AgentStartArgs"
        );
    }

    #[test]
    fn non_interactive_recording_is_headless() {
        let mut flags = default_flags();
        flags.non_interactive = true;

        assert!(
            flags.recording_headless(),
            "--non-interactive direct launchers must not require a terminal viewer"
        );
    }

    #[test]
    fn no_viewer_recording_is_headless() {
        let mut flags = default_flags();
        flags.no_viewer = true;

        assert!(
            flags.recording_headless(),
            "--no-viewer should keep recording headless"
        );
    }

    #[test]
    fn interactive_recording_keeps_viewer_by_default() {
        let flags = default_flags();

        assert!(
            !flags.recording_headless(),
            "interactive launcher recording should keep the viewer by default"
        );
    }

    // -----------------------------------------------------------------------
    // Desktop and browser automation tests
    // -----------------------------------------------------------------------

    #[test]
    fn desktop_flag_propagated() {
        let mut flags = default_flags();
        flags.desktop = Some("test-session".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.with_desktop.as_deref(),
            Some("test-session"),
            "desktop session name should propagate to with_desktop"
        );
    }

    #[test]
    fn desktop_flag_auto_default() {
        let mut flags = default_flags();
        flags.desktop = Some("auto".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(args.with_desktop.as_deref(), Some("auto"));
    }

    #[test]
    fn desktop_flag_none_when_not_set() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.with_desktop.is_none(),
            "desktop should be None when not set"
        );
    }

    #[test]
    fn browser_flag_stored_on_common_flags() {
        // --browser is stored on CommonAgentFlags but doesn't map to
        // AgentStartArgs yet (placeholder for future browser profile support).
        // This test verifies the field exists and accepts values.
        let mut flags = default_flags();
        flags.browser = Some("work".to_string());
        // The browser field is on CommonAgentFlags, not AgentStartArgs.
        // Verify it doesn't cause into_agent_start_args to fail.
        let _args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
    }

    #[test]
    fn prompt_not_set_by_common_flags() {
        // Prompt is set by the caller (launcher macro), not by CommonAgentFlags
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.prompt.is_none(),
            "CommonAgentFlags should not set prompt — callers set it after"
        );
    }

    // -----------------------------------------------------------------------
    // Outbound Secret Shielding flag tests (M0)
    // -----------------------------------------------------------------------

    /// Verifies that `--secret-shield`, the repeatable `--shield-secret` and
    /// `--shield-from`, and `--shield-patterns` parse on agent-launching commands
    /// and produce a per-invocation override that, when merged onto a base
    /// config, overrides scalars and appends the CLI-declared secret sources.
    #[test]
    fn test_cli_secret_shield_flags_parse() {
        use ah_config_types::secret_shielding::{
            SecretShieldMode, SecretShieldingConfig, SecretSource,
        };
        use clap::Parser;

        // Minimal clap wrapper so we can drive parsing from an argv vector.
        #[derive(Parser, Debug)]
        struct Wrapper {
            #[command(flatten)]
            common: CommonAgentFlags,
        }

        // No shielding flags => no override (config layers decide).
        let none = Wrapper::parse_from(["ah-codex"]);
        assert!(none.common.secret_shielding_override().unwrap().is_none());

        // A `@FILE` secret is read from disk at parse time.
        let dir = tempfile::tempdir().unwrap();
        let secret_file = dir.path().join("key.txt");
        std::fs::write(&secret_file, "  file-provided-secret-value\n").unwrap();

        let parsed = Wrapper::parse_from([
            "ah-codex",
            "--secret-shield",
            "strict",
            "--shield-secret",
            "inline-secret-1",
            "--shield-secret",
            &format!("@{}", secret_file.display()),
            "--shield-from",
            ".env",
            "--shield-from",
            "**/*.pem",
            "--shield-patterns",
            "off",
        ]);
        let common = &parsed.common;

        // Flags parsed into the struct.
        assert_eq!(common.secret_shield, Some(SecretShieldMode::Strict));
        assert_eq!(common.shield_patterns, Some(false));
        assert_eq!(
            common.shield_secret,
            vec![
                "inline-secret-1".to_string(),
                format!("@{}", secret_file.display())
            ]
        );
        assert_eq!(
            common.shield_from,
            vec![".env".to_string(), "**/*.pem".to_string()]
        );

        // The override reflects the parsed flags, resolving @FILE contents.
        let over = common.secret_shielding_override().unwrap().expect("override present");
        assert_eq!(over.mode, Some(SecretShieldMode::Strict));
        assert_eq!(over.patterns, Some(false));
        assert_eq!(over.secrets.len(), 1);
        assert_eq!(
            over.secrets[0].from_files,
            vec![".env".to_string(), "**/*.pem".to_string()]
        );
        assert_eq!(
            over.secrets[0].values,
            vec![
                "inline-secret-1".to_string(),
                "file-provided-secret-value".to_string()
            ]
        );

        // Overriding config for one invocation: merge onto a base config and
        // confirm the CLI override wins for scalars and appends its sources.
        let mut base = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: Some(true),
            secrets: vec![SecretSource {
                from_env: vec!["BASE_TOKEN".to_string()],
                ..Default::default()
            }],
        };
        base.merge(&over);
        assert_eq!(base.effective_mode(), SecretShieldMode::Strict); // overridden
        assert!(!base.effective_patterns()); // overridden
        assert_eq!(base.secrets.len(), 2); // base env source + CLI source appended
        assert_eq!(base.secrets[0].from_env, vec!["BASE_TOKEN".to_string()]);
        assert_eq!(
            base.secrets[1].from_files,
            vec![".env".to_string(), "**/*.pem".to_string()]
        );
    }
}
