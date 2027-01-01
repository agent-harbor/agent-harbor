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

/// Parse `--description <TEXT>`: the one rule a session description follows
/// everywhere it is stored or sent
/// (`ah_rest_api_contract::normalize_session_description`), so a launch is
/// refused before it starts rather than having its label dropped later.
fn parse_session_description(text: &str) -> Result<String, String> {
    ah_rest_api_contract::normalize_session_description(text)
        .map_err(|error| format!("invalid --description: {error}"))
}

/// Parse `--name <NAME>` by the session-name grammar of
/// `specs/Session-Handles.md` SH-AREQ2
/// ([`ah_domain_types::session_handle::SessionName::parse`]). The text is never
/// rewritten, so an invalid name refuses the launch before it starts, naming
/// the rule it broke.
fn parse_session_name(text: &str) -> Result<ah_domain_types::session_handle::SessionName, String> {
    ah_domain_types::session_handle::SessionName::parse(text)
        .map_err(|error| format!("invalid --name: {error}"))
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

    /// Ask the daemon to launch the session, supervised, and become its
    /// viewer (`supervision.launch`; Agent Session Supervision §3.2). Linux
    /// only until milestones M4m and M4w.
    #[arg(long)]
    pub supervised: bool,

    /// The session's completion criteria (`specs/Task-Completion-Criteria.md`):
    /// a JSON file, or TOML when it ends in `.toml`, holding the REST
    /// `completionCriteria` object. Only a supervised launch carries it (the
    /// daemon evaluates it); an unsupervised launch refuses it.
    #[arg(long = "completion-criteria", value_name = "FILE")]
    pub completion_criteria: Option<std::path::PathBuf>,

    /// Model to use specifically for Grok agent (overrides --model)
    #[arg(long = "grok-model")]
    pub grok_model: Option<String>,

    /// Model to use specifically for Muse Code agent (overrides --model)
    #[arg(long = "muse-model")]
    pub muse_model: Option<String>,

    /// Model to use specifically for ZCode (Z.ai) agent (overrides --model).
    /// ZCode has no model flag; Agent Harbor selects it in the provider file
    /// it writes for an `--llm-api` endpoint.
    #[arg(long = "zcode-model")]
    pub zcode_model: Option<String>,

    /// Model to use specifically for MiniMax Code agent, as `provider/model`
    /// or a bare MiniMax model id (overrides --model)
    #[arg(long = "minimax-code-model")]
    pub minimax_code_model: Option<String>,

    /// Launch the cloud-hosted variant of the agent (via browser automation).
    ///
    /// Supported by: Codex (cloud-codex), Copilot (cloud-copilot),
    /// Cursor (cloud-cursor).
    /// Errors for agents without cloud variants.
    #[arg(long)]
    pub cloud: bool,

    /// Launch the ACP (Agent Control Protocol) flavour of the agent.
    ///
    /// Only supported by agents with native ACP support: Codex, Claude,
    /// Opencode, Goose, Grok. Errors for agents without ACP support.
    #[arg(long)]
    pub acp: bool,

    /// The sandbox selection flags every launching command shares
    /// (`crate::sandbox_selection`): with no selection the launch runs under
    /// the built-in `local` profile; `--no-sandbox` runs the agent directly on
    /// the host with full access to the filesystem and network.
    #[command(flatten)]
    pub sandbox_selection: crate::sandbox_selection::SandboxSelectionArgs,

    /// The sandbox override flags every launching command shares (`--mode`,
    /// `--allow-network`, `--mount-rw`, `--blacklist`, `--pids-max`, …).
    #[command(flatten)]
    pub sandbox_overrides: crate::sandbox_selection::SandboxOverrideArgs,

    /// SDS7: grant this session a sensitive data source (repeatable), as
    /// `ah agent start --data-source` does: `browser-profile:<name>`,
    /// `llm-chat-history`, `directory:<name>`, … A source is usable only
    /// when the configuration also offers it to agents. A sandboxed launch
    /// granted a browser profile gets a session of the local daemon for its
    /// agent's `ah browser` (`specs/Browser-Automation/Browser-Command.md`
    /// § "From inside a sandbox").
    #[arg(long = "data-source", value_name = "SOURCE")]
    pub data_sources: Vec<String>,

    /// Path to MCP configuration file (JSON format)
    #[arg(long = "mcp-config", value_name = "PATH")]
    pub mcp_config: Option<PathBuf>,

    /// Credential account to use for authentication: its name, or the
    /// `<agent>:<name>` label `ah accounts list` prints (an account of the
    /// launched agent)
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// A preferred credential account, taken only if it can take this
    /// session when the launch binds: below its concurrency cap and not
    /// refused by the admission gate; otherwise the launch selects another
    /// account as without it. Unlike `--account` it is no override. Internal
    /// surface of the sub-session launch envelope: `ah review codebase` hands
    /// each reviewer the account it planned for it this way.
    #[arg(
        long = "account-hint",
        value_name = "NAME",
        conflicts_with = "account",
        hide = true
    )]
    pub account_hint: Option<String>,

    /// Strategy for selecting an account when multiple are available and
    /// `--account` is not given. Overrides `accounts.toml` for this
    /// invocation. One of: `default` | `round-robin` | `highest-limit` |
    /// `balanced` (the scored selection; `auto` is accepted as its alias,
    /// ASTR-AREQ1 of `specs/Remote-LLM-Proxy-Account-Selection.md`). See `specs/Credentials-Management.md` for the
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

    /// Non-interactive mode: agent executes a single turn and exits.
    ///
    /// **With no prompt this is an *empty start*** and not an error: the
    /// session is live, has an id, has run no turn, and waits for
    /// `ah session prompt <id>` — the shape a person gets by launching the
    /// agent bare in a checkout. See
    /// [`empty_start_refusal`] for the combinations that cannot wait, and
    /// `specs/CLI/direct-launchers.md` § "Starting empty".
    #[arg(long)]
    pub non_interactive: bool,

    /// Attach to an existing branch created by `ah branch create`, instead of
    /// provisioning a workspace of this launch's own.
    ///
    /// Takes the branch id (`branch-…`) or the `--name` it was created with,
    /// and resolves it through the same resolution `ah branch exec`,
    /// `ah branch enter` and bare `ah branch` use, so the four cannot disagree
    /// about which branches are enterable. The launch then runs **in** that
    /// branch with the branch context exported (`AH_BRANCH_ID`,
    /// `AH_BRANCH_PATH`, …), which is how every layer below — the sandbox, the
    /// snapshot hooks, the workspace preparation — already recognises "we are
    /// inside a branch, do not build a second workspace".
    #[arg(long = "branch", value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Run this session on the named executor instead of on this machine.
    ///
    /// Takes an executor id as `ah executor list` reports it. The target is
    /// resolved and its capabilities matched against what this launch is about
    /// to ask for **before** anything is provisioned, so an executor that
    /// cannot serve the requested `--working-copy` is refused up front, naming
    /// the unmet requirement, rather than half-way through building a
    /// workspace.
    ///
    /// Carried to the server as the `agentHarbor.executorId` placement label,
    /// which is the key hosted placement already reads
    /// (`handlers::tasks::requested_hosted_executor_id`), so the target is
    /// honoured by the mechanism that was already there rather than by a
    /// second one.
    #[arg(long = "executor", value_name = "ID")]
    pub executor: Option<String>,

    /// Run this session on an executor that advertises this feature, e.g.
    /// `os.linux` or `gpu.cuda@>=12`. Repeatable; every one must be met.
    ///
    /// The name is an executor-feature catalog name
    /// (`specs/Executor-Enrollment.md` §6.8), optionally followed by `@` and a
    /// semver requirement on the advertised feature version. Sent as the
    /// task's `requires`, which the server matches against the features its
    /// connected executors advertised at enrollment: the session lands on a
    /// matching executor, or the launch is refused naming what is unmet and
    /// which executors are connected (`specs/Self-Hosted-Fleet.md` §3.4).
    /// Needs a server (`--api-base-url`); combined with `--executor`, the
    /// named executor must meet them.
    #[arg(long = "requires", value_name = "FEATURE[@VERSION_REQ]")]
    pub requires: Vec<String>,

    /// Start the session on this server instead of on this machine: a
    /// `[servers.<name>]` catalog name or an http(s) URL, resolved as
    /// `ah login --server` resolves it and authenticated with the session
    /// `ah login` stored for it (renewed when expired) or the catalog entry's
    /// API key (`specs/Self-Hosted-Fleet.md` §3.5) — exactly as
    /// `ah agent start --server`. With `--executor` or `--requires` the
    /// server places the session on one of its enrolled executors (§3.4).
    /// The launch is then a thin REST client of the server: nothing is
    /// recorded, detached or provisioned here. `--api-base-url` wins when
    /// both are given.
    #[arg(long = "server", value_name = "NAME|URL")]
    pub server: Option<String>,

    /// Select this role's system prompt from the registry
    /// (`ah-lib/roles/<role>/`, overridable under `[prompts.roles.<role>]`).
    ///
    /// An unknown role is refused, naming every role this host knows; a role
    /// that resolved to nothing would be indistinguishable from a working one
    /// until its output was wrong. See [`ah_prompt_assembly::role`].
    #[arg(long = "role", value_name = "NAME")]
    pub role: Option<String>,

    /// A label on the task a server launch creates, `k=v`; repeatable. The
    /// Manager marks a worker it starts for a conversation with
    /// `--label ah.conversation=<id>` (`FM-AREQ52`). It needs a server
    /// (`--server`, `--api-base-url` / `AH_API_BASE_URL`): a launch on this
    /// machine records no labels, so it is refused rather than dropped.
    #[arg(long = "label", value_name = "k=v")]
    pub labels: Vec<String>,

    /// The Manager's proxy-fed baseline feed stage for this launch
    /// (`specs/Manager-Agent.md` FM-AREQ36), as the JSON of a
    /// `ManagerFeedSpec`. Internal surface of the REST server's task
    /// executor, which renders it from the task's `managerFeed` setting.
    #[arg(
        long = "manager-feed",
        value_name = "JSON",
        hide = true,
        value_parser = ah_domain_types::manager_feed::ManagerFeedSpec::from_json
    )]
    pub manager_feed: Option<ah_domain_types::manager_feed::ManagerFeedSpec>,

    /// A prompt snapshot the launching server already assembled for this
    /// session, delivered verbatim (`specs/Enabled-Practices.md` § "Prompt
    /// assembly"). Internal surface of the REST server's task executor.
    #[arg(long = "prompt-snapshot", value_name = "PATH", hide = true)]
    pub prompt_snapshot: Option<PathBuf>,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Relative output files to collect from a VM/devcontainer session after
    /// the agent exits. Internal coordinator surface used by `ah review`.
    #[arg(long = "collect-output-file", value_name = "REL_PATH", hide = true)]
    pub collect_output_files: Vec<PathBuf>,

    /// The seeded native session a resumed launch continues: the session file
    /// the session forker wrote into the fork's workspace. The launcher
    /// carries it into the home and working directory it runs the agent with
    /// before the agent starts, where the agent's resume arguments (after
    /// `--`) find it. Internal surface of the REST server's resumed launches
    /// (a dormant session's relaunch, a session branch's child).
    #[arg(long = "resume-session-file", value_name = "PATH", hide = true)]
    pub resume_session_file: Option<PathBuf>,

    /// The working directory of the execution a relaunch continues: the
    /// workspace the session's lost process ran in. The launcher resumes that
    /// execution's own transcript, kept in the agent's home under this
    /// directory's project key, when it holds more of the conversation than
    /// the seeded session (`ah_agents::resumed_session::recover_lost_claude_session`).
    /// Internal surface of the REST server's dormant-session relaunch.
    #[arg(long = "resume-recover-cwd", value_name = "PATH", hide = true)]
    pub resume_recover_cwd: Option<PathBuf>,

    /// Enable web search capabilities
    #[arg(long)]
    pub web: bool,

    /// Run the agent CLI with exactly these tools (a JSON array in the CLI's
    /// own vocabulary); its permission prompts are then not bypassed. See
    /// `ah agent start --allowed-tools`. Hidden: it is the REST server's
    /// launch surface for a task's `allowedTools`.
    #[arg(
        long = "allowed-tools",
        value_name = "JSON",
        value_parser = crate::agent::start::parse_allowed_tools,
        hide = true
    )]
    pub allowed_tools: Option<crate::agent::start::AllowedToolsArg>,

    /// Mount the workspace read-only in the sandbox (`ah agent start
    /// --read-only-workspace`). Hidden: the REST server's launch surface for
    /// a task's `sandbox.read-only-workspace`.
    #[arg(long = "read-only-workspace", hide = true)]
    pub read_only_workspace: bool,

    /// Paths bound read-only in the sandbox (`ah agent start --mount-ro`).
    /// Hidden: the REST server's launch surface for a task's
    /// `sandbox.ro-paths`.
    #[arg(long = "mount-ro", value_name = "PATH", hide = true)]
    pub mount_ro: Vec<std::path::PathBuf>,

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

    /// Wait out a rate/usage limit (5-hour session or weekly) on the session's
    /// account when its reset is at most this far away, instead of switching
    /// accounts: integer minutes or a duration (`15m`, `1h30m`, `90s`); `0`
    /// always switches when a permitted alternate exists. Overrides
    /// `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO` and
    /// `[credentials.switching] wait-out-session-limit-up-to` (default 15m).
    #[arg(long, value_name = "DURATION")]
    pub wait_out_session_limit_up_to: Option<String>,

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

    /// Where the agent works: the current folder or a working copy of its own.
    ///
    /// Defaults to `in-place` for direct agent launchers (`ah <agent>`, `ah code`,
    /// `ah session new`) so prepending `ah` to an existing command runs directly in
    /// the current working copy with minimal impact. Pass `--working-copy auto`
    /// (or `cow-overlay` / `worktree`) to provision an isolated working copy.
    /// Accepted values: `in-place|auto|cow-overlay|worktree`; `auto` and
    /// `isolated` name the same mode (a CoW overlay, else a worktree, never in
    /// place).
    #[arg(long, value_enum, default_value = "in-place")]
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,

    /// Filesystem snapshot provider.
    ///
    /// Defaults to `auto`, which per
    /// `specs/FS-Snapshots/FS-Snapshots-Overview.md` §"Provider
    /// Selection (Auto)" evaluates providers in the order ZFS → Btrfs →
    /// AgentHarborFS → Git and picks the highest-scoring one to prepare an
    /// isolated working copy. When a CoW overlay is requested but only Git
    /// qualifies, the orchestrator falls back to a worktree and emits a
    /// diagnostic. Continuous snapshots (one after every file-changing tool
    /// call) are off unless this names a provider (or the `fs-snapshots`
    /// configuration key does); `auto` does not turn them on. `disable` takes
    /// no snapshots at all; with `--working-copy in-place` no workspace is
    /// prepared either.
    /// Accepted values: `auto|zfs|btrfs|agentharborfs|git|disable`.
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Whose HOME the agent runs with: an Agent Harbor managed one
    /// (`isolated`, the default) or the caller's own (`host`).
    ///
    /// With `host` the agent keeps its own configuration and login. A stored
    /// account (`--account`, or one the selection policy chooses without
    /// prompting) is projected without writing the caller's HOME, and needs
    /// `--no-sandbox`. `ah <agent> --no-sandbox --working-copy in-place
    /// --fs-snapshots disable --home-isolation host` runs the agent as if it
    /// were run directly, still recorded and monitored. See
    /// `specs/CLI/direct-launchers.md` § "Host-home launches".
    #[arg(long = "home-isolation", value_enum, default_value = "isolated")]
    pub home_isolation: HomeIsolationMode,

    /// Print the launch report of the `[agent-config]` section (Shared Agent
    /// Configuration) before the agent starts, then launch as usual. See
    /// `specs/CLI/agent-config.md`.
    #[arg(long = "show-agent-config")]
    pub show_agent_config: bool,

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
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`),
    /// plus `safety-prompts`, which `all` does not cover and so must be named.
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

    /// When the Manager evaluates this session's waiting items: `elapsed`,
    /// `cache-deadline` or `earliest`, as for `ah task`. Recorded with the
    /// session's Manager block, so it applies only when `--auto-answer` (or
    /// `AH_AUTO_ANSWER`, `[manager] auto-answer`) grants something.
    /// Precedence-participating (no clap default): `--auto-answer-timing` >
    /// `AH_AUTO_ANSWER_TIMING` > `[manager] auto-answer-timing`; `elapsed` when
    /// none is set. See `specs/Inbox-Prioritization.md`.
    #[arg(long = "auto-answer-timing", value_enum, value_name = "MODE")]
    pub auto_answer_timing: Option<ah_domain_types::AutoAnswerTiming>,

    /// Priority of the session this launch creates: urgent, high, normal or
    /// low. Precedence-participating like `--auto-answer` (no clap default):
    /// `--priority` > `AH_PRIORITY` > `[inbox] default-priority`; `normal` when
    /// none is set. See `specs/Inbox-Prioritization.md`.
    #[arg(long = "priority", value_enum, value_name = "LEVEL")]
    pub priority: Option<ah_domain_types::SessionPriority>,

    /// One-line description of the session, shown by `ah session list` and
    /// `ah session show` — here and on every server this machine's daemon
    /// registers the session with, where it identifies the session in place
    /// of its working directory, which they never learn. At most 200
    /// characters, no line breaks or control characters. Without it the
    /// session has no description: none is derived from the working
    /// directory or the prompt.
    #[arg(long = "description", value_name = "TEXT", value_parser = parse_session_description)]
    pub description: Option<String>,

    /// The session's name, the slug its handle is made of (`<host>:<name>`,
    /// quoted in short as `@<name>`): unique among the live sessions of its
    /// scope, and independent of `--description`. 1 to 64 characters,
    /// starting with `[a-z0-9]` and continuing with `[a-z0-9._-]`, with at
    /// most one `@` that is neither first nor last; it is never rewritten. A
    /// name another live session holds is refused, naming that session,
    /// unless `--replace` is given. Without it the session is given a
    /// generated name (`brisk-otter-42`).
    #[arg(long = "name", value_name = "NAME", value_parser = parse_session_name)]
    pub name: Option<ah_domain_types::session_handle::SessionName>,

    /// Take the `--name` over from the live session holding it. That session
    /// is not ended; it keeps the name in its record, marked superseded.
    #[arg(long = "replace", requires = "name")]
    pub replace: bool,

    /// Add an Extra to the effective set for this launch, as
    /// `name[@version][:key=value[,key=value…]]` (the optional inline suffix sets
    /// per-task EX13 option overrides). Repeatable. Resolved AFTER the config
    /// layers merge by the EX12 enablement resolver
    /// ([`crate::extensions_resolve::resolve_enablement`], LIVE at launch via
    /// [`crate::agent::extensions_launch::resolve_launch_enablement`]): the effective
    /// session-affecting set = merged `extensions.<name>.enabled` union + `--with` /
    /// `--without` + disabled/entitlement clamps, mirroring `--auto-answer`. See
    /// `specs/Extras.md`.
    ///
    /// A SaaS connector (`stripe-finance`) or department preset
    /// (`finance-suite`, `marketing-suite`, `legal-suite`) also enables its
    /// transitive `depends_on` Extensions, deduplicated and in a stable order;
    /// an unknown name is refused, listing the known Extensions
    /// (`specs/Department-SaaS-Connectors.md`).
    #[arg(long = "with", value_name = "EXTRA")]
    pub with_extras: Vec<String>,

    /// Remove an Extra (by name, version-agnostic) from the effective set for
    /// this launch. Repeatable. Removals always win. See `--with`.
    #[arg(long = "without", value_name = "EXTRA")]
    pub without_extras: Vec<String>,

    /// **EX14** — attach a session-affecting Extra to a specific ROLE (a
    /// session-loop sub-agent or a review role) for this launch. Format
    /// `ROLE:EXTRA[:key=value]`; repeatable. Only `affects_sessions = true`
    /// Extras are eligible per-role. See `specs/Extras.md` §"Per-Role &
    /// Sub-Agent Extras".
    #[arg(long = "role-with", value_name = "ROLE:EXTRA")]
    pub role_with_extras: Vec<String>,

    /// **EX14** — remove a named Extra from a ROLE's set for this launch. Format
    /// `ROLE:EXTRA`; repeatable. See `--role-with`.
    #[arg(long = "role-without", value_name = "ROLE:EXTRA")]
    pub role_without_extras: Vec<String>,

    /// Disable AHR session recording (recording is ON by default).
    ///
    /// The agent then runs without the recorder: no recording, no session
    /// viewer, and no watch for a login prompt or a silent one-shot agent.
    #[arg(long)]
    pub no_record: bool,

    /// Disable Agent Harbor monitoring features while preserving basic launch/recording.
    ///
    /// Turns off live anti-halting supervision, request capture (and the token
    /// usage derived from it) and command-trace snapshots.
    #[arg(long = "no-monitoring")]
    pub no_monitoring: bool,

    /// Disable the session viewer overlay (viewer is ON by default).
    ///
    /// The session is still recorded, headless, and the agent's TUI draws on
    /// the terminal directly. The viewer is also left out with
    /// `--non-interactive`, in a detached run and without a terminal. In the
    /// viewer every key it does not keep goes to the agent, Esc included; F10
    /// closes the session (stops the agent), and under the Agent Harbor tmux
    /// layout F1 switches to the dashboard without stopping it.
    #[arg(long)]
    pub no_viewer: bool,

    /// Outbound Secret Shielding mode for this invocation, overriding config.
    ///
    /// Secret shielding is a help against accidental disclosure. It doesn't cover
    /// every launch or every request, so don't rely on it to keep a secret from a
    /// model provider.
    ///
    /// One of `off | on`. `strict` is not available: a launch that asks for it
    /// is refused, and so is one that would run without the shielding it asks
    /// for. See `specs/Outbound-Secret-Shielding.md`.
    #[arg(long = "secret-shield", value_name = "off|on")]
    pub secret_shield: Option<ah_config_types::secret_shielding::SecretShieldMode>,

    /// Add a known secret value (or read it from `@FILE`) to shield for this
    /// invocation. Repeatable.
    ///
    /// Secret shielding is a help against accidental disclosure. It doesn't cover
    /// every launch or every request, so don't rely on it to keep a secret from a
    /// model provider.
    #[arg(long = "shield-secret", value_name = "VALUE|@FILE")]
    pub shield_secret: Vec<String>,

    /// Add secret-bearing files (e.g. `.env`, `*.pem`) whose values should be
    /// shielded for this invocation. Repeatable.
    ///
    /// Secret shielding is a help against accidental disclosure. It doesn't cover
    /// every launch or every request, so don't rely on it to keep a secret from a
    /// model provider.
    #[arg(long = "shield-from", value_name = "PATH|GLOB")]
    pub shield_from: Vec<String>,

    /// Toggle the detect-secrets-style backstop for undeclared secrets for this
    /// invocation (`on` | `off`).
    ///
    /// Secret shielding is a help against accidental disclosure. It doesn't cover
    /// every launch or every request, so don't rely on it to keep a secret from a
    /// model provider.
    #[arg(long = "shield-patterns", value_name = "on|off", value_parser = parse_on_off)]
    pub shield_patterns: Option<bool>,

    /// Comma-separated allowlist of privileged commands that may run with `sudo`
    /// without prompting (still audited). Supplying this ARMS the sudo broker.
    /// See `specs/Sandboxing/Sudo-Broker.md`.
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
    /// (monotonic policy floor). See specs/Sandboxing/Egress-Broker.md.
    #[arg(long = "allow-dynamic-domains")]
    pub allow_dynamic_domains: bool,

    /// MCP convenience flags (--puppeteer, --github, --context7, etc.)
    #[command(flatten)]
    pub mcp: McpConvenienceFlags,

    // Native agent sandbox/permission-bypass flags accepted directly on
    // `ah <agent>` so prepending `ah` to an existing command (e.g.
    // `ah claude --dangerously-skip-permissions ...`) works without `--` and
    // automatically disables Agent Harbor's sandbox (`--no-sandbox`).
    #[command(flatten)]
    pub native_bypass: NativeSandboxBypassFlags,

    /// The spec the launcher resolved for this invocation before anything else
    /// (`AgentLaunch::run`); [`Self::into_agent_start_args`] hands it to the
    /// launch, which then does not resolve again.
    #[arg(skip)]
    pub resolved_sandbox: Option<crate::sandbox_selection::ResolvedSandbox>,
}

// Note: Intentionally uses `//` rather than `///` on the struct so Clap does
// not inherit this docstring as `long_about` on commands that flatten
// `CommonAgentFlags`.
#[derive(Args, Debug, Clone, Default)]
pub struct NativeSandboxBypassFlags {
    #[arg(long = "dangerously-skip-permissions", hide = true)]
    pub dangerously_skip_permissions: bool,

    #[arg(long = "dangerously-bypass-approvals-and-sandbox", hide = true)]
    pub dangerously_bypass_approvals_and_sandbox: bool,

    #[arg(long = "dangerously-allow-all", hide = true)]
    pub dangerously_allow_all: bool,

    #[arg(long = "allow-all-tools", hide = true)]
    pub allow_all_tools: bool,

    #[arg(long = "allow-all-paths", hide = true)]
    pub allow_all_paths: bool,

    #[arg(long = "allow-all", hide = true)]
    pub allow_all: bool,

    #[arg(long = "always-approve", hide = true)]
    pub always_approve: bool,

    #[arg(long = "yolo", hide = true)]
    pub yolo: bool,
}

impl NativeSandboxBypassFlags {
    #[must_use]
    pub const fn any(&self) -> bool {
        self.dangerously_skip_permissions
            || self.dangerously_bypass_approvals_and_sandbox
            || self.dangerously_allow_all
            || self.allow_all_tools
            || self.allow_all_paths
            || self.allow_all
            || self.always_approve
            || self.yolo
    }
}

/// Whether this process has a terminal the session viewer could draw on.
///
/// Never in a detached child: it is spawned under `setsid` with null stdio
/// (`crate::detach`), so it has no controlling terminal by construction.
/// Otherwise a terminal on stdin, or failing that an openable `/dev/tty` —
/// the one the viewer falls back to — which also covers a foreground launch
/// from cron or a service.
pub(crate) fn viewer_terminal_available() -> bool {
    if crate::detach::this_process_is_a_detached_child() {
        return false;
    }
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return true;
    }
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").is_ok()
    }
    #[cfg(not(unix))]
    {
        std::io::IsTerminal::is_terminal(&std::io::stdout())
    }
}

impl CommonAgentFlags {
    /// The name this launch asks for (`--name`, with `--replace`), as the
    /// session row records it; `None` when the session is to be given a
    /// generated one (`specs/Session-Handles.md` SH-AREQ3).
    #[must_use]
    pub fn requested_name(&self) -> Option<crate::run_sessions::RequestedName> {
        self.name.clone().map(|name| crate::run_sessions::RequestedName {
            name,
            replace: self.replace,
        })
    }

    /// Whether direct-launcher recording should avoid the interactive viewer.
    ///
    /// `has_terminal` is whether this process has a terminal the viewer could
    /// draw on (see [`viewer_terminal_available`]). Without one the viewer is
    /// not a presentation choice but a crash — `setup_terminal` fails with
    /// `ENXIO` — so the launch falls back to the headless recorder: the
    /// recording is the work, the viewer only shows it.
    pub(crate) fn recording_headless(&self, has_terminal: bool) -> bool {
        self.no_viewer || self.non_interactive || !has_terminal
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

    /// How a launch with these flags would reach its agent, for
    /// [`passthrough_args_refusal`]. Read after any empty-start ACP selection,
    /// since that changes the answer.
    #[must_use]
    pub fn passthrough_route(&self) -> PassthroughRoute {
        PassthroughRoute {
            acp: self.acp,
            cloud: self.cloud,
            remote: self.server_target().is_some(),
        }
    }

    /// The server this launch creates its session on, if any: the Direct API
    /// base URL (`--api-base-url` / `AH_API_BASE_URL`, which wins, as for
    /// `ah agent start`), else `--server` (Self-Hosted-Fleet M14). `None`:
    /// the session runs on this machine. The recorded launch of a session
    /// does not read the ambient base URL ([`launch_server_target`]).
    #[must_use]
    pub fn server_target(&self) -> Option<String> {
        launch_server_target(self.no_record, self.server.as_deref())
    }

    /// The REST target of this launch's server-side reads (the executor
    /// gate's inventory): `--server` when given, else the ambient one.
    #[must_use]
    pub fn rest_target(&self) -> crate::rest_cli::RestTargetArgs {
        crate::rest_cli::RestTargetArgs {
            server: self.server.clone().filter(|server| !server.trim().is_empty()),
            ..crate::rest_cli::RestTargetArgs::default()
        }
    }

    /// Whether the caller disabled the third-party agent's native sandbox /
    /// permission prompts on the `ah <agent>` command line (either as a
    /// top-level flag like `ah claude --dangerously-skip-permissions` or after
    /// `--` in `extra_args`). When true, Agent Harbor disables its own sandbox
    /// (`--no-sandbox`) for this invocation as well.
    #[must_use]
    pub fn disables_native_sandbox(&self, agent: AgentSoftware, extra_args: &[String]) -> bool {
        self.native_bypass.any()
            || ah_agents::passthrough_args::disables_native_sandbox(agent, extra_args)
    }

    /// Whether this launch runs its agent in a sandbox: on unless
    /// `--no-sandbox` or a native bypass flag turns it off, as
    /// `AgentLaunch::run` and [`Self::into_agent_start_args`] decide it.
    #[must_use]
    pub fn launches_sandboxed(&self, agent: AgentSoftware, extra_args: &[String]) -> bool {
        self.requested_sandbox_profile(agent, extra_args).is_some()
    }

    /// The profile this invocation's flags select, as the command line spells
    /// it: `None` for `--no-sandbox` (or `disabled`) and when a native
    /// sandbox-bypass flag turns Agent Harbor's sandbox off, the named profile
    /// otherwise, and `local` (the default profile) when nothing is named. The
    /// configuration's `sandbox.profile` is not consulted: this is what the
    /// command line asked for, not the resolved spec.
    #[must_use]
    pub fn requested_sandbox_profile(
        &self,
        agent: AgentSoftware,
        extra_args: &[String],
    ) -> Option<String> {
        let selection = &self.sandbox_selection;
        let named = selection
            .sandbox_profile
            .clone()
            .or_else(|| selection.sandbox.clone().filter(|name| !name.is_empty()))
            .or_else(|| selection.sandbox_type.clone());
        if selection.no_sandbox
            || named.as_deref().is_some_and(|name| {
                matches!(name, crate::sandbox_selection::DISABLED_PROFILE | "none")
            })
            || self.disables_native_sandbox(agent, extra_args)
        {
            return None;
        }
        Some(
            named.unwrap_or_else(|| ah_config_types::sandbox_profiles::DEFAULT_PROFILE.to_string()),
        )
    }

    /// The selection a native sandbox-bypass flag implies (`--no-sandbox`),
    /// as an extra selection for the resolver: an explicit selection of
    /// another profile beside it is refused rather than silently overridden.
    #[must_use]
    pub fn implied_sandbox_selections(
        &self,
        agent: AgentSoftware,
        extra_args: &[String],
    ) -> Vec<crate::sandbox_selection::ExtraSelection> {
        if !self.disables_native_sandbox(agent, extra_args) {
            return Vec::new();
        }
        vec![crate::sandbox_selection::ExtraSelection {
            profile: crate::sandbox_selection::DISABLED_PROFILE.to_string(),
            flag: "a native sandbox-bypass flag".to_string(),
            replacement: None,
        }]
    }

    pub fn into_agent_start_args(self, agent: AgentSoftware) -> anyhow::Result<AgentStartArgs> {
        // `AgentStartArgs` has none of the shield's flags.
        crate::shield_refusal::check_unrecorded_launch(&self)?;
        let secret_shield_off = Some(
            self.secret_shield == Some(ah_config_types::secret_shielding::SecretShieldMode::Off),
        );
        // 1. Resolve --cloud first: map to cloud variant of the agent
        let agent_after_cloud = if self.cloud {
            match agent {
                AgentSoftware::Codex => AgentSoftware::CloudCodex,
                AgentSoftware::Copilot => AgentSoftware::CloudCopilot,
                AgentSoftware::CursorCli => AgentSoftware::CloudCursor,
                other => anyhow::bail!(
                    "--cloud is not supported for {}. Agents with cloud variants: Codex, Copilot, Cursor",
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
                    "--acp is not supported for {}. Agents with ACP support: Codex, Claude, Opencode, Goose, Grok, MiniMax Code",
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

        // The sandbox: the spec the launcher resolved, or, for a caller that
        // built these flags itself, the selection the launch resolves. A
        // native sandbox-bypass flag (e.g. --dangerously-skip-permissions)
        // implies --no-sandbox.
        let resolved_sandbox = self.resolved_sandbox;
        let mut sandbox_selection = self.sandbox_selection;
        if resolved_sandbox.is_none()
            && self.native_bypass.any()
            && !sandbox_selection.has_selection()
        {
            sandbox_selection.no_sandbox = true;
        }

        // Direct launchers default to in-place working copy for minimal impact,
        // except when restoring from a snapshot / starting point (which requires
        // an isolated workspace to materialize into).
        let working_copy = if self.working_copy == ah_fs_snapshots::WorkingCopyMode::InPlace
            && (self.from_snapshot.is_some() || self.starting_point.is_some())
        {
            ah_fs_snapshots::WorkingCopyMode::Isolated
        } else {
            self.working_copy
        };

        let mut args = AgentStartArgs {
            print_launch_secret_needs: false,
            show_agent_config: self.show_agent_config,
            session_state_dir: None,
            agent: effective_agent,
            account: self.account,
            account_hint: self.account_hint,
            accounts_strategy: self.accounts_strategy,
            output_format: self.output_format,
            non_interactive: self.non_interactive,
            branch: self.branch,
            executor: self.executor,
            requires: self.requires,
            server: self.server,
            attach: false,
            attach_split: None,
            role: self.role,
            labels: self.labels,
            prompt_snapshot: self.prompt_snapshot,
            resolved_prompt: Default::default(),
            agent_ui_style: self.agent_ui_style,
            strict_output_spec: false,
            llm_api: self.llm_api,
            llm_api_key: self.llm_api_key,
            llm_api_proxy_url: self.llm_api_proxy_url,
            wait_out_session_limit_up_to: self.wait_out_session_limit_up_to,
            working_copy,
            fs_snapshots: self.fs_snapshots,
            continuous_snapshots: None,
            home_isolation: self.home_isolation,
            cwd: self.cwd,
            collect_output_files: self.collect_output_files,
            resume_session_file: self.resume_session_file,
            resume_recover_cwd: self.resume_recover_cwd,
            seed_dir: None,
            secret_shield_off,
            acp_agent_cmd,
            from_snapshot: self.from_snapshot,
            starting_point: self.starting_point,
            sandbox_selection,
            sandbox_overrides: self.sandbox_overrides,
            resolved_sandbox: None,
            sandbox_settings: Default::default(),
            sandbox_config: None,
            vm_orchestrator: self.vm_orchestrator,
            vm_guest_os: self.vm_guest_os,
            aws_doctor: Default::default(),
            vm_name: self.vm_name,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: self.web,
            allowed_tools: self.allowed_tools,
            model: self.model,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            grok_model: self.grok_model,
            muse_model: self.muse_model,
            zcode_model: self.zcode_model,
            minimax_code_model: self.minimax_code_model,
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
            auto_answer_timing: self.auto_answer_timing,
            priority: self.priority,
            nodejs_interpreter: "auto".to_string(),
            with_desktop: self.desktop,
            allow_desktop_sharing: self.allow_desktop_sharing,
            use_desktop_skill: self.use_desktop_skill,
            with_extras: self.with_extras,
            without_extras: self.without_extras,
            role_with_extras: self.role_with_extras,
            role_without_extras: self.role_without_extras,
            data_sources: self.data_sources,
            data_sources_write: Vec::new(),
            directory_exposure: Default::default(),
            ah_lib: ah_lib_loader::AhLib::default(),
            extra_mcp_servers: mcp_servers,
            monitor_bootstrap: None,
            manager_feed: self.manager_feed,
            acp_stdio: false,
            prefix_normalization: None,
            // The launcher names the agent: it is the agent that runs.
            launch_affinity: crate::agent::start::LaunchAffinityState {
                agent_pinned: true,
                ..Default::default()
            },
            proxy_note: None,
            agent_config_probed_version: Default::default(),
            agent_config_session_dir: Default::default(),
            #[cfg(target_os = "linux")]
            granted_paths: Default::default(),
            agent_config_experiment_flag: Default::default(),
            launch_prompt_recorder: None,
            notification_section_follow_up: None,
            adopted_session_row: None,
            launch_stop_signals: None,
            remote_llm_proxy: None,
            description: self.description,
            // The launcher sets these from its own arguments after `--`.
            passthrough_args: Vec::new(),
            no_record: self.no_record,
            no_monitoring: self.no_monitoring,
            no_viewer: self.no_viewer,
            allowed_sudo_commands: self.allowed_sudo_commands,
            allow_dynamic_sudo: self.allow_dynamic_sudo,
            sudo_run_as: self.sudo_run_as,
            no_sudo_daemon: self.no_sudo_daemon,
            allow_dynamic_domains: self.allow_dynamic_domains,
            read_only_workspace: self.read_only_workspace,
            mount_ro: self.mount_ro,
        };
        if let Some(resolved) = resolved_sandbox {
            args.adopt_sandbox(resolved)?;
        }
        Ok(args)
    }
}

// ---------------------------------------------------------------------------
// The one detach decision, shared by every launching command
// ---------------------------------------------------------------------------

/// Environment layer for the detach decision
/// (`specs/Auto-Daemonization.md` § "Choosing foreground or detached").
pub const DETACH_ENV: &str = "AH_DETACH_AGENTS";

/// Configuration key for the default policy, in any scope.
pub const DETACH_CONFIG_KEY: &str = "agents.detach";

/// `--detach` / `--no-detach`, defined once and flattened into every launching
/// command's arguments.
///
/// `specs/Auto-Daemonization.md` § "Implementation gap" item 3 asks for "**one**
/// resolution helper plus its flags, *shared by every launching command so
/// their behaviour cannot drift apart*". These are those flags: one `clap`
/// struct, so a command cannot acquire a private spelling, a private default,
/// or a private conflict rule.
///
/// Two bare booleans rather than one `Option<bool>`-valued flag, because the
/// spec writes the pair and because a pair reads better where this is typed: a
/// supervising agent writes `--no-detach` when it wants to block. Neither
/// carries a clap `default_value` — per `specs/Configuration.md` ("CLI options
/// that participate in this precedence chain must not rely on Clap
/// `default_value`"), a clap-supplied default is indistinguishable from an
/// explicit override and would stomp on the file layers.
#[derive(Args, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DetachFlags {
    /// Start the work in a detached child, print its coordinates, and return
    /// immediately.
    ///
    /// The run's id is a session id, so `ah session show|report|timeline`
    /// resolve the printed coordinate with no translation. See
    /// `specs/Auto-Daemonization.md` § "Detached agent launches for agent
    /// callers".
    #[arg(long = "detach", conflicts_with = "no_detach")]
    pub detach: bool,

    /// The other half of `--detach`: hold the foreground even where the
    /// resolved policy would detach.
    #[arg(long = "no-detach")]
    pub no_detach: bool,
}

/// The configured default policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetachPolicy {
    /// Decide from the environment, by this command's [`DetachAuto`].
    #[default]
    Auto,
    /// Always detach.
    Always,
    /// Never detach.
    Never,
}

impl DetachPolicy {
    /// Parse a configuration or environment value.
    ///
    /// Accepts the three policy words from the spec's table and, for the
    /// environment layer whose documented meaning is "truthy detaches, falsy
    /// forces foreground", the ordinary booleans as well. An unrecognised value
    /// is `None`, and the caller treats that as "this layer said nothing" after
    /// complaining — refusing to run the work over a typo in a detach policy
    /// would be a worse trade than running it in the foreground.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "always" | "true" | "yes" | "1" | "y" | "on" => Some(Self::Always),
            "never" | "false" | "no" | "0" | "n" | "off" => Some(Self::Never),
            _ => None,
        }
    }
}

/// What `auto` means **for one command**.
///
/// `specs/Auto-Daemonization.md` § "Choosing foreground or detached" defines
/// `auto` with three clauses — `IN_AGENT_SHELL`, then "stdout is not a
/// terminal", then foreground. That definition is written for a command whose
/// exit code reports *that the session was started*. It is wrong for a command
/// whose exit code reports an outcome, and it is wrong again for a command that
/// Agent Harbor itself invokes inside an agent shell. So `auto` is a
/// **parameter** of the shared resolver and every command states its choice in
/// [`LAUNCHING_COMMANDS`], rather than one command's exit-code semantics
/// becoming everyone's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachAuto {
    /// `auto` keeps the foreground; detaching is an explicit request
    /// (`--detach`, `AH_DETACH_AGENTS`, `agents.detach = always`).
    ///
    /// For a command that **Agent Harbor itself invokes** inside an agent
    /// shell, `IN_AGENT_SHELL` does not distinguish "an agent caller wants a
    /// detached sub-session" from "Agent Harbor is launching this agent", so it
    /// cannot be the signal. See [`LAUNCHING_COMMANDS`].
    Explicit,
    /// `auto` detaches when `IN_AGENT_SHELL` is set, and not merely because
    /// stdout is a pipe.
    ///
    /// For a command whose exit code carries a verdict a scripted or CI caller
    /// reads: detaching on a pipe would silently turn that code into "the work
    /// was started".
    AgentShell,
    /// The spec's full `auto`: `IN_AGENT_SHELL`, or stdout not being a
    /// terminal.
    ///
    /// Available for a command whose exit code carries no verdict, which "may
    /// detach more eagerly". No command in [`LAUNCHING_COMMANDS`] selects it
    /// today; see that constant's documentation for the measurement.
    AgentShellOrPipe,
}

impl DetachAuto {
    /// Whether `auto` detaches, given what this process can observe.
    #[must_use]
    pub fn detaches(self, in_agent_shell: bool, stdout_is_terminal: bool) -> bool {
        match self {
            Self::Explicit => false,
            Self::AgentShell => in_agent_shell,
            Self::AgentShellOrPipe => in_agent_shell || !stdout_is_terminal,
        }
    }
}

/// One of the commands `specs/Auto-Daemonization.md` § "Detached agent launches
/// for agent callers" names, and the `auto` policy it supplies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchingCommand {
    /// How the command is spelled on the command line, as the spec names it.
    pub name: &'static str,
    /// What `auto` means for this command.
    pub auto: DetachAuto,
    /// Why — stated here rather than left to a reader of the dispatch, because
    /// "it is not uniform" is only safe if each choice is argued.
    pub rationale: &'static str,
}

impl LaunchingCommand {
    /// The entry for a direct agent launcher, by its subcommand name.
    ///
    /// A constructor rather than twelve more table rows, because every launcher
    /// `define_agent_launcher!` defines gets this policy — including the ones
    /// the spec's list does not enumerate.
    #[must_use]
    pub const fn agent_launcher(name: &'static str) -> Self {
        Self {
            name,
            auto: DetachAuto::Explicit,
            rationale: AGENT_LAUNCHER_RATIONALE,
        }
    }

    /// The entry for a direct agent launcher **starting empty**.
    ///
    /// The same command, one cell different: `auto` is the agent shell rather
    /// than explicit, for the reason [`EMPTY_START_RATIONALE`] argues. A
    /// constructor rather than a row in [`LAUNCHING_COMMANDS`] for the same
    /// reason [`Self::agent_launcher`] is one — the table enumerates the
    /// *commands* the specification names, and this is a shape of those
    /// commands, not a new one.
    #[must_use]
    pub const fn agent_launcher_empty_start(name: &'static str) -> Self {
        Self {
            name,
            auto: DetachAuto::AgentShell,
            rationale: EMPTY_START_RATIONALE,
        }
    }

    /// The entry for `name`, or `None` if `name` is not in the spec's list.
    #[must_use]
    pub fn named(name: &str) -> Option<&'static Self> {
        LAUNCHING_COMMANDS.iter().find(|command| command.name == name)
    }
}

// ---------------------------------------------------------------------------
// The one empty-start decision (M8)
// ---------------------------------------------------------------------------

/// Everything the empty-start validation needs, so the rule is one pure
/// function.
///
/// A `--non-interactive` launch with **no prompt** is M8's supported state: the
/// session is live, has an id, has run no turn, and waits. What this answers is
/// the narrower question the deliverable's own test names — whether *this*
/// invocation leaves something for the session to wait **in** and a channel to
/// wait **on** — because a launch with neither is not an empty session, it is a
/// process that exits having registered nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EmptyStart {
    /// `--non-interactive` was passed.
    pub non_interactive: bool,
    /// A prompt was supplied, by argument or `--prompt-file`.
    pub has_prompt: bool,
    /// `--cloud`: the agent is a vendor's hosted product driven through
    /// browser automation.
    pub cloud: bool,
    /// A REST base URL is in effect, so this launch creates a task on a
    /// *server* rather than a session here.
    pub remote: bool,
    /// `--no-monitoring`.
    pub no_monitoring: bool,
    /// Whether the agent's own CLI has an ACP flavour, which is the session
    /// shape that carries the reverse prompt channel.
    pub agent_supports_acp: bool,
}

/// Whether a Direct API base URL is selected for this invocation.
///
/// The same source `ah agent start`'s own remote branch reads
/// ([`crate::rest_cli::direct_api_base_url_for`], which honours the global
/// `--api-base-url` flag through the `AH_API_BASE_URL` the startup path
/// re-exports), so the empty-start refusal and the remote dispatch cannot
/// disagree about whether a launch is remote.
#[must_use]
pub fn rest_base_url_is_configured() -> bool {
    crate::rest_cli::direct_api_base_url_for(&crate::rest_cli::RestTargetArgs::default()).is_some()
}

/// The server a launch (`ah <agent>`, `ah session new`, and the `ah agent
/// start` a launcher runs in-process) creates its session on, or `None` when
/// it runs on this machine: the Direct API base URL (`--api-base-url` /
/// `AH_API_BASE_URL`, `specs/Remote-Mode.md` §4), which wins, else `--server`
/// (`specs/Self-Hosted-Fleet.md` §3.5).
///
/// **Except for the recorded launch of a session**
/// ([`recorded_session_launch_in`]): that launch is the session, which its
/// recorder (and the server's executor that started the recorder) already
/// placed on this machine, so the ambient `AH_API_BASE_URL` is not a target
/// for it. A Manager session is why this matters: the executor puts
/// `AH_API_BASE_URL` (with `AH_JWT`) in its environment for its agent's `ah`
/// commands (`specs/Manager-Agent.md` § "How the credential reaches the
/// session"), and the launcher it records would otherwise create a second
/// session on that server and exit instead of running the agent (issue
/// `2026-12-05-a-managers-session-on-a-server-relaunches-its-agent-as-a-new-session-on-that-server`).
/// Only that one launch is pinned: the agent's own launches (the Manager's
/// `ah claude --label ah.conversation=<id>`, FM-AREQ52) carry no
/// `--no-record` and still read the ambient server.
///
/// `--server` stays a target even for a recorded launch. Neither a recorder
/// nor the executor puts one on the launch it records, so only a caller that
/// asked for it does. The global `--api-base-url` flag cannot be told apart
/// from the variable here (`main` re-exports the flag as `AH_API_BASE_URL`),
/// and neither puts it on a recorded launch either: a launcher given it is a
/// server launch, which records nothing and so never re-executes itself.
#[must_use]
pub(crate) fn launch_server_target(no_record: bool, server: Option<&str>) -> Option<String> {
    launch_server_target_in(no_record, server, &|key| std::env::var(key).ok())
}

/// [`launch_server_target`], reading the environment through `env`.
pub(crate) fn launch_server_target_in(
    no_record: bool,
    server: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let ambient = if recorded_session_launch_in(no_record, env) {
        None
    } else {
        env("AH_API_BASE_URL").filter(|url| !url.is_empty())
    };
    ambient
        .or_else(|| server.map(str::trim).filter(|server| !server.is_empty()).map(str::to_string))
}

/// Whether this process is the launch a recorder started for its own
/// session: `--no-record` on its command line, and the task-manager socket
/// and session id a recorder that reports a session exports to the command it
/// records (`AH_TASK_MANAGER_SOCKET`, `AH_SESSION_ID`; `ah agent record
/// --task-manager-socket … --session-id …`, which is how a server's executor
/// launches and relaunches every launcher session, and how a launcher re-runs
/// itself under its own recorder).
///
/// `--no-record` alone is not enough: a caller may type it
/// (`ah session new --no-record --executor …` stays a server launch). The
/// variables alone are not enough either. A launch removes both from its
/// own environment (`agent::start::INTERNAL_ENV_VARS`), but its sandbox arms
/// hand them to a sandboxed agent again, for the agent's events. So an
/// agent's own launch is told apart by having no `--no-record` (the
/// Manager's `ah claude --label …` must stay a server launch), not by
/// lacking the variables.
pub(crate) fn recorded_session_launch_in(
    no_record: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> bool {
    let set = |key: &str| env(key).is_some_and(|value| !value.trim().is_empty());
    no_record && set("AH_TASK_MANAGER_SOCKET") && set("AH_SESSION_ID")
}

/// Why this empty start cannot wait for a prompt, or `None` if it can.
///
/// **Not** a general prompt-requirement check: a launch that is interactive, or
/// that was given a prompt, is answered `None` immediately, because neither is
/// an empty start and neither is this function's business.
///
/// The four refusals, each for a reason read off the code rather than guessed:
///
/// * `--cloud` maps the agent to its hosted variant
///   ([`CommonAgentFlags::into_agent_start_args`]), which Agent Harbor drives
///   through browser automation. There is no local agent process, so there is
///   nothing for `ah session prompt` to reach.
/// * A REST base URL makes this a *remote* start, and
///   `crates/ah-cli/src/agent/start.rs` already refuses one without a prompt in
///   so many words ("the REST contract rejects an empty prompt"). Answering it
///   here as well means the empty-start caller is told *why* in the vocabulary
///   of the thing it asked for.
/// * `--no-monitoring` clears the task-manager socket
///   (`recording_task_manager_socket` returns `None`), and that socket is the
///   whole of the prompt channel: with no socket nothing registers a prompt
///   subscriber, and `ah session prompt` answers "no live prompt subscriber"
///   for ever. A session that can never be prompted is not a session that
///   waits.
/// * An agent with no ACP flavour has no reverse prompt channel at all. The
///   channel is the ACP session's (`run_acp_with_socket_forwarding` is the only
///   launcher-side registrar), so an empty start on, say, Gemini would produce
///   a live process nothing could ever drive.
#[must_use]
pub fn empty_start_refusal(start: EmptyStart) -> Option<String> {
    if !start.non_interactive || start.has_prompt {
        return None;
    }
    if start.cloud {
        return Some(
            "--non-interactive with no prompt starts an empty session that waits for \
             `ah session prompt`, and --cloud runs the vendor's hosted agent through browser \
             automation, where there is no local session to prompt. Give the launch a prompt, \
             or drop --cloud."
                .to_string(),
        );
    }
    if start.remote {
        return Some(
            "--non-interactive with no prompt starts an empty session on THIS host; a REST \
             base URL makes this a remote task creation, and the REST contract rejects an \
             empty prompt. Pass a prompt, or launch without --api-base-url."
                .to_string(),
        );
    }
    if start.no_monitoring {
        return Some(
            "--non-interactive with no prompt starts a session that waits on the task-manager \
             socket, and --no-monitoring is exactly what leaves that socket unallocated \
             — nothing would register a prompt subscriber, so `ah session prompt` could never \
             reach the session. Drop --no-monitoring, or pass a prompt."
                .to_string(),
        );
    }
    if !start.agent_supports_acp {
        return Some(
            "--non-interactive with no prompt starts a session driven by `ah session prompt`, \
             which is delivered over the ACP reverse prompt channel; this agent has no ACP \
             flavour, so the session would be live and undriveable. Pass a prompt, or choose \
             an agent with ACP support (codex, claude, opencode, goose, grok)."
                .to_string(),
        );
    }
    None
}

/// How a launch that was given arguments after `--` would reach its agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PassthroughRoute {
    /// The launch runs the agent's ACP flavour — asked for with `--acp`, or
    /// selected because this is an empty start.
    pub acp: bool,
    /// `--cloud`: the vendor's hosted agent, driven through browser automation.
    pub cloud: bool,
    /// A REST base URL is in effect, so the launch creates a task on a server.
    pub remote: bool,
}

/// Why a launch cannot forward its arguments after `--` to the agent CLI, or
/// `None` if it can (or was given none).
///
/// `specs/CLI/direct-launchers.md` promises those arguments reach "the
/// underlying agent CLI" verbatim. Three routes have no such argv: an ACP
/// launch runs a bridge that Agent Harbor drives over the protocol, `--cloud`
/// drives a hosted product through a browser, and a Direct API launch hands a
/// task request to a server whose contract has no field for them. Each is
/// refused rather than run without the arguments, because silently dropping
/// them is the defect this rule exists to end: the operator would get a
/// session that ignored flags they explicitly gave.
#[must_use]
pub fn passthrough_args_refusal(passthrough: &[String], route: PassthroughRoute) -> Option<String> {
    if passthrough.is_empty() {
        return None;
    }
    let reason = if route.cloud {
        "--cloud runs the vendor's hosted agent through browser automation, where there is no \
         agent command line to receive them"
    } else if route.remote {
        "a REST base URL makes this a remote task creation, and the task request has no field \
         that carries agent arguments"
    } else if route.acp {
        "this launch runs the agent's ACP flavour (requested with --acp, or selected because \
         --non-interactive was given no prompt), which Agent Harbor drives over the protocol \
         rather than through the agent's command line"
    } else {
        return None;
    };
    // The arguments themselves are not echoed: an operator may pass a
    // credential after `--`, and this message reaches terminals and logs.
    Some(format!(
        "the {} argument(s) after `--` are passed to the agent's command line, but {reason}. \
         Drop them, or launch the agent's native CLI.",
        passthrough.len()
    ))
}

/// Why an **empty start**'s `auto` is the agent shell even though a prompted
/// launch of the same command's is not.
///
/// [`AGENT_LAUNCHER_RATIONALE`] is the reason the six per-agent launchers keep
/// the foreground: Agent Harbor launches agents *by invoking those commands*,
/// in an environment that may carry `IN_AGENT_SHELL`, so the signal cannot also
/// mean "an agent caller wants a detached sub-session". That argument turns on
/// a measurable property of Agent Harbor's own launches, and the empty start
/// does not have it: **every launch Agent Harbor makes carries work**.
/// Enumerated rather than asserted — four families, every one of which carries
/// a prompt: the daemon's executor, which launches every session it runs (a
/// review's reviewers and conflict resolver, a workflow task's sub-sessions)
/// with the session's task prompt as `--prompt=<text>` or, when it is too
/// large for one argument, as `--prompt-file`
/// (`ah_rest_server::executor`, `large_prompt_file`) — and a session's prompt
/// cannot be empty, because the REST contract rejects one; `ah implement` and
/// `ah spec` through `crate::implement::build_agentic_launch_args`, which
/// pushes `--prompt-file` unconditionally; the detached re-exec
/// (`hand_off_to_a_detached_child` replays `args_os().skip(1)` verbatim); and
/// the recorder's `--no-record` re-exec (`build_no_record_command_at` rebuilds
/// this process's own argv). Nothing outside `crates/` launches one.
///
/// That leg is the load-bearing one. `IN_AGENT_SHELL` itself is written by no
/// Agent Harbor launch today: it reaches a process from an agent harness or an
/// operator that sets it (the session bootstrap meant to export it is
/// unshipped — `specs/Agent-Notification-Channel.md` § "Lifecycle"), and from
/// there by inheritance, including into a daemon an agent's command started and
/// so into every agent that daemon launches. So the signal alone cannot tell the
/// two callers apart, and the prompt does: a launch that is `--non-interactive`
/// with no prompt at all is never Agent Harbor launching an agent — it is a
/// caller asking for a session to drive.
///
/// This is the *one* decision M8's person-versus-agent split is allowed to be,
/// and it is taken where M4 put it: as the `auto` parameter the command
/// supplies to the one resolver, not as a second mechanism beside it. A person
/// running the same command gets the interactive path because `auto` with no
/// agent shell is the foreground, which is the existing behaviour and not a new
/// branch.
pub const EMPTY_START_RATIONALE: &str = "an empty start (`--non-interactive` with no prompt) is never how Agent Harbor launches an \
     agent: every launch it makes carries work. The daemon's executor launches every session \
     with the session's task prompt (`--prompt=<text>`, or `--prompt-file` when it is too large), and \
     the REST contract rejects an empty one; `ah implement` and `ah spec` launch through \
     build_agentic_launch_args's unconditional `--prompt-file`; and the detached and \
     `--no-record` re-execs replay the argv they were given. IN_AGENT_SHELL alone cannot tell \
     the callers apart — no Agent Harbor launch writes it, and it is inherited from whoever \
     set it, into the daemon and the agents the daemon launches — but together with the \
     missing prompt it does: an agent caller gets the session id while a person gets the \
     interactive path";

/// Why every direct agent launcher's `auto` keeps the foreground.
///
/// One string, because the argument is one argument: Agent Harbor launches
/// agents **by invoking these commands** — the daemon's executor runs `ah
/// <agent>` for every session it starts, a review's reviewers included — and
/// the executor's launch inherits the daemon's environment, which carries
/// `IN_AGENT_SHELL` whenever the daemon was started from an agent's shell.
pub const AGENT_LAUNCHER_RATIONALE: &str = "Agent Harbor launches agents by invoking this command: the daemon's executor runs `ah \
     <agent>` for every session it starts (a review's reviewers among them), in the daemon's \
     environment, which carries IN_AGENT_SHELL whenever the daemon was started from an agent's \
     shell. So that signal cannot also mean `the caller wants a detached sub-session`; the \
     executor's recorder owns the launched agent's lifetime, and detaching is therefore an \
     explicit request";

/// Why a generation or implementation campaign's `auto` is the agent shell and
/// not the pipe.
pub const CAMPAIGN_RATIONALE: &str = "a campaign outlives any caller's turn, so an agent caller should get coordinates; its exit \
     code is the campaign's outcome, which `just` recipes and CI read through a pipe, so the \
     spec's `stdout is not a terminal` clause is deliberately not adopted";

/// `ah task` (`ah task create`, the launching form).
pub const DETACH_TASK: LaunchingCommand = LaunchingCommand {
    name: "task",
    auto: DetachAuto::AgentShell,
    rationale: "an agent caller that creates a task wants its coordinates, and nothing inside \
                Agent Harbor launches `ah task create` on its behalf; its exit code is read by \
                scripts, so the pipe clause is not adopted",
};

/// `ah implement`.
pub const DETACH_IMPLEMENT: LaunchingCommand = LaunchingCommand {
    name: "implement",
    auto: DetachAuto::AgentShell,
    rationale: CAMPAIGN_RATIONALE,
};

/// `ah spec`.
pub const DETACH_SPEC: LaunchingCommand = LaunchingCommand {
    name: "spec",
    auto: DetachAuto::AgentShell,
    rationale: CAMPAIGN_RATIONALE,
};

/// `ah plan`.
pub const DETACH_PLAN: LaunchingCommand = LaunchingCommand {
    name: "plan",
    auto: DetachAuto::AgentShell,
    rationale: CAMPAIGN_RATIONALE,
};

/// `ah research`.
pub const DETACH_RESEARCH: LaunchingCommand = LaunchingCommand {
    name: "research",
    auto: DetachAuto::AgentShell,
    rationale: CAMPAIGN_RATIONALE,
};

/// `ah review`: `auto` is `IN_AGENT_SHELL` only, and the argument for it is the
/// one `crates/ah-cli/src/detach.rs` carries in full.
pub const DETACH_REVIEW: LaunchingCommand = LaunchingCommand {
    name: "review",
    auto: DetachAuto::AgentShell,
    rationale: "the exit code IS the review verdict — a blocking issue, a branch that failed to \
                collect, a conflicted coordinator merge — so detaching on a pipe would turn it \
                into `the run was started` for every scripted and CI caller",
};

/// The twelve commands the spec names, each with the `auto` it supplies.
///
/// ## What this table is for
///
/// Item 3 of the spec's implementation gap asks for one helper "shared by every
/// launching command so their behaviour cannot drift apart". A shared resolver
/// is half of that; the other half is that the one cell which legitimately
/// differs per command — `auto` — is *declared in one place* instead of being
/// re-derived at each dispatch. A command that wants a different `auto` edits
/// this table, which is visible, reviewable, and asserted over.
///
/// ## Two policies are selected, and the third is not
///
/// * `ah review` and the five workflow commands take [`DetachAuto::AgentShell`].
/// * The six per-agent launchers take [`DetachAuto::Explicit`], for the reason
///   [`AGENT_LAUNCHER_RATIONALE`] states: an `ah claude` that detached on
///   `IN_AGENT_SHELL` would detach every agent a daemon started from an agent's
///   shell launches — every reviewer of every review among them — out from
///   under the executor that owns its lifetime.
/// * [`DetachAuto::AgentShellOrPipe`], the spec's full `auto`, is selected by
///   **no** command. Measured rather than assumed: each of the twelve exits
///   with something a scripted caller reads — the review verdict, the agent
///   CLI's own status, or the campaign's outcome — so adopting the "stdout is
///   not a terminal" clause would change what that code means for every pipe
///   and every CI job that already relies on it. The variant exists so that a
///   command whose exit code genuinely carries no verdict states that choice
///   here rather than inheriting one.
///
/// ## The list is the spec's, and the implementation is wider
///
/// These twelve are the ones `specs/Auto-Daemonization.md` enumerates. The
/// behaviour is not narrower than the implementation: `define_agent_launcher!`
/// gives *every* direct launcher it defines — `copilot`, `gemini`, `amp`,
/// `cursor`, `qwen`, `antigravity` and the rest — the same flags and the same
/// resolution through [`LaunchingCommand::agent_launcher`], because one
/// implementation is the point.
pub const LAUNCHING_COMMANDS: &[LaunchingCommand] = &[
    LaunchingCommand::agent_launcher("claude"),
    LaunchingCommand::agent_launcher("codex"),
    LaunchingCommand::agent_launcher("goose"),
    LaunchingCommand::agent_launcher("grok"),
    LaunchingCommand::agent_launcher("opencode"),
    LaunchingCommand::agent_launcher("agy"),
    DETACH_TASK,
    DETACH_IMPLEMENT,
    DETACH_SPEC,
    DETACH_PLAN,
    DETACH_RESEARCH,
    DETACH_REVIEW,
];

/// Every layer of the detach decision, so the resolution is one pure function.
#[derive(Debug, Clone, Default)]
pub struct DetachInputs {
    /// This process **is** the detached child. Wins over everything: the child
    /// must do the work, not spawn a third process.
    pub detached_child: bool,
    /// `--detach` was passed.
    pub flag_detach: bool,
    /// `--no-detach` was passed.
    pub flag_no_detach: bool,
    /// `AH_DETACH_AGENTS`.
    pub environment: Option<String>,
    /// `agents.detach`, from the merged configuration document.
    pub config: Option<String>,
    /// `IN_AGENT_SHELL` is set: Agent Harbor spawned this shell for an agent,
    /// so there is no human holding the foreground.
    pub in_agent_shell: bool,
    /// Whether this process's stdout is a terminal. Only
    /// [`DetachAuto::AgentShellOrPipe`] consults it.
    pub stdout_is_terminal: bool,
}

/// Resolve whether this invocation detaches. **The** resolution — every
/// launching command reaches the decision through here.
///
/// Precedence is `specs/Configuration.md`'s: CLI flags > environment > config
/// scopes > built-in default. The child marker sits above all of them because
/// it is not a preference — it is a statement about which process this is.
#[must_use]
pub fn resolve_detach(inputs: &DetachInputs, auto: DetachAuto) -> bool {
    if inputs.detached_child {
        return false;
    }
    if inputs.flag_no_detach {
        return false;
    }
    if inputs.flag_detach {
        return true;
    }
    let policy = inputs
        .environment
        .as_deref()
        .and_then(DetachPolicy::parse)
        .or_else(|| inputs.config.as_deref().and_then(DetachPolicy::parse))
        .unwrap_or_default();
    match policy {
        DetachPolicy::Always => true,
        DetachPolicy::Never => false,
        DetachPolicy::Auto => auto.detaches(inputs.in_agent_shell, inputs.stdout_is_terminal),
    }
}

/// The lines a detached launch prints: the session id, then one runnable
/// command per follow-up.
///
/// `specs/Auto-Daemonization.md` § "What changes for the caller" prints exactly
/// this shape, and item 4 of its implementation gap asks for it by name
/// ("**Coordinate output**, one line per follow-up command"). Every follow-up is
/// an existing command backed by an existing endpoint, so the interaction
/// surface does not grow.
///
/// The id is a **session** id, not a second namespace: `ah session logs`,
/// `prompt` and `stop` take it verbatim, which is the whole reason the launch
/// registers the session before it prints.
///
/// One deliberate difference from the spec's example, which prints
/// `ah session prompt ses_01JD8Z… "also update the changelog"`: the prompt text
/// goes in `--message`, because `ah session prompt` takes the session id as its
/// only positional and refuses a second one ("unexpected argument"). The
/// spec's line reads well and does not run; a coordinate that does not run is
/// worse than no coordinate, because a caller pastes it and reads the refusal
/// as "the id is wrong".
#[must_use]
pub fn detach_coordinates(session_id: &str) -> String {
    let mut lines = vec![format!("session   {session_id}")];
    for (label, command) in follow_up_commands(session_id) {
        // The label column is ten characters wide, which is what the spec's
        // example prints. `the_coordinate_block_is_one_runnable_line_per_follow_up`
        // pins the four assembled lines whole against the literals this
        // replaced, because nothing else here would notice a column shifted by
        // one.
        lines.push(format!("{label:<10}{command}"));
    }
    lines.join("\n")
}

/// The same coordinates as a machine payload, for a caller that passed
/// `--json`.
///
/// Declared in `specs/Auto-Daemonization.md` § "What changes for the caller",
/// under _The same coordinates for a machine caller_, so that it is a stated
/// contract rather than an accident of this function. Three fields:
///
/// * `detached` — always `true` here. It is the fact a `--json` caller could
///   not otherwise recover: without it a payload that names a session cannot be
///   told apart from one a foreground run would have printed, and a caller
///   that got prose could not tell a detached launch from a crash at all. That
///   confusion is the regression this function closes; the issue that recorded
///   it is named in the fixing commit.
/// * `session_id` — the launched session, named after
///   `ah branch create --json`'s `branch_id` rather than invented: the sibling
///   convention is `<noun>_id` for the id a creating command hands back, and
///   `ah-lib/skills/Agentic-Development-With-Agent-Harbor.md` already teaches
///   reading it that way.
/// * `follow_up` — an object keyed by the human block's own labels (`logs`,
///   `prompt`, `stop`), each a runnable command line. Keyed rather than an
///   array because a caller wants *the* stop command, not the third element,
///   which is the same reason `ah session children --json` names its fields.
///
/// The diagnostic line (`detached: pid …, output …`) is deliberately **not** in
/// the payload. `specs/Auto-Daemonization.md` already says it is not part of
/// the advertised interface, and the detached log it names is reachable through
/// `ah session report <id>`, which lists it as an artifact — so a machine
/// caller loses nothing and gains no field it would later be held to.
///
/// Both outputs are built from [`follow_up_commands`], so the human block and
/// the payload cannot come to disagree about what the follow-ups are.
///
/// `launch_fields` are the launching command's own facts, folded into the
/// same object so that a `--json` caller still reads one document: a seeded
/// `ah session new --seed-from` adds `seededFrom` and `coverage`
/// (`specs/Persistent-Agents.md` § Seeding a session). They never replace the
/// three declared fields: a launch field under one of their names is dropped.
#[must_use]
pub fn detach_coordinates_json(
    session_id: &str,
    launch_fields: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let follow_up: serde_json::Map<String, serde_json::Value> = follow_up_commands(session_id)
        .into_iter()
        .map(|(label, command)| (label.to_string(), serde_json::Value::String(command)))
        .collect();
    let mut payload = serde_json::Map::new();
    payload.insert("detached".to_string(), serde_json::Value::Bool(true));
    payload.insert(
        "session_id".to_string(),
        serde_json::Value::String(session_id.to_string()),
    );
    payload.insert(
        "follow_up".to_string(),
        serde_json::Value::Object(follow_up),
    );
    for (key, value) in launch_fields {
        // The declared fields are the contract; a launch field never
        // replaces one.
        payload.entry(key.clone()).or_insert_with(|| value.clone());
    }
    serde_json::Value::Object(payload).to_string()
}

/// The three follow-up commands a detached launch hands back, each labelled the
/// way both the human block and the `--json` payload label it.
///
/// One source for the two renderings: a follow-up added to one and forgotten in
/// the other would mean a machine caller and a person reading the same launch
/// were told different things about how to reach the run.
fn follow_up_commands(session_id: &str) -> [(&'static str, String); 3] {
    [
        ("logs", format!("ah session logs {session_id} --tail 50")),
        (
            "prompt",
            format!("ah session prompt {session_id} --message \"<your next instruction>\""),
        ),
        ("stop", format!("ah session stop {session_id}")),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Arguments after `--` (Host-Home Launch Composition HL2)
    // -----------------------------------------------------------------------

    /// Arguments after `--` are refused, by name of the route, exactly where
    /// the launch has no agent command line to put them on, and the refusal
    /// never echoes them (they may hold a credential).
    #[test]
    #[serial_test::parallel(env)]
    fn passthrough_args_are_refused_only_without_an_agent_command_line() {
        let args = vec!["--api-key".to_string(), "test-secret-value".to_string()];
        let local = PassthroughRoute::default();

        assert_eq!(passthrough_args_refusal(&args, local), None);
        assert_eq!(
            passthrough_args_refusal(
                &[],
                PassthroughRoute {
                    acp: true,
                    cloud: true,
                    remote: true
                }
            ),
            None,
            "a launch given no arguments after `--` has nothing to refuse"
        );

        for (route, names) in [
            (PassthroughRoute { acp: true, ..local }, "ACP"),
            (
                PassthroughRoute {
                    cloud: true,
                    ..local
                },
                "--cloud",
            ),
            (
                PassthroughRoute {
                    remote: true,
                    ..local
                },
                "REST base URL",
            ),
        ] {
            let refusal = passthrough_args_refusal(&args, route)
                .unwrap_or_else(|| panic!("{route:?} must be refused"));
            assert!(refusal.contains(names), "{route:?}: {refusal}");
            assert!(refusal.contains("2 argument(s)"), "{route:?}: {refusal}");
            assert!(
                !refusal.contains("test-secret-value"),
                "the refusal must not echo the arguments: {refusal}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // The one detach decision (`specs/Auto-Daemonization.md` item 3)
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // The empty start (M8)
    // -----------------------------------------------------------------------

    /// A `--non-interactive` launch with no prompt is **accepted**, and the
    /// combinations that leave nothing to wait in or no channel to wait on are
    /// still refused.
    ///
    /// This is the deliverable's second sentence: "the session is live, has an
    /// id, and waits. This is a supported state, not an error path." Until M8
    /// it was an error path, and that is what forced an agent caller to decide
    /// its whole task up front.
    ///
    /// The premise is asserted before the conclusion, in both directions: the
    /// accepted row and each refused row differ from each other by exactly one
    /// field, so a refusal cannot be passing because the fixture was incapable
    /// of acceptance. And the two shapes that are *not* empty starts — an
    /// interactive launch, and a launch with a prompt — are asserted to be
    /// unaffected by every refusing field, because this function must not have
    /// become a general prompt requirement.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_non_interactive_launch_with_no_prompt_is_accepted_not_rejected() {
        // The supported state: non-interactive, no prompt, an ACP-capable
        // agent, monitoring on, local, not cloud.
        let accepted = EmptyStart {
            non_interactive: true,
            has_prompt: false,
            cloud: false,
            remote: false,
            no_monitoring: false,
            agent_supports_acp: true,
        };
        assert_eq!(
            empty_start_refusal(accepted),
            None,
            "an empty start is a supported state, not an error path"
        );

        // Each refusal is the accepted row plus one field, so what each cell
        // proves is that field and nothing else.
        for (what, start) in [
            (
                "--cloud",
                EmptyStart {
                    cloud: true,
                    ..accepted
                },
            ),
            (
                "a REST base URL",
                EmptyStart {
                    remote: true,
                    ..accepted
                },
            ),
            (
                "--no-monitoring",
                EmptyStart {
                    no_monitoring: true,
                    ..accepted
                },
            ),
            (
                "an agent with no ACP flavour",
                EmptyStart {
                    agent_supports_acp: false,
                    ..accepted
                },
            ),
        ] {
            let refusal = empty_start_refusal(start)
                .unwrap_or_else(|| panic!("{what} leaves nothing to wait on, so it is refused"));
            // The refusal says what to do about it, because a caller that
            // cannot tell which flag to drop reads this as "empty starts do
            // not work".
            assert!(
                refusal.contains("prompt"),
                "{what}'s refusal names the alternative: {refusal}"
            );
            assert!(
                refusal.len() > 80,
                "{what}'s refusal explains itself: {refusal}"
            );
        }

        // Not a general prompt requirement. An interactive launch with no
        // prompt is the oldest supported shape there is (`claude` bare in a
        // checkout), and a launch WITH a prompt is every existing caller —
        // neither may be refused by any of the fields above.
        for start in [
            EmptyStart {
                non_interactive: false,
                ..accepted
            },
            EmptyStart {
                has_prompt: true,
                ..accepted
            },
        ] {
            for field in [
                EmptyStart {
                    cloud: true,
                    ..start
                },
                EmptyStart {
                    remote: true,
                    ..start
                },
                EmptyStart {
                    no_monitoring: true,
                    ..start
                },
                EmptyStart {
                    agent_supports_acp: false,
                    ..start
                },
            ] {
                assert_eq!(
                    empty_start_refusal(field),
                    None,
                    "{field:?} is not an empty start, so this function has nothing to say \
                     about it"
                );
            }
        }

        // And the default is the shape nobody asked anything of: no flags, no
        // refusal.
        assert_eq!(empty_start_refusal(EmptyStart::default()), None);
    }

    /// The person-versus-agent split is the `auto` parameter M4 made it, and
    /// an empty start supplies a different one from a prompted launch of the
    /// *same* command.
    ///
    /// The cell M4's own finding demands. `ah claude`'s `auto` keeps the
    /// foreground because Agent Harbor launches agents by invoking that
    /// command inside an `IN_AGENT_SHELL` shell, and an `ah claude` that
    /// detached on that signal would detach every reviewer of every review.
    /// The empty start may adopt the signal only because Agent Harbor's own
    /// launches always carry work — so this asserts both halves at once: the
    /// empty start detaches in an agent shell, and the prompted launch, from
    /// the identical environment, does not.
    ///
    /// Fails if the empty start is given a detach mechanism of its own, or if
    /// adopting the agent-shell clause for it leaks into the prompted shape and
    /// takes the reviewers with it.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn test_an_empty_start_adopts_the_agent_shell_clause_and_a_prompted_launch_does_not() {
        let in_an_agent_shell = DetachInputs {
            in_agent_shell: true,
            stdout_is_terminal: true,
            ..DetachInputs::default()
        };

        let prompted = LaunchingCommand::agent_launcher("claude");
        let empty = LaunchingCommand::agent_launcher_empty_start("claude");
        assert_eq!(prompted.auto, DetachAuto::Explicit);
        assert_eq!(empty.auto, DetachAuto::AgentShell);
        assert_eq!(
            empty.name, prompted.name,
            "the same command, one cell apart"
        );

        assert!(
            !resolve_detach(&in_an_agent_shell, prompted.auto),
            "a prompted `ah claude` in an agent shell stays in the foreground, or every \
             agent the daemon launches detaches out from under its executor: {}",
            prompted.rationale
        );
        assert!(
            resolve_detach(&in_an_agent_shell, empty.auto),
            "an empty start in an agent shell hands the caller its coordinates: {}",
            empty.rationale
        );

        // A person: the same empty start with no agent shell and a terminal
        // keeps the foreground, which is how they get the interactive path.
        assert!(!resolve_detach(
            &DetachInputs {
                in_agent_shell: false,
                stdout_is_terminal: true,
                ..DetachInputs::default()
            },
            empty.auto
        ));

        // And the empty start does NOT adopt the pipe clause, so a scripted
        // `ah claude` whose stdout is captured is unchanged.
        assert!(!resolve_detach(
            &DetachInputs {
                in_agent_shell: false,
                stdout_is_terminal: false,
                ..DetachInputs::default()
            },
            empty.auto
        ));
        assert_ne!(empty.auto, DetachAuto::AgentShellOrPipe);

        // The explicit flags still win over both, in both directions, because
        // this is one parameter to one resolver and not a second mechanism.
        assert!(resolve_detach(
            &DetachInputs {
                flag_detach: true,
                ..DetachInputs::default()
            },
            prompted.auto
        ));
        assert!(!resolve_detach(
            &DetachInputs {
                flag_no_detach: true,
                in_agent_shell: true,
                ..DetachInputs::default()
            },
            empty.auto
        ));

        assert!(
            empty.rationale.len() > 40,
            "an `auto` that differs from its sibling's argues for itself"
        );
        assert_ne!(
            empty.rationale, prompted.rationale,
            "two different choices cannot share one argument"
        );
    }

    /// Every layer of `specs/Auto-Daemonization.md` § "Choosing foreground or
    /// detached" resolves in [`resolve_detach`] and nowhere else, including the
    /// cases where two layers disagree.
    ///
    /// Asserted over the whole chain rather than over one command's behaviour:
    /// item 3's words are "**one** resolution helper plus its flags, *shared by
    /// every launching command so their behaviour cannot drift apart*", and a
    /// command that kept its own copy would pass a per-command test while
    /// disagreeing with every other command about `AH_DETACH_AGENTS=never`.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    /// @spec specs/Auto-Daemonization.md
    /// @spec specs/Configuration.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_detach_precedence_chain_is_resolved_in_one_place() {
        let base = DetachInputs {
            stdout_is_terminal: true,
            ..DetachInputs::default()
        };
        let review = DetachAuto::AgentShell;

        // The built-in default: a person at a terminal keeps the foreground.
        assert!(
            !resolve_detach(&base, review),
            "nothing asked for detachment"
        );

        // Flags beat everything below them, in both directions.
        assert!(resolve_detach(
            &DetachInputs {
                flag_detach: true,
                environment: Some("never".to_string()),
                config: Some("never".to_string()),
                ..base.clone()
            },
            review
        ));
        assert!(!resolve_detach(
            &DetachInputs {
                flag_no_detach: true,
                in_agent_shell: true,
                environment: Some("always".to_string()),
                config: Some("always".to_string()),
                ..base.clone()
            },
            review
        ));

        // The environment beats the configuration, in both directions.
        assert!(!resolve_detach(
            &DetachInputs {
                in_agent_shell: true,
                environment: Some("never".to_string()),
                config: Some("always".to_string()),
                ..base.clone()
            },
            review
        ));
        assert!(resolve_detach(
            &DetachInputs {
                environment: Some("always".to_string()),
                config: Some("never".to_string()),
                ..base.clone()
            },
            review
        ));

        // The environment's documented truthiness, and the config's three words.
        for truthy in ["1", "true", "yes", "y", "on", "always"] {
            assert!(
                resolve_detach(
                    &DetachInputs {
                        environment: Some(truthy.to_string()),
                        ..base.clone()
                    },
                    review
                ),
                "{truthy} is truthy, and truthy detaches"
            );
        }
        for falsy in ["0", "false", "no", "n", "off", "never"] {
            assert!(
                !resolve_detach(
                    &DetachInputs {
                        in_agent_shell: true,
                        environment: Some(falsy.to_string()),
                        ..base.clone()
                    },
                    review
                ),
                "{falsy} is falsy, and falsy forces the foreground"
            );
        }
        assert!(resolve_detach(
            &DetachInputs {
                config: Some("always".to_string()),
                ..base.clone()
            },
            review
        ));

        // An unusable value is "this layer said nothing", not a refusal and not a
        // silent `never`: the next layer decides.
        assert_eq!(DetachPolicy::parse("maybe"), None);
        assert!(resolve_detach(
            &DetachInputs {
                environment: Some("maybe".to_string()),
                config: Some("always".to_string()),
                ..base.clone()
            },
            review
        ));

        // And the child marker is above the whole chain, because it is not a
        // preference: without it the re-exec recurses for ever.
        assert!(!resolve_detach(
            &DetachInputs {
                detached_child: true,
                flag_detach: true,
                in_agent_shell: true,
                environment: Some("always".to_string()),
                config: Some("always".to_string()),
                ..base.clone()
            },
            DetachAuto::AgentShellOrPipe
        ));

        // `auto` is the default policy, and it is the word the spec writes.
        assert_eq!(DetachPolicy::default(), DetachPolicy::Auto);
        assert_eq!(DetachPolicy::parse("auto"), Some(DetachPolicy::Auto));
    }

    /// `auto` is an **argument** to the shared resolver, so one identical
    /// environment resolves differently for two commands that chose differently.
    ///
    /// The cell that differs is the only one that may: `ah review`'s `auto` is
    /// `IN_AGENT_SHELL` only because its exit code is the review verdict, while a
    /// direct agent launcher's `auto` keeps the foreground because Agent Harbor
    /// launches agents *by invoking that command* inside an `IN_AGENT_SHELL` shell.
    /// Hard-coding either inside the helper would make one command's exit-code
    /// semantics everyone's — which is what this asserts cannot have happened.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    /// @spec specs/Auto-Daemonization.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_auto_policy_is_a_parameter_each_command_supplies() {
        // ONE environment: an agent shell, with stdout a pipe, and no flag, no
        // `AH_DETACH_AGENTS` and no `agents.detach` anywhere.
        let in_an_agent_shell_on_a_pipe = DetachInputs {
            in_agent_shell: true,
            stdout_is_terminal: false,
            ..DetachInputs::default()
        };
        let review = LaunchingCommand::named("review").expect("review is in the spec's list");
        let launcher = LaunchingCommand::named("claude").expect("claude is in the spec's list");
        assert_eq!(review.auto, DetachAuto::AgentShell);
        assert_eq!(launcher.auto, DetachAuto::Explicit);
        assert!(
            resolve_detach(&in_an_agent_shell_on_a_pipe, review.auto),
            "`ah review` in an agent shell detaches: {}",
            review.rationale
        );
        assert!(
            !resolve_detach(&in_an_agent_shell_on_a_pipe, launcher.auto),
            "`ah claude` in an agent shell does not: {}",
            launcher.rationale
        );

        // And the same pipe, with no agent shell, is the case `ah review`'s policy
        // exists for: the spec's generic `auto` would detach, and review's must
        // not, because its exit code is the verdict.
        let on_a_pipe = DetachInputs {
            stdout_is_terminal: false,
            ..DetachInputs::default()
        };
        assert!(
            resolve_detach(&on_a_pipe, DetachAuto::AgentShellOrPipe),
            "the spec's full `auto` detaches on a pipe"
        );
        assert!(
            !resolve_detach(&on_a_pipe, DetachAuto::AgentShell),
            "a command whose exit code is a verdict does not"
        );
        assert!(!resolve_detach(&on_a_pipe, DetachAuto::Explicit));

        // The three policies are genuinely three predicates, over every
        // observation they can be given, so none of them is an alias of another.
        for (in_agent_shell, stdout_is_terminal) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            assert!(!DetachAuto::Explicit.detaches(in_agent_shell, stdout_is_terminal));
            assert_eq!(
                DetachAuto::AgentShell.detaches(in_agent_shell, stdout_is_terminal),
                in_agent_shell
            );
            assert_eq!(
                DetachAuto::AgentShellOrPipe.detaches(in_agent_shell, stdout_is_terminal),
                in_agent_shell || !stdout_is_terminal
            );
        }

        // Each of the twelve commands the spec names supplies a policy, and the
        // table is the declaration: a new command cannot reach the resolver
        // without stating its choice, and no command may state one without
        // arguing for it.
        let named: Vec<&str> = LAUNCHING_COMMANDS.iter().map(|command| command.name).collect();
        assert_eq!(
            named,
            vec![
                "claude",
                "codex",
                "goose",
                "grok",
                "opencode",
                "agy",
                "task",
                "implement",
                "spec",
                "plan",
                "research",
                "review",
            ],
            "the list is `specs/Auto-Daemonization.md` § \"Detached agent launches \
         for agent callers\"'s, in its order"
        );
        for command in LAUNCHING_COMMANDS {
            assert!(
                command.rationale.len() > 40,
                "{} states why it chose {:?}",
                command.name,
                command.auto
            );
        }
        // The measurement recorded in `LAUNCHING_COMMANDS`: no command adopts the
        // pipe clause today. Asserted so that adopting it is a deliberate edit
        // here rather than a quiet change to what a piped exit code means.
        assert!(
            LAUNCHING_COMMANDS
                .iter()
                .all(|command| command.auto != DetachAuto::AgentShellOrPipe),
            "adopting the pipe clause changes what a piped exit code means; say so here"
        );
    }

    /// The coordinate block is the shape `specs/Auto-Daemonization.md` § "What
    /// changes for the caller" prints: the session id, then one runnable command
    /// per follow-up, each taking the id verbatim.
    ///
    /// The last assertion is a golden one, on the four lines whole. The
    /// structural assertions above it split each line on whitespace and trim,
    /// so they are blind to the width of the label column — and that column is
    /// now produced by a `{label:<10}` in a loop rather than written out per
    /// line, which is exactly the kind of edit that shifts every detached
    /// launch's output by a space without failing anything. The literals are
    /// the ones the block printed when each line was its own `format!`, so this
    /// pins the rendering a person reads against drift from a refactor of how
    /// it is assembled.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    /// @spec specs/Auto-Daemonization.md
    #[test]
    #[serial_test::parallel(env)]
    fn the_coordinate_block_is_one_runnable_line_per_follow_up() {
        let block = detach_coordinates("ses_01JD8Z");
        let lines: Vec<&str> = block.lines().collect();
        assert_eq!(lines.len(), 4, "session, logs, prompt, stop:\n{block}");
        assert_eq!(lines[0], "session   ses_01JD8Z");
        for (label, line) in [("logs", lines[1]), ("prompt", lines[2]), ("stop", lines[3])] {
            let (printed_label, command) =
                line.split_once(char::is_whitespace).expect("a label and a command");
            assert_eq!(printed_label, label);
            let command = command.trim();
            assert!(
                command.starts_with(&format!("ah session {label} ses_01JD8Z")),
                "{label} is a runnable command whose id argument is the printed id, with no \
             translation: {command}"
            );
        }

        // The golden: the block whole, byte for byte.
        assert_eq!(
            block,
            "session   ses_01JD8Z\n\
             logs      ah session logs ses_01JD8Z --tail 50\n\
             prompt    ah session prompt ses_01JD8Z --message \"<your next instruction>\"\n\
             stop      ah session stop ses_01JD8Z",
            "the label column is ten characters wide and the lines are these; a changed \
             column is a changed output for every detached launch there has ever been"
        );
    }

    /// `--json` gets the same coordinates as a payload a caller can parse,
    /// in the shape `specs/Auto-Daemonization.md` § "What changes for the
    /// caller" declares — and the two renderings cannot drift apart.
    ///
    /// The regression this pins is recorded in full in the fixing commit: a
    /// detached launch printed the human block whatever the caller asked for,
    /// so an agent that passed `--json` got prose and could not tell a detached
    /// launch from a crash. That is the one caller the detach mechanism exists
    /// to serve.
    ///
    /// The last assertion is the anti-drift one: every follow-up the human
    /// block prints is in the payload under the same label, with the same
    /// command line. A follow-up added to one rendering and forgotten in the
    /// other would mean a person and an agent reading the same launch were told
    /// different things about how to reach the run.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn the_coordinate_payload_carries_the_same_facts_as_the_block() {
        let payload: serde_json::Value = serde_json::from_str(&detach_coordinates_json(
            "ses_01JD8Z",
            &serde_json::Map::new(),
        ))
        .expect("a `--json` caller parses this, so it has to be one JSON document");

        assert_eq!(
            payload["detached"],
            serde_json::Value::Bool(true),
            "the branch taken is the fact a `--json` caller cannot otherwise \
             recover: {payload}"
        );
        assert_eq!(
            payload["session_id"].as_str(),
            Some("ses_01JD8Z"),
            "the id is carried verbatim, under the `<noun>_id` name \
             `ah branch create --json` established: {payload}"
        );

        let follow_up = payload["follow_up"]
            .as_object()
            .expect("the follow-ups are an object keyed by label, not an array");
        let mut labels: Vec<&String> = follow_up.keys().collect();
        labels.sort();
        assert_eq!(
            labels,
            vec!["logs", "prompt", "stop"],
            "the three follow-ups the human block prints: {payload}"
        );
        for (label, command) in follow_up {
            let command = command.as_str().expect("a runnable command line");
            assert!(
                command.starts_with(&format!("ah session {label} ses_01JD8Z")),
                "{label} is runnable as printed and takes the printed id with no \
                 translation: {command}"
            );
        }

        // The anti-drift assertion: one source, two renderings.
        let block = detach_coordinates("ses_01JD8Z");
        let printed: Vec<(&str, &str)> = block
            .lines()
            .skip(1)
            .map(|line| {
                let (label, command) =
                    line.split_once(char::is_whitespace).expect("a label and a command");
                (label, command.trim())
            })
            .collect();
        assert_eq!(
            printed.len(),
            3,
            "the block prints three follow-ups:\n{block}"
        );
        for (label, command) in printed {
            assert_eq!(
                follow_up.get(label).and_then(serde_json::Value::as_str),
                Some(command),
                "the payload's `{label}` has to be the line the block prints, \
                 character for character:\n{block}\n{payload}"
            );
        }
    }

    /// A launch's own facts are folded into the one payload a `--json`
    /// caller parses, not printed as a line of their own (FM2 Spec Changes
    /// record 18, approved 2026-12-01; `specs/Persistent-Agents.md` § Seeding
    /// a session): the payload is still one JSON document, it carries the
    /// declared fields unchanged and the launch's fields beside them, and a
    /// launch field cannot replace a declared one.
    ///
    /// @tag ah-cli
    /// @tag cli
    /// @tag unit
    #[test]
    #[serial_test::parallel(env)]
    fn the_coordinate_payload_folds_in_the_launch_s_own_fields() {
        let mut fields = serde_json::Map::new();
        fields.insert(
            "seededFrom".to_string(),
            serde_json::json!({"parentSessionId": "parent-1", "lossless": false}),
        );
        fields.insert(
            "coverage".to_string(),
            serde_json::json!({"covered_event_seq": 7}),
        );
        fields.insert("session_id".to_string(), serde_json::json!("not-the-id"));
        fields.insert("detached".to_string(), serde_json::json!(false));
        let printed = detach_coordinates_json("ses_01JD8Z", &fields);
        assert_eq!(
            printed.lines().count(),
            1,
            "one line, one document: {printed}"
        );
        let payload: serde_json::Value = serde_json::from_str(&printed).expect("one JSON document");
        assert_eq!(
            payload["seededFrom"]["parentSessionId"], "parent-1",
            "{payload}"
        );
        assert_eq!(payload["coverage"]["covered_event_seq"], 7, "{payload}");
        assert_eq!(
            payload["session_id"], "ses_01JD8Z",
            "a launch field does not replace a declared one: {payload}"
        );
        assert_eq!(payload["detached"], true, "{payload}");
        assert!(payload["follow_up"]["stop"].is_string(), "{payload}");
        let mut keys: Vec<&String> = payload.as_object().expect("an object").keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "coverage",
                "detached",
                "follow_up",
                "seededFrom",
                "session_id"
            ],
            "{payload}"
        );
    }

    /// Helper: create default `CommonAgentFlags` for testing.
    /// `args` after `AgentStartArgs::run`'s first step: its sandbox resolved
    /// (against no configuration layers).
    fn launched(mut args: AgentStartArgs) -> AgentStartArgs {
        args.sandbox_config = Some(std::sync::Arc::new(Default::default()));
        args.resolve_sandbox(&[]).expect("the sandbox resolves");
        args
    }

    fn default_flags() -> CommonAgentFlags {
        CommonAgentFlags {
            model: None,
            supervised: false,
            manager_feed: None,
            grok_model: None,
            muse_model: None,
            zcode_model: None,
            minimax_code_model: None,
            executor: None,
            requires: Vec::new(),
            server: None,
            cloud: false,
            acp: false,
            sandbox_selection: Default::default(),
            sandbox_overrides: Default::default(),
            mcp_config: None,
            account: None,
            account_hint: None,
            accounts_strategy: None,
            llm_api: None,
            llm_api_key: None,
            non_interactive: false,
            branch: None,
            role: None,
            labels: Vec::new(),
            prompt_snapshot: None,
            cwd: None,
            collect_output_files: Vec::new(),
            resume_session_file: None,
            resume_recover_cwd: None,
            web: false,
            desktop: None,
            browser: None,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            llm_api_proxy_url: None,
            wait_out_session_limit_up_to: None,
            vm_orchestrator: "auto".to_string(),
            vm_guest_os: "auto".to_string(),
            vm_name: None,
            allow_desktop_sharing: false,
            use_desktop_skill: false,
            working_copy: ah_fs_snapshots::WorkingCopyMode::InPlace,
            fs_snapshots: FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            show_agent_config: false,
            from_snapshot: None,
            starting_point: None,
            task_executor: TaskExecutorEngine::Native,
            auto_answer: None,
            auto_answer_timing: None,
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
            priority: None,
            description: None,
            name: None,
            replace: false,
            native_bypass: NativeSandboxBypassFlags::default(),
            resolved_sandbox: None,
            allowed_tools: None,
            read_only_workspace: false,
            mount_ro: Vec::new(),
            data_sources: Vec::new(),
            completion_criteria: None,
        }
    }

    /// AQ6: `ah claude --data-source browser-profile:<name>` reaches the
    /// launch's grant, as `ah agent start --data-source` does.
    #[test]
    #[serial_test::parallel(env)]
    fn a_data_source_grant_reaches_the_launch() {
        let mut flags = default_flags();
        flags.data_sources = vec!["browser-profile:shop".to_string()];
        let args = flags.into_agent_start_args(AgentSoftware::Claude).expect("claude");
        assert_eq!(args.data_sources, vec!["browser-profile:shop".to_string()]);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn llm_api_builtin_alias_resolves() {
        let mut f = default_flags();
        f.llm_api = Some("ollama".to_string());
        f.resolve_llm_api_alias(&[]).unwrap();
        assert_eq!(f.llm_api.as_deref(), Some("http://localhost:11434/v1"));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn llm_api_unknown_alias_errors() {
        let mut f = default_flags();
        f.llm_api = Some("definitely-not-a-provider".to_string());
        assert!(f.resolve_llm_api_alias(&[]).is_err());
    }

    // -----------------------------------------------------------------------
    // MCP convenience flag tests
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn mcp_flags_default_produces_no_servers() {
        let flags = McpConvenienceFlags::default();
        assert!(flags.to_mcp_servers().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn acp_mode_gemini_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        let result = flags.into_agent_start_args(AgentSoftware::Gemini);
        assert!(result.is_err(), "Expected an error for Gemini ACP mode");
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn acp_mode_grok_produces_acp_agent() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags.into_agent_start_args(AgentSoftware::Grok).expect("Grok supports ACP");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert!(args.acp_agent_cmd.is_some());
        assert_eq!(args.acp_agent_cmd.as_deref(), Some("grok agent stdio"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn grok_model_flag_overrides_generic_model() {
        let mut flags = default_flags();
        flags.model = Some("generic-model".to_string());
        flags.grok_model = Some("grok-composer-2.5-fast".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Grok).unwrap();
        assert_eq!(args.grok_model.as_deref(), Some("grok-composer-2.5-fast"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn muse_model_flag_overrides_generic_model() {
        let mut flags = default_flags();
        flags.model = Some("generic-model".to_string());
        flags.muse_model = Some("muse-invented-model".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Muse).unwrap();
        assert_eq!(args.agent, AgentSoftware::Muse);
        assert_eq!(args.muse_model.as_deref(), Some("muse-invented-model"));
        assert_eq!(args.model.as_deref(), Some("generic-model"));
    }

    /// Muse has no ACP endpoint (MSP instead), so `ah muse --acp` is refused
    /// with the list of agents that have one rather than launching something
    /// else.
    #[test]
    #[serial_test::parallel(env)]
    fn acp_mode_muse_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        let error = flags
            .into_agent_start_args(AgentSoftware::Muse)
            .err()
            .expect("ah muse --acp must be refused")
            .to_string();
        assert!(
            error.contains("--acp is not supported for Muse Code"),
            "unexpected refusal: {error}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn minimax_code_model_flag_overrides_generic_model() {
        let mut flags = default_flags();
        flags.model = Some("generic-model".to_string());
        flags.minimax_code_model = Some("minimax/MiniMax-M3.1".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::MinimaxCode).unwrap();
        assert_eq!(args.agent, AgentSoftware::MinimaxCode);
        assert_eq!(
            args.minimax_code_model.as_deref(),
            Some("minimax/MiniMax-M3.1")
        );
        assert_eq!(args.model.as_deref(), Some("generic-model"));
        assert!(
            launched(args.clone()).sandboxed(),
            "ah minimax-code: sandbox on by default"
        );
    }

    /// MiniMax Code serves ACP (`mcode acp`), so `ah minimax-code --acp`
    /// wraps it in the ACP client instead of refusing.
    #[test]
    #[serial_test::parallel(env)]
    fn acp_mode_minimax_code_wraps_mcode_acp() {
        let mut flags = default_flags();
        flags.acp = true;
        let args = flags
            .into_agent_start_args(AgentSoftware::MinimaxCode)
            .expect("ah minimax-code --acp is supported");
        assert_eq!(args.agent, AgentSoftware::Acp);
        assert_eq!(args.acp_agent_cmd.as_deref(), Some("mcode acp"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launcher_muse_sandbox_on_by_default() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Muse).unwrap();
        assert!(
            launched(args.clone()).sandboxed(),
            "ah muse inherits launcher semantics: sandbox on by default"
        );
        assert_eq!(launched(args.clone()).sandbox_kind().as_str(), "local");
    }

    /// ZCode campaign M6: `--zcode-model` beats `--model` for `ah zcode`.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_model_flag_overrides_generic_model() {
        let mut flags = default_flags();
        flags.model = Some("generic-model".to_string());
        flags.zcode_model = Some("glm-invented-model".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Zcode).unwrap();
        assert_eq!(args.agent, AgentSoftware::Zcode);
        assert_eq!(args.zcode_model.as_deref(), Some("glm-invented-model"));
        assert_eq!(args.model.as_deref(), Some("generic-model"));
    }

    /// ZCode removed its `acp` command, so `ah zcode --acp` is refused rather
    /// than launching something else.
    #[test]
    #[serial_test::parallel(env)]
    fn acp_mode_zcode_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        let error = flags
            .into_agent_start_args(AgentSoftware::Zcode)
            .err()
            .expect("ah zcode --acp must be refused")
            .to_string();
        assert!(
            error.contains("--acp is not supported for ZCode (Z.ai)"),
            "unexpected refusal: {error}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launcher_zcode_sandbox_on_by_default() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Zcode).unwrap();
        assert!(
            launched(args.clone()).sandboxed(),
            "ah zcode inherits launcher semantics: sandbox on by default"
        );
        assert_eq!(launched(args.clone()).sandbox_kind().as_str(), "local");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn acp_mode_amp_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        assert!(flags.into_agent_start_args(AgentSoftware::Amp).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn acp_mode_cursor_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        assert!(flags.into_agent_start_args(AgentSoftware::CursorCli).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn acp_mode_qwen_returns_error() {
        let mut flags = default_flags();
        flags.acp = true;
        assert!(flags.into_agent_start_args(AgentSoftware::Qwen).is_err());
    }

    // -----------------------------------------------------------------------
    // Cloud mode tests
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_flag_maps_codex_to_cloud_codex() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudCodex);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_flag_maps_copilot_to_cloud_copilot() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::Copilot).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudCopilot);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_flag_maps_cursor_to_cloud_cursor() {
        let mut flags = default_flags();
        flags.cloud = true;
        let args = flags.into_agent_start_args(AgentSoftware::CursorCli).unwrap();
        assert_eq!(args.agent, AgentSoftware::CloudCursor);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_flag_errors_for_gemini() {
        // Gemini has no cloud variant: the one it had was retired with the
        // service (specs/Cloud-Environments.md, CENV-AREQ6).
        let mut flags = default_flags();
        flags.cloud = true;
        let Err(err) = flags.into_agent_start_args(AgentSoftware::Gemini) else {
            panic!("--cloud on Gemini was accepted");
        };
        let err = err.to_string();
        assert!(err.contains("--cloud is not supported for"), "{err}");
        assert!(err.ends_with("Codex, Copilot, Cursor"), "{err}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn cloud_flag_errors_for_unsupported_agent() {
        let mut flags = default_flags();
        flags.cloud = true;
        assert!(flags.into_agent_start_args(AgentSoftware::Goose).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn sandbox_enabled_by_default() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            launched(args.clone()).sandboxed(),
            "Sandbox should be enabled by default"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launcher_grok_sandbox_on_by_default() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Grok).unwrap();

        assert!(
            launched(args.clone()).sandboxed(),
            "ah grok should inherit launcher semantics with sandbox enabled by default"
        );
        assert_eq!(
            launched(args.clone()).sandbox_kind().as_str(),
            "local",
            "ah grok should default to the local sandbox profile"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_disabled_with_no_sandbox_flag() {
        let mut flags = default_flags();
        flags.sandbox_selection.no_sandbox = true;
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            !launched(args.clone()).sandboxed(),
            "Sandbox should be disabled when --no-sandbox is set"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_disabled_when_native_sandbox_bypass_flag_is_passed() {
        use clap::Parser;

        #[derive(Parser, Debug)]
        struct Wrapper {
            #[command(flatten)]
            common: CommonAgentFlags,
            #[arg(last = true)]
            extra_args: Vec<String>,
        }

        // 1. Direct top-level native flag (e.g. `ah claude --dangerously-skip-permissions`)
        let parsed = Wrapper::parse_from(["ah-claude", "--dangerously-skip-permissions"]);
        assert!(parsed.common.disables_native_sandbox(AgentSoftware::Claude, &parsed.extra_args));
        let args = parsed.common.into_agent_start_args(AgentSoftware::Claude).unwrap();
        assert!(
            !launched(args.clone()).sandboxed(),
            "Agent Harbor sandbox must be disabled when --dangerously-skip-permissions is passed"
        );

        // 2. Native flag after `--` (e.g. `ah claude -- --dangerously-skip-permissions`)
        let parsed_after_dash =
            Wrapper::parse_from(["ah-claude", "--", "--dangerously-skip-permissions"]);
        assert!(
            parsed_after_dash
                .common
                .disables_native_sandbox(AgentSoftware::Claude, &parsed_after_dash.extra_args),
            "disables_native_sandbox should detect native bypass flags after `--`"
        );

        // 3. Codex `--yolo` after `--`
        let parsed_codex = Wrapper::parse_from(["ah-codex", "--", "--yolo"]);
        assert!(
            parsed_codex
                .common
                .disables_native_sandbox(AgentSoftware::Codex, &parsed_codex.extra_args),
            "disables_native_sandbox should detect --yolo for Codex"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn working_copy_defaults_to_in_place_and_upgrades_on_from_snapshot() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Claude).unwrap();
        assert_eq!(
            args.working_copy,
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            "direct launchers should default to in-place working copy for minimal impact"
        );

        let mut snap_flags = default_flags();
        snap_flags.from_snapshot = Some("snap-123".to_string());
        let snap_args = snap_flags.into_agent_start_args(AgentSoftware::Claude).unwrap();
        assert_eq!(
            snap_args.working_copy,
            ah_fs_snapshots::WorkingCopyMode::Isolated,
            "--from-snapshot should automatically upgrade InPlace working copy to Isolated"
        );
    }

    // -----------------------------------------------------------------------
    // Flag passthrough tests
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn allow_network_flag_propagated() {
        let mut flags = default_flags();
        flags.sandbox_overrides.allow_network = Some(true);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.sandbox_overrides.allow_network,
            Some(true),
            "allow_network should be propagated to AgentStartArgs"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn allow_containers_flag_propagated() {
        let mut flags = default_flags();
        flags.sandbox_overrides.allow_containers = Some(true);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.sandbox_overrides.allow_containers,
            Some(true),
            "allow_containers should be propagated to AgentStartArgs"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn allow_vms_flag_propagated() {
        let mut flags = default_flags();
        flags.sandbox_overrides.allow_vms = Some(false);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.sandbox_overrides.allow_vms,
            Some(false),
            "allow_vms should be propagated to AgentStartArgs"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn allow_kvm_flag_propagated() {
        let mut flags = default_flags();
        flags.sandbox_overrides.allow_kvm = Some(true);
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.sandbox_overrides.allow_kvm,
            Some(true),
            "allow_kvm should be propagated to AgentStartArgs"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_type_propagated() {
        let mut flags = default_flags();
        flags.sandbox_selection.sandbox_type = Some("vm".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(
            args.sandbox_selection.sandbox_type.as_deref(),
            Some("vm"),
            "sandbox_type should be propagated to AgentStartArgs"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::serial(env)]
    fn session_id_not_set_by_default() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::serial(env)]
    fn task_manager_socket_not_set_by_default() {
        let _env = crate::test_env::EnvSnapshot::take();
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn non_interactive_recording_is_headless() {
        let mut flags = default_flags();
        flags.non_interactive = true;

        assert!(
            flags.recording_headless(true),
            "--non-interactive direct launchers must not require a terminal viewer"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_viewer_recording_is_headless() {
        let mut flags = default_flags();
        flags.no_viewer = true;

        assert!(
            flags.recording_headless(true),
            "--no-viewer should keep recording headless"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn interactive_recording_keeps_viewer_by_default() {
        let flags = default_flags();

        assert!(
            !flags.recording_headless(true),
            "interactive launcher recording should keep the viewer by default"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn interactive_recording_without_a_terminal_is_headless() {
        let flags = default_flags();

        assert!(
            flags.recording_headless(false),
            "with no terminal to draw on (a detached child, cron) the viewer must fall back to headless"
        );
    }

    // -----------------------------------------------------------------------
    // Desktop and browser automation tests
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn desktop_flag_auto_default() {
        let mut flags = default_flags();
        flags.desktop = Some("auto".to_string());
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert_eq!(args.with_desktop.as_deref(), Some("auto"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_flag_none_when_not_set() {
        let flags = default_flags();
        let args = flags.into_agent_start_args(AgentSoftware::Codex).unwrap();
        assert!(
            args.with_desktop.is_none(),
            "desktop should be None when not set"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // -----------------------------------------------------------------------
    // `--with <connector>` and department presets (Department-SaaS-Connectors M1)
    // -----------------------------------------------------------------------

    /// Write `<store>/<name>/{extension.toml,SKILL.md}`: a real installed
    /// Extension with a skill (so it affects sessions) of the given category,
    /// `depends_on` list and, for a connector, the minimal valid
    /// `[connector_policy]`.
    fn write_installed_extension(
        store: &std::path::Path,
        name: &str,
        category: Option<&str>,
        depends_on: &[&str],
    ) {
        let dir = store.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let categories = category.map(|c| format!("categories = [\"{c}\"]\n")).unwrap_or_default();
        let depends = depends_on.iter().map(|d| format!("\"{d}\"")).collect::<Vec<_>>().join(", ");
        let policy = if category == Some("saas-connector") {
            format!(
                "\n[connector_policy]\ndepartment = \"finance\"\n\
                 allowed_egress_hosts = [\"api.{name}.example.com\"]\n\
                 read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\n",
                tool = name.replace('-', "_"),
            )
        } else {
            String::new()
        };
        // A preset only bundles; every other fixture carries a skill, which is
        // what makes it affect sessions (and so materialize).
        let skill = if category == Some("department-preset") {
            String::new()
        } else {
            "\n[[skills]]\npath = \"SKILL.md\"\n".to_string()
        };
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} fixture\"\n\
                 {categories}depends_on = [{depends}]\n{skill}{policy}"
            ),
        )
        .unwrap();
        if category != Some("department-preset") {
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\n---\n# {name}\n"),
            )
            .unwrap();
        }
    }

    /// The effective session set `ah <agent> --with …` would launch with,
    /// resolved by the real launch resolver over a real on-disk store.
    fn launch_extension_names(
        store: &std::path::Path,
        with: &[String],
        without: &[String],
    ) -> anyhow::Result<Vec<String>> {
        let store =
            crate::agent::extensions_launch::DirExtensionStore::new(vec![store.to_path_buf()]);
        let launch = crate::agent::extensions_launch::resolve_launch_enablement(
            &serde_json::json!({}),
            &[],
            &config_core::provenance::Provenance::default(),
            with,
            without,
            &store,
            &ah_extensions::RevocationList::empty(),
            &ah_extensions::InMemoryEntitlementSource::new(),
            Some("acme"),
            &|scope| scope.policy_tag().to_string(),
        )?;
        let mut names: Vec<String> =
            launch.resolved.iter().map(|resolved| resolved.reference.clone()).collect();
        names.sort();
        Ok(names)
    }

    /// `ah <agent> --with stripe-finance` and `--with finance-suite` put the
    /// connector, and for the preset its whole transitive `depends_on` set, into
    /// the session's effective Extension layer; `--with` is repeatable, an
    /// unknown name fails closed listing the known ones, and the same flag value
    /// reaches `ah agent start`.
    ///
    /// The eleven connectors and three presets are packaged by M4-M6, so the
    /// fixtures are real installed Extensions in a tempdir store, read by the
    /// real launch resolver (`resolve_launch_enablement`): no resolver or
    /// store is mocked.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cli_with_flag_expands_connector_and_department_preset_suites() {
        use clap::Parser;

        #[derive(Parser, Debug)]
        struct Wrapper {
            #[command(flatten)]
            common: CommonAgentFlags,
        }
        let parse = |argv: &[&str]| {
            let mut full = vec!["ah-claude"];
            full.extend_from_slice(argv);
            Wrapper::parse_from(full).common
        };

        let temp = tempfile::TempDir::new().unwrap();
        let store = temp.path();
        // Practices the presets enable, with a transitive dependency of their own.
        write_installed_extension(store, "spec-driven-development", None, &[]);
        write_installed_extension(
            store,
            "accounting-operations",
            None,
            &["spec-driven-development"],
        );
        write_installed_extension(store, "marketing-operations", None, &[]);
        // Finance.
        for connector in [
            "stripe-finance",
            "quickbooks-accounting",
            "mercury-brex-treasury",
        ] {
            write_installed_extension(
                store,
                connector,
                Some("saas-connector"),
                &["accounting-operations"],
            );
        }
        write_installed_extension(
            store,
            "finance-suite",
            Some("department-preset"),
            &[
                "stripe-finance",
                "quickbooks-accounting",
                "mercury-brex-treasury",
                "accounting-operations",
            ],
        );
        // Marketing and legal.
        for connector in [
            "hubspot-crm",
            "google-analytics-search-console",
            "cms-social-publisher",
        ] {
            write_installed_extension(store, connector, Some("saas-connector"), &[]);
        }
        write_installed_extension(
            store,
            "marketing-suite",
            Some("department-preset"),
            &[
                "hubspot-crm",
                "google-analytics-search-console",
                "cms-social-publisher",
                "marketing-operations",
            ],
        );
        for connector in [
            "docusign-pandadoc-legal",
            "google-workspace-docs",
            "notion-knowledge",
        ] {
            write_installed_extension(store, connector, Some("saas-connector"), &[]);
        }
        write_installed_extension(
            store,
            "legal-suite",
            Some("department-preset"),
            &[
                "docusign-pandadoc-legal",
                "google-workspace-docs",
                "notion-knowledge",
            ],
        );

        // `--with` is a repeatable flag on the launcher flags, and it is the
        // value `ah agent start` receives.
        let flags = parse(&[
            "--with",
            "stripe-finance",
            "--with",
            "mercury-brex-treasury",
        ]);
        assert_eq!(
            flags.with_extras,
            ["stripe-finance", "mercury-brex-treasury"]
        );
        let start_args = flags.into_agent_start_args(AgentSoftware::Claude).unwrap();
        assert_eq!(
            start_args.with_extras,
            ["stripe-finance", "mercury-brex-treasury"]
        );

        // A single connector: itself plus its transitive dependencies.
        let flags = parse(&["--with", "stripe-finance"]);
        assert_eq!(
            launch_extension_names(store, &flags.with_extras, &flags.without_extras).unwrap(),
            [
                "accounting-operations",
                "spec-driven-development",
                "stripe-finance"
            ]
        );

        // A preset: every connector it bundles and the practices beneath them.
        // (The preset itself carries nothing a session uses, so it is not
        // materialized; its members are.)
        let flags = parse(&["--with", "finance-suite"]);
        assert_eq!(
            launch_extension_names(store, &flags.with_extras, &flags.without_extras).unwrap(),
            [
                "accounting-operations",
                "mercury-brex-treasury",
                "quickbooks-accounting",
                "spec-driven-development",
                "stripe-finance",
            ]
        );
        let flags = parse(&["--with", "marketing-suite"]);
        assert_eq!(
            launch_extension_names(store, &flags.with_extras, &flags.without_extras).unwrap(),
            [
                "cms-social-publisher",
                "google-analytics-search-console",
                "hubspot-crm",
                "marketing-operations",
            ]
        );
        let flags = parse(&["--with", "legal-suite"]);
        assert_eq!(
            launch_extension_names(store, &flags.with_extras, &flags.without_extras).unwrap(),
            [
                "docusign-pandadoc-legal",
                "google-workspace-docs",
                "notion-knowledge"
            ]
        );

        // Presets and connectors combine, overlap once, and the order of the
        // flags does not change the effective set.
        let one = parse(&[
            "--with",
            "finance-suite",
            "--with",
            "legal-suite",
            "--with",
            "stripe-finance",
        ]);
        let other = parse(&[
            "--with",
            "stripe-finance",
            "--with",
            "legal-suite",
            "--with",
            "finance-suite",
        ]);
        let names = launch_extension_names(store, &one.with_extras, &[]).unwrap();
        assert_eq!(
            names,
            launch_extension_names(store, &other.with_extras, &[]).unwrap()
        );
        assert_eq!(
            names.iter().filter(|name| *name == "stripe-finance").count(),
            1
        );
        assert_eq!(names.len(), 5 + 3, "{names:?}");

        // `--without` still wins over an expanded member.
        let flags = parse(&[
            "--with",
            "finance-suite",
            "--without",
            "mercury-brex-treasury",
        ]);
        assert_eq!(
            launch_extension_names(store, &flags.with_extras, &flags.without_extras).unwrap(),
            [
                "accounting-operations",
                "quickbooks-accounting",
                "spec-driven-development",
                "stripe-finance",
            ]
        );

        // Unknown names fail closed and list what exists.
        let flags = parse(&["--with", "stripe-finanse"]);
        let error = launch_extension_names(store, &flags.with_extras, &[]).unwrap_err().to_string();
        assert!(error.contains("--with stripe-finanse"), "{error}");
        assert!(error.contains("known Extensions:"), "{error}");
        assert!(
            error.contains("stripe-finance") && error.contains("finance-suite"),
            "{error}"
        );
        assert!(error.contains("fail-closed"), "{error}");
        // A preset whose member is not installed is refused, naming both.
        std::fs::remove_dir_all(store.join("notion-knowledge")).unwrap();
        let flags = parse(&["--with", "legal-suite"]);
        let error = launch_extension_names(store, &flags.with_extras, &[]).unwrap_err().to_string();
        assert!(
            error.contains("'legal-suite' depends on 'notion-knowledge'"),
            "{error}"
        );

        // An ordinary Extension is not expanded: its unmet dependency is still
        // the final enablement step's refusal.
        write_installed_extension(store, "needs-helper", None, &["absent-helper"]);
        let flags = parse(&["--with", "needs-helper"]);
        let error = launch_extension_names(store, &flags.with_extras, &[]).unwrap_err();
        assert!(
            error
                .downcast_ref::<crate::agent::extensions_launch::FinalStepRefusal>()
                .is_some(),
            "{error:#}"
        );
    }

    // -----------------------------------------------------------------------
    // The recorded launch of a session runs on this machine (FM25 S5)
    // -----------------------------------------------------------------------

    /// The environment of the launch a task-manager recorder started for its
    /// session (`ah agent record --task-manager-socket … --session-id … --
    /// ah claude --no-record …`), inside a Manager session that FM23 gave
    /// `AH_API_BASE_URL`.
    fn recorded_launch_env(
        api_base_url: Option<&'static str>,
        task_manager_socket: Option<&'static str>,
        session_id: Option<&'static str>,
    ) -> impl Fn(&str) -> Option<String> {
        move |key| {
            match key {
                "AH_API_BASE_URL" => api_base_url,
                "AH_TASK_MANAGER_SOCKET" => task_manager_socket,
                "AH_SESSION_ID" => session_id,
                _ => None,
            }
            .map(str::to_string)
        }
    }

    /// The recorded launch of a session (`--no-record`, under a recorder that
    /// reports the session to a task manager) runs here: the ambient
    /// `AH_API_BASE_URL` is the session's credential for its agent's `ah`
    /// commands, not a target for the launch. Revert check: without the pin
    /// the launch selects the server and creates a second session there
    /// (issue 2026-12-05-a-managers-session-on-a-server-relaunches-its-agent-
    /// as-a-new-session-on-that-server).
    #[test]
    #[serial_test::parallel(env)]
    fn the_recorded_launch_of_a_session_ignores_the_ambient_server() {
        let env = recorded_launch_env(
            Some("http://hub.example:8080"),
            Some("/run/ah/tm.sock"),
            Some("session-1"),
        );
        assert!(recorded_session_launch_in(true, &env));
        assert_eq!(launch_server_target_in(true, None, &env), None);
        // `--server` on the command line is still a target: neither a recorder
        // nor the executor passes one, so only a caller who asked for it does.
        assert_eq!(
            launch_server_target_in(true, Some("hub"), &env).as_deref(),
            Some("hub")
        );
    }

    /// FM-AREQ52 guard: the Manager's agent starts a worker with `ah claude
    /// --label ah.conversation=<id>` (no `--no-record`), which must stay a
    /// server launch through the ambient `AH_API_BASE_URL`, whatever recorder
    /// variables reach it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_without_no_record_keeps_the_ambient_server() {
        let env = recorded_launch_env(
            Some("http://hub.example:8080"),
            Some("/run/ah/tm.sock"),
            Some("session-1"),
        );
        assert!(!recorded_session_launch_in(false, &env));
        assert_eq!(
            launch_server_target_in(false, None, &env).as_deref(),
            Some("http://hub.example:8080")
        );
        // `--api-base-url` / `AH_API_BASE_URL` still wins over `--server`.
        assert_eq!(
            launch_server_target_in(false, Some("other"), &env).as_deref(),
            Some("http://hub.example:8080")
        );
    }

    /// A `--no-record` the caller typed (`ah session new --no-record
    /// --executor …`, as `executor_discovery` launches) is not a recorded
    /// launch: without a recorder's task-manager socket and session id it
    /// keeps the ambient server, and so does one with only half of them.
    #[test]
    #[serial_test::parallel(env)]
    fn a_typed_no_record_keeps_the_ambient_server() {
        for env in [
            recorded_launch_env(Some("http://hub.example:8080"), None, None),
            recorded_launch_env(
                Some("http://hub.example:8080"),
                Some("/run/ah/tm.sock"),
                None,
            ),
            recorded_launch_env(Some("http://hub.example:8080"), None, Some("session-1")),
            recorded_launch_env(Some("http://hub.example:8080"), Some(""), Some("session-1")),
            recorded_launch_env(
                Some("http://hub.example:8080"),
                Some("/run/ah/tm.sock"),
                Some(" "),
            ),
        ] {
            assert!(!recorded_session_launch_in(true, &env));
            assert_eq!(
                launch_server_target_in(true, None, &env).as_deref(),
                Some("http://hub.example:8080")
            );
        }
    }

    /// The launcher and the in-process `ah agent start` it runs decide alike
    /// from the real process environment: a recorded launch is local in both
    /// ([`CommonAgentFlags::server_target`],
    /// [`AgentStartArgs::direct_remote_base_url`]), and the same launch
    /// without `--no-record` is a server launch in both.
    #[test]
    #[serial_test::serial(env)]
    fn the_launcher_and_its_agent_start_agree_on_a_recorded_launch() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::set_var("AH_API_BASE_URL", "http://hub.example:8080");
        std::env::set_var("AH_TASK_MANAGER_SOCKET", "/run/ah/tm.sock");
        std::env::set_var("AH_SESSION_ID", "session-1");

        let mut recorded = default_flags();
        recorded.no_record = true;
        assert_eq!(recorded.server_target(), None);
        assert!(!recorded.passthrough_route().remote);
        let args = recorded.into_agent_start_args(AgentSoftware::Claude).expect("claude");
        assert_eq!(args.direct_remote_base_url(), None);

        let plain = default_flags();
        assert_eq!(
            plain.server_target().as_deref(),
            Some("http://hub.example:8080")
        );
        let args = plain.into_agent_start_args(AgentSoftware::Claude).expect("claude");
        assert_eq!(
            args.direct_remote_base_url().as_deref(),
            Some("http://hub.example:8080")
        );
    }
}
