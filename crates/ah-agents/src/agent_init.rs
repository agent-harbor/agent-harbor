// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Common agent initialization logic
//!
//! This module provides shared initialization functionality for ACP agents,
//! handling the common pattern of spawning a subprocess, setting up stdin/stdout
//! framing, sending the initialize request, and reading the initialize response.
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::agent_init::{AgentInitConfig, spawn_and_initialize};
//! use ah_domain_types::AcpLaunchCommand;
//!
//! let command = AcpLaunchCommand::from_command_string("mock-agent")?;
//! let config = AgentInitConfig::new()
//!     .protocol_version(1)
//!     .client_capabilities(json!({
//!         "fs": {"readTextFile": true, "writeTextFile": true},
//!         "terminal": true
//!     }));
//!
//! let result = spawn_and_initialize(&command, &config).await?;
//! // Use result.stdin_writer, result.stdout_reader, result.child, and read
//! // what the agent supports from result.agent_capabilities.
//! ```
//!
//! # Client capabilities versus agent capabilities
//!
//! ACP splits capabilities by who has them
//! (<https://agentclientprotocol.com/protocol/initialization>). The client
//! advertises only what *it* serves to the agent: `fs` and `terminal` (plus
//! `_meta`). `loadSession`, `promptCapabilities`, `mcpCapabilities` and
//! `sessionCapabilities` are **agent** capabilities; the agent returns them in
//! the `initialize` response's `agentCapabilities`, and
//! [`AcpAgentCapabilities`] is where this crate reads them. Sending them inside
//! `clientCapabilities` controls nothing (the schema ignores unknown fields), so
//! the builders here never do.

use anyhow::{Context, Result};
use futures::StreamExt;
use serde_json::Value;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::debug;

use ah_domain_types::AcpLaunchCommand;

/// Configuration for agent initialization.
///
/// This struct holds the parameters needed for the ACP initialize request.
/// Use the builder pattern to configure the initialization:
///
/// ```rust,ignore
/// let config = AgentInitConfig::new()
///     .protocol_version(1)
///     .client_capabilities(json!({"terminal": true}));
/// ```
#[derive(Debug, Clone)]
pub struct AgentInitConfig {
    /// Protocol version to use (typically 1)
    pub protocol_version: u32,

    /// Client capabilities object (JSON).
    ///
    /// Only the capabilities the **client** serves belong here: `fs`
    /// (`readTextFile` / `writeTextFile`), `terminal` and `_meta`
    /// (`ClientCapabilities` in the ACP schema). `loadSession`,
    /// `promptCapabilities`, `mcpCapabilities` and `sessionCapabilities` are
    /// agent capabilities: read them from
    /// [`AgentInitResult::agent_capabilities`] instead of sending them.
    pub client_capabilities: Value,

    /// Optional request ID for the initialize request (defaults to 99999)
    /// Some callers may want to use a specific ID for tracking purposes
    pub request_id: Option<i64>,

    /// Optional environment variables to pass to the agent subprocess.
    /// Used for command tracing and other platform integrations.
    pub env_vars: Vec<(String, String)>,

    /// Variables the agent subprocess must not inherit from this process,
    /// removed after [`Self::env_vars`] are applied. A launch that selected an
    /// account removes every other spelling of the account's credential here,
    /// so an ambient credential cannot displace it (`specs/ACP.md`
    /// § "Credentials").
    pub env_remove: Vec<String>,

    /// Optional working directory for the agent subprocess.
    ///
    /// When set, the agent subprocess will be spawned with this directory
    /// as its current working directory. This is particularly important for
    /// `in_place` working copy mode where the REST client specifies the workspace
    /// directory and the agent needs to operate within it.
    ///
    /// For other working copy modes (git_worktree, overlay, snapshot), the server
    /// provisions the workspace and this field may be set to the provisioned path.
    pub working_dir: Option<std::path::PathBuf>,

    /// The executable that serves the agent group's watchdog
    /// ([`crate::agent_process_group::watchdog`]), when the agent's group is
    /// to be retired even if this process is killed. `None` (the default)
    /// starts no watchdog. Unix only; ignored elsewhere.
    pub group_watchdog: Option<std::path::PathBuf>,
}

impl AgentInitConfig {
    /// Create a new configuration with default values.
    ///
    /// Default configuration:
    /// - Protocol version: 1
    /// - Client capabilities: `fs` read/write and `terminal`
    /// - Request ID: 99999
    /// - Environment variables: empty
    pub fn new() -> Self {
        Self {
            protocol_version: 1,
            client_capabilities: serde_json::json!({
                // Advertise terminal + fs capabilities so ACP agents (codex-acp,
                // claude-agent-acp, …) DELEGATE command execution and file writes
                // to us via `terminal/create` / `fs/{read,write}_text_file` rather
                // than self-exec'ing. Our client serves these methods
                // (crates/ah-agents/src/acp_session.rs) and — when
                // AH_REMOTE_COMMAND_EXEC_SOCKET is set — forwards them to the
                // remote command-exec service. Schema keys per
                // vendor/agent-client-protocol-schema/rust/client.rs:502-530
                // (ClientCapabilities: `fs.readTextFile`, `fs.writeTextFile`,
                // `terminal`).
                "fs": {"readTextFile": true, "writeTextFile": true},
                "terminal": true
            }),
            request_id: None,
            env_vars: Vec::new(),
            env_remove: Vec::new(),
            working_dir: None,
            group_watchdog: None,
        }
    }

    /// Set the protocol version.
    pub fn protocol_version(mut self, version: u32) -> Self {
        self.protocol_version = version;
        self
    }

    /// Set the client capabilities object.
    pub fn client_capabilities(mut self, capabilities: Value) -> Self {
        self.client_capabilities = capabilities;
        self
    }

    /// Set a custom request ID for the initialize request.
    pub fn request_id(mut self, id: i64) -> Self {
        self.request_id = Some(id);
        self
    }

    /// Set environment variables to pass to the agent subprocess.
    pub fn env_vars(mut self, vars: Vec<(String, String)>) -> Self {
        self.env_vars = vars;
        self
    }

    /// Set the variables the agent subprocess must not inherit
    /// ([`Self::env_remove`]).
    pub fn env_remove(mut self, names: Vec<String>) -> Self {
        self.env_remove = names;
        self
    }

    /// Set the working directory for the agent subprocess.
    ///
    /// When set, the agent subprocess will be spawned with this directory
    /// as its current working directory. This ensures that file operations
    /// with relative paths (like `.fs_test_marker`) are resolved correctly.
    pub fn working_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }
}

impl AgentInitConfig {
    /// Start a group watchdog from `program` beside the agent
    /// ([`Self::group_watchdog`]).
    pub fn group_watchdog(mut self, program: impl Into<std::path::PathBuf>) -> Self {
        self.group_watchdog = Some(program.into());
        self
    }
}

impl Default for AgentInitConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of agent initialization.
///
/// This struct contains everything needed to continue interacting with the
/// spawned agent process after initialization completes.
pub struct AgentInitResult {
    /// Framed stdin writer for sending JSON-RPC messages to the agent
    pub stdin_writer: FramedWrite<ChildStdin, LinesCodec>,

    /// Framed stdout reader for receiving JSON-RPC messages from the agent
    pub stdout_reader: FramedRead<ChildStdout, LinesCodec>,

    /// The agent subprocess handle
    pub child: Child,

    /// The agent's process group, registered for retirement when this
    /// process is told to terminate
    /// ([`crate::agent_process_group`]). Dropping it only unregisters the
    /// group; keep it for as long as the agent is owned.
    #[cfg(unix)]
    pub process_group: crate::agent_process_group::ProcessGroupRegistration,

    /// The armed watchdog of the agent's group, when
    /// [`AgentInitConfig::group_watchdog`] asked for one. Dropping it retires
    /// the group.
    #[cfg(unix)]
    pub group_watchdog: Option<crate::agent_process_group::watchdog::GroupWatchdog>,

    /// The parsed initialize response (as JSON)
    /// This contains the agent's capabilities and protocol version
    pub init_response: Value,

    /// The agent's own capabilities, read from the response's
    /// `agentCapabilities`.
    pub agent_capabilities: AcpAgentCapabilities,
}

/// How to start the ACP agent `command`: the program, the `argv[0]` to give
/// it (`None`: the program as given), and the arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentLaunch {
    program: std::path::PathBuf,
    argv0: Option<String>,
    args: Vec<String>,
}

/// How to start the ACP agent `command`, given the environment it gets
/// (`env_vars` over what it inherits, whose `DYLD_INSERT_LIBRARIES` is
/// `inherited_injection`): a `#!/usr/bin/env NAME` agent that is to load the
/// command-trace shim starts as `env` would start it — the interpreter `env`
/// would find, with `argv[0]` `NAME` (`crate::env_script_launch`) — because
/// `/usr/bin/env` cannot take the shim (dyld would terminate it, or drop the
/// shim), so the agent would run untraced, or not at all, even when this
/// process does not load the shim and so cannot rewrite the exec itself.
/// Otherwise `command` as given.
fn agent_launch_command(
    command: &AcpLaunchCommand,
    env_vars: &[(String, String)],
    inherited_injection: Option<&std::ffi::OsStr>,
) -> AgentLaunch {
    let explicit = env_vars
        .iter()
        .find(|(key, _)| key == "DYLD_INSERT_LIBRARIES")
        .map(|(_, value)| !value.is_empty());
    let traced =
        explicit.unwrap_or_else(|| inherited_injection.is_some_and(|value| !value.is_empty()));
    let child_path = env_vars
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| std::ffi::OsString::from(value));
    traced
        .then(|| {
            crate::env_script_launch(
                &command.binary.to_string_lossy(),
                &command.args,
                child_path.as_deref(),
            )
        })
        .flatten()
        .map_or_else(
            || AgentLaunch {
                program: command.binary.clone(),
                argv0: None,
                args: command.args.clone(),
            },
            |launch| AgentLaunch {
                program: std::path::PathBuf::from(launch.interpreter),
                argv0: Some(launch.argv0),
                args: launch.args,
            },
        )
}

/// An ACP command that runs what Agent Harbor takes for Cursor CLI
/// (`cursor-agent`, directly or through an npm package runner) starts only
/// when that program answers as Cursor CLI
/// ([`crate::cursor_identity::ensure_program_is_cursor_cli`]), found on the
/// `PATH` and in the working directory it is started with (the last `PATH`
/// set, as the spawn's environment has it), before it is handed the
/// session's environment. The ACP spawns
/// below call it, and so does anything else that starts an ACP command
/// outside them (the model probes of `ah agent models` and of the access
/// point, and the access point's account selection for an adapter,
/// `launch_credentials::select_for_adapter`, first of all).
///
/// Returns the command to start: for Cursor CLI, the program that answered
/// in the place of the one named, so that the spawn does not look the name
/// up again; any other command as given.
pub async fn refuse_another_program_named_cursor_agent(
    command: &AcpLaunchCommand,
    config: &AgentInitConfig,
) -> Result<AcpLaunchCommand> {
    let child_path = config
        .env_vars
        .iter()
        .rev()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| std::ffi::OsStr::new(value.as_str()));
    let context = crate::cursor_identity::ProbeContext {
        path: child_path,
        working_dir: config.working_dir.as_deref(),
        env_remove: &config.env_remove,
        wrapper: &[],
    };
    let answered =
        crate::cursor_identity::ensure_acp_command_is_cursor_cli(command, &context).await?;
    Ok(match answered {
        Some(program) => AcpLaunchCommand {
            binary: std::path::PathBuf::from(program),
            args: command.args.clone(),
        },
        None => command.clone(),
    })
}

/// Run the agent with this process's stdin and stdout as its own, and wait
/// for it to exit: the ACP stream passes straight between this process's
/// parent and the agent, with no client in between (`ah tui acp-client
/// --stdio-bridge`, under `ah agent start --acp-stdio`). The agent is
/// launched as [`spawn_and_initialize`] launches it (environment, working
/// directory, process group), and its group is retired once it exits, so a
/// helper it left behind does not outlive it. With
/// [`AgentInitConfig::group_watchdog`] the group is retired even when this
/// process is killed and runs no code (`specs/ACP.md` § "Adapter Process
/// Lifetime").
pub async fn run_agent_with_inherited_stdio(
    command: &AcpLaunchCommand,
    config: &AgentInitConfig,
) -> Result<std::process::ExitStatus> {
    let command = &refuse_another_program_named_cursor_agent(command, config).await?;
    let mut cmd = build_agent_command(command, config);
    cmd.stdin(std::process::Stdio::inherit()).stdout(std::process::Stdio::inherit());
    #[cfg(unix)]
    let spawned = crate::agent_process_group::global().spawn(&mut cmd);
    #[cfg(not(unix))]
    let spawned = cmd.spawn();
    let spawned = spawned.with_context(|| {
        format!(
            "Failed to spawn agent process: {}",
            command.to_command_string()
        )
    })?;
    #[cfg(unix)]
    let (mut child, process_group) = spawned;
    #[cfg(not(unix))]
    let mut child = spawned;
    // With nothing to overlap it with, the watchdog is armed at once: the
    // agent runs unwatched only for the watchdog's own start-up. Held until
    // the agent exits, it retires the group if this process is killed first
    // (the bridge's caller stopping it with `SIGKILL`, say), helpers of the
    // agent's included.
    #[cfg(unix)]
    let mut group_watchdog = start_group_watchdog(command, config, &process_group).await?;
    #[cfg(unix)]
    arm_group_watchdog(command, group_watchdog.as_mut(), &process_group).await?;
    let status = child.wait().await.context("Failed to wait for the agent process")?;
    #[cfg(unix)]
    process_group.retire(crate::agent_process_group::TERMINATION_GRACE).await;
    #[cfg(unix)]
    drop(group_watchdog);
    Ok(status)
}

/// Start the agent group's watchdog when `config` asks for one
/// ([`AgentInitConfig::group_watchdog`]), right after the agent was spawned
/// into `process_group`. On failure the group is retired, since the agent
/// must not run unwatched, and the error names the agent.
#[cfg(unix)]
async fn start_group_watchdog(
    command: &AcpLaunchCommand,
    config: &AgentInitConfig,
    process_group: &crate::agent_process_group::ProcessGroupRegistration,
) -> Result<Option<crate::agent_process_group::watchdog::GroupWatchdog>> {
    let Some(program) = &config.group_watchdog else {
        return Ok(None);
    };
    // SAFETY: a PID query.
    if !group_watchdog_serves(unsafe { libc::getpid() }) {
        tracing::debug!(
            "this process is its PID namespace's init: the kernel ends the agent's group with \
             it, so no group watchdog is started"
        );
        return Ok(None);
    }
    match crate::agent_process_group::watchdog::GroupWatchdog::spawn(program, process_group) {
        Ok(watchdog) => Ok(Some(watchdog)),
        Err(error) => {
            process_group.retire(crate::agent_process_group::TERMINATION_GRACE).await;
            Err(anyhow::Error::new(error).context(format!(
                "start the group watchdog of agent {}",
                command.to_command_string()
            )))
        }
    }
}

/// Whether a group watchdog can and need watch an owner whose PID is `owner`.
/// Not when the owner is PID 1, the init of its PID namespace (the local
/// sandbox runs `ah tui acp-client --stdio-bridge` as one): the watchdog
/// takes reparenting to PID 1 as its owner's death, so it refuses such an
/// owner, and it is not needed, since the kernel kills every process of a
/// PID namespace when its init exits (`pid_namespaces(7)`,
/// <https://man7.org/linux/man-pages/man7/pid_namespaces.7.html>).
#[cfg(unix)]
fn group_watchdog_serves(owner: libc::pid_t) -> bool {
    owner > 1
}

/// Wait for a started watchdog to report itself armed
/// ([`crate::agent_process_group::watchdog::ARM_TIMEOUT`]); on failure the
/// agent's group is retired, as in [`start_group_watchdog`].
#[cfg(unix)]
async fn arm_group_watchdog(
    command: &AcpLaunchCommand,
    watchdog: Option<&mut crate::agent_process_group::watchdog::GroupWatchdog>,
    process_group: &crate::agent_process_group::ProcessGroupRegistration,
) -> Result<()> {
    let Some(watchdog) = watchdog else {
        return Ok(());
    };
    if let Err(error) = watchdog.armed(crate::agent_process_group::watchdog::ARM_TIMEOUT).await {
        process_group.retire(crate::agent_process_group::TERMINATION_GRACE).await;
        return Err(anyhow::Error::new(error).context(format!(
            "arm the group watchdog of agent {}",
            command.to_command_string()
        )));
    }
    Ok(())
}

/// The agent's command as [`spawn_and_initialize`] launches it, not yet
/// spawned: its launch command, the environment `config` gives it with the
/// control-plane keys and the command-trace skip-guard removed, its working
/// directory, and piped stdin and stdout with stderr inherited. A caller
/// that hands the agent's stdio on instead (`ah tui acp-client
/// --stdio-bridge`) replaces the stdio, and spawns it in the agent process
/// group as [`spawn_and_initialize`] does.
pub fn build_agent_command(command: &AcpLaunchCommand, config: &AgentInitConfig) -> Command {
    let inherited_injection = std::env::var_os("DYLD_INSERT_LIBRARIES");
    let launch = agent_launch_command(command, &config.env_vars, inherited_injection.as_deref());

    // Spawn the agent subprocess with piped stdin/stdout
    let mut cmd = Command::new(&launch.program);
    // Started by a server (the access point's model discovery at start-up, a
    // session), the agent is the server's child: it gets none of the server's
    // secrets (`ah_proc_contain::server_secrets`). The launch's own variables
    // are set after the scrub, so what it hands the agent explicitly wins.
    ah_proc_contain::server_secrets::scrub_tokio(&mut cmd);
    #[cfg(unix)]
    if let Some(argv0) = &launch.argv0 {
        use std::os::unix::process::CommandExt as _;
        cmd.as_std_mut().arg0(argv0);
    }
    cmd.args(&launch.args).envs(config.env_vars.iter().cloned());
    for name in &config.env_remove {
        cmd.env_remove(name);
    }
    cmd
        // The command-trace passthrough skip-guard (`AH_CMDTRACE_SKIP_REWRITE`)
        // may be set on THIS wrapper process (`ah tui acp-client`) so the shim
        // does not rewrite/consume the one-shot passthrough on OUR launch of the
        // agent. It must NOT be inherited by the agent itself: the agent's own
        // launched commands DO need to be rewritten (so they forward to the
        // remote command-exec service over SSH-Remote-Sessions). Strip it here so
        // the agent process starts with passthrough still armed.
        // @spec specs/SSH-Remote-Sessions.md §4.5
        .env_remove("AH_CMDTRACE_SKIP_REWRITE")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);

    // The ACP client deliberately retains its OWN control-plane environment
    // (daemon discovery, task-manager sockets, `AH_HOME`) — it is the trusted
    // recorder side. The vendor agent is not. Filtering `config.env_vars` in the
    // caller only removes the EXPLICIT vector; anything present in this
    // process's environment would still be INHERITED by the child. Strip the
    // control-plane keys here, at the actual vendor spawn and AFTER `.envs(...)`,
    // so neither vector survives. On Windows the `Command` environment map is
    // case-insensitive, so this also removes case-variant spellings.
    // Single definition: `ah_core::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS`,
    // shared with the ACP client's override filter in `ah-tui`.
    for key in ah_core::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS {
        cmd.env_remove(key);
    }
    // This process launches the agent: mark it so (overriding the mark this
    // process itself inherited), so the session's live Anti-Halting Monitor
    // takes it — and a wrapper it is launched through — for the agent, never
    // for a command. Every ACP launch (the ACP client, the in-process direct
    // session, the pool, the access point) spawns here.
    crate::prompt_stdin::mark_agent_launch(cmd.as_std_mut());

    // SSH-Remote-Sessions: the command-trace passthrough shim rewrites the agent's
    // exec/posix_spawn to route commands to the REMOTE command-exec service. That is
    // correct only for agents that SELF-EXEC their tool command (codex). ACP-delegating
    // agents (claude/goose/opencode) deliver tool commands via ACP terminal/create
    // (routed by the acp-client) and fork many internal helper subprocesses that must
    // NOT be forced through the remote — so for them, drop the rewrite-route env,
    // leaving the shim capture-only. Scoped to remote sessions; local passthrough
    // recording is unchanged. The env_remove happens AFTER `.envs(...)` above so it
    // wins even when these vars come from `config.env_vars` (not just the inherited
    // process env). The acp-client (this process) keeps AH_REMOTE_COMMAND_EXEC_SOCKET
    // in its OWN env, so delegated commands still route to the remote.
    // @spec specs/SSH-Remote-Sessions.md §4.5
    //
    // Three agent classes under remote routing:
    //   * SELF-EXEC, single clean tool command (codex): keep the rewrite-route
    //     env; the shim routes its one self-exec'd command to the remote.
    //   * SELF-EXEC but ALSO forks many internal helpers (claude-agent-acp):
    //     keep the rewrite-route env AND rely on the per-command ALLOWLIST
    //     (`AH_CMDTRACE_ALLOWLIST_SOCKET`, the server-owned allowlist service the
    //     ACP client stands up and exports on `config.env_vars`) so the shim
    //     routes ONLY the declared tool command and leaves the helpers local —
    //     routing all of them would break ACP init.
    //   * DELEGATING (goose/opencode): deliver tool commands via ACP
    //     `terminal/create` (routed by the acp-client) and fork many helpers that
    //     must NOT be forced through the remote — so drop the rewrite-route env,
    //     leaving the shim capture-only.
    // The env_remove happens AFTER `.envs(...)` above so it wins even when these
    // vars come from `config.env_vars`. Scoped to remote sessions; local
    // passthrough recording is unchanged.
    // @spec specs/SSH-Remote-Sessions.md §4.5
    let remote_session = std::env::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some();
    let keep_routing =
        agent_self_execs_commands(&command.binary) || agent_uses_command_allowlist(&command.binary);
    if remote_session && !keep_routing {
        cmd.env_remove("AH_CMDTRACE_PASSTHROUGH");
        cmd.env_remove("AH_REMOTE_COMMAND_EXEC_SOCKET");
    }

    // Set working directory if configured.
    // This is essential for `in_place` working copy mode where the REST client
    // specifies the workspace directory and file operations use relative paths.
    if let Some(ref working_dir) = config.working_dir {
        debug!(
            working_dir = %working_dir.display(),
            "Setting working directory for agent subprocess"
        );
        // Both the OS cwd and `$PWD`. The binary launched here is an ACP agent
        // resolved from user configuration — per the note above, "frequently
        // distribution wrappers (Bubblewrap, npm launchers, shell scripts)" —
        // i.e. exactly the family that reads `$PWD` rather than `getcwd()`.
        // See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, working_dir);
    }

    cmd
}

/// Spawn an agent process and perform the ACP initialize handshake.
///
/// This function handles the common initialization pattern:
/// 1. Spawn the agent subprocess with piped stdin/stdout
/// 2. Create framed readers/writers for line-based JSON-RPC communication
/// 3. Send the initialize request with the provided configuration
/// 4. Read and parse the initialize response
/// 5. Return the stdin/stdout handles, subprocess, and response
///
/// # Arguments
///
/// * `command` - The agent launch command (binary + args)
/// * `config` - Configuration for the initialize request
///
/// # Returns
///
/// An `AgentInitResult` containing:
/// - `stdin_writer`: for sending messages to the agent
/// - `stdout_reader`: for receiving messages from the agent
/// - `child`: the agent subprocess handle
/// - `init_response`: the parsed initialize response
///
/// # Errors
///
/// Returns an error if:
/// - The agent subprocess fails to spawn
/// - Stdin/stdout cannot be obtained
/// - The initialize request fails to send
/// - The initialize response is not received or cannot be parsed
///
/// # Example
///
/// ```rust,ignore
/// let command = AcpLaunchCommand::from_command_string("mock-agent")?;
/// let config = AgentInitConfig::new();
/// let result = spawn_and_initialize(&command, &config).await?;
///
/// // Now use result.stdin_writer to send messages
/// // and result.stdout_reader to receive responses
/// ```
pub async fn spawn_and_initialize(
    command: &AcpLaunchCommand,
    config: &AgentInitConfig,
) -> Result<AgentInitResult> {
    let command = &refuse_another_program_named_cursor_agent(command, config).await?;
    let mut cmd = build_agent_command(command, config);

    // ACP binaries are frequently distribution wrappers (Bubblewrap, npm
    // launchers, shell scripts) rather than the long-lived protocol process
    // itself. Give the wrapper and every payload it spawns a dedicated process
    // group so session shutdown can terminate the whole tree even when the
    // payload reparents away from the direct `Child` handle. Nothing that ends
    // THIS process (a signal to its own group or session) reaches that group,
    // so it is registered for retirement when this process is told to
    // terminate (`crate::agent_process_group`). On Windows the launch's Job
    // object contains the agent instead.
    #[cfg(unix)]
    let spawned = crate::agent_process_group::global().spawn(&mut cmd);
    #[cfg(not(unix))]
    let spawned = cmd.spawn();
    let spawned = spawned.with_context(|| {
        format!(
            "Failed to spawn agent process: {}",
            command.to_command_string()
        )
    })?;
    #[cfg(unix)]
    let (mut child, process_group) = spawned;
    #[cfg(not(unix))]
    let mut child = spawned;

    // The group's watchdog starts right after the agent, before the
    // handshake, so the window in which this process's death would leave the
    // agent unwatched is one spawn wide. It is armed (awaited) after the
    // handshake, which its own start-up overlaps.
    #[cfg(unix)]
    let mut group_watchdog = start_group_watchdog(command, config, &process_group).await?;

    // Extract stdin/stdout from the child process
    let stdin = child.stdin.take().context("Failed to get agent stdin")?;
    let stdout = child.stdout.take().context("Failed to get agent stdout")?;

    // Create framed readers/writers for line-based JSON-RPC communication
    let mut stdin_writer = FramedWrite::new(stdin, LinesCodec::new());
    let mut stdout_reader = FramedRead::new(stdout, LinesCodec::new());

    debug!(
        command = %command.to_command_string(),
        protocol_version = config.protocol_version,
        "Spawning agent subprocess for initialization"
    );

    // Build the initialize request
    let request_id = config.request_id.unwrap_or(99999);
    let init_request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": "initialize",
        "params": {
            "protocolVersion": config.protocol_version,
            "clientCapabilities": config.client_capabilities,
        }
    });

    // Send initialize request
    use futures::SinkExt;
    stdin_writer
        .send(init_request.to_string())
        .await
        .context("Failed to send initialize request to agent")?;

    // Read initialize response
    let init_response_line = stdout_reader
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("Agent process closed before sending initialize response"))?
        .context("Failed to read initialize response from agent")?;

    // Parse the response as JSON
    let init_response: Value = serde_json::from_str(&init_response_line)
        .context("Failed to parse initialize response as JSON")?;

    debug!(
        command = %command.to_command_string(),
        response_preview = %init_response_line.chars().take(100).collect::<String>(),
        "Agent initialized successfully"
    );

    let agent_capabilities = AcpAgentCapabilities::from_initialize_response(&init_response);

    #[cfg(unix)]
    arm_group_watchdog(command, group_watchdog.as_mut(), &process_group).await?;

    Ok(AgentInitResult {
        stdin_writer,
        stdout_reader,
        child,
        #[cfg(unix)]
        process_group,
        #[cfg(unix)]
        group_watchdog,
        init_response,
        agent_capabilities,
    })
}

/// The capabilities an ACP agent declares in its `initialize` response.
///
/// Read from `result.agentCapabilities` (ACP
/// <https://agentclientprotocol.com/protocol/initialization#agent-capabilities>).
/// Absent fields take ACP's defaults: `loadSession` is `false` and every
/// `sessionCapabilities` member is unsupported.
///
/// `sessionCapabilities` members are recorded as **presence** flags because
/// the protocol marks support by the member being present (an empty object),
/// and several of them are still unstable (`fork`, `resume`). A missing member
/// means the agent did not *advertise* the method, not that it rejects it:
/// goose 1.50 serves `session/fork` without advertising it, which is why
/// fork selection probes the method as well
/// ([`crate::agent_fork::probe_acp_session_fork`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpAgentCapabilities {
    /// `agentCapabilities.loadSession`: whether `session/load` is supported.
    pub load_session: bool,
    /// `agentCapabilities.sessionCapabilities`.
    pub session: AcpSessionCapabilities,
    /// `agentCapabilities.promptCapabilities`, kept verbatim.
    pub prompt_capabilities: Option<Value>,
    /// `agentCapabilities.mcpCapabilities`, kept verbatim.
    pub mcp_capabilities: Option<Value>,
    /// The whole `agentCapabilities` object, for callers that need a member
    /// this type does not name yet (`_meta` extensions, newer members).
    pub raw: Option<Value>,
}

/// Which `session/*` methods an agent advertises in
/// `agentCapabilities.sessionCapabilities`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpSessionCapabilities {
    /// `session/fork` (unstable in ACP).
    pub fork: bool,
    /// `session/close`.
    pub close: bool,
    /// `session/list`.
    pub list: bool,
    /// `session/delete`.
    pub delete: bool,
    /// `session/resume` (unstable in ACP).
    pub resume: bool,
}

impl AcpAgentCapabilities {
    /// Read the agent capabilities out of a full JSON-RPC `initialize`
    /// response (`{"result": {"agentCapabilities": …}}`).
    ///
    /// An error response, or a response without `agentCapabilities`, yields
    /// the protocol defaults rather than an error: an agent that declares
    /// nothing supports only the baseline methods.
    pub fn from_initialize_response(response: &Value) -> Self {
        response
            .get("result")
            .and_then(|result| result.get("agentCapabilities"))
            .map(Self::from_agent_capabilities)
            .unwrap_or_default()
    }

    /// Read an `agentCapabilities` object itself.
    pub fn from_agent_capabilities(capabilities: &Value) -> Self {
        let session = capabilities.get("sessionCapabilities");
        // Presence of the member (normally `{}`) is the advertisement; an
        // explicit `null` or `false` is treated as absent.
        let advertised = |name: &str| {
            session
                .and_then(|session| session.get(name))
                .is_some_and(|member| !member.is_null() && member != &Value::Bool(false))
        };
        Self {
            load_session: capabilities.get("loadSession").and_then(Value::as_bool).unwrap_or(false),
            session: AcpSessionCapabilities {
                fork: advertised("fork"),
                close: advertised("close"),
                list: advertised("list"),
                delete: advertised("delete"),
                resume: advertised("resume"),
            },
            prompt_capabilities: capabilities.get("promptCapabilities").cloned(),
            mcp_capabilities: capabilities.get("mcpCapabilities").cloned(),
            raw: Some(capabilities.clone()),
        }
    }
}

/// Agents that run their tool command via their OWN exec/posix_spawn (rather than
/// delegating to the ACP client's terminal capability), so the command-trace shim
/// is the only interception point and must rewrite-route to the remote. codex-acp
/// is currently the only such agent; ACP-delegating agents (claude/goose/opencode)
/// route via ACP terminal/create instead and must NOT get the rewrite-route env.
fn agent_self_execs_commands(binary: &std::path::Path) -> bool {
    binary.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains("codex"))
}

/// Agents that run their tool command via their OWN exec/posix_spawn but ALSO
/// fork many internal helper subprocesses (their language runtime, git, config
/// reads, …). For these, routing EVERY exec to the remote command-exec service
/// breaks ACP init (the helpers can't run remotely), yet the tool command still
/// must reach the remote. They use a per-command ALLOWLIST instead: the ACP
/// client learns each declared tool command from the agent's `session/update`
/// `tool_call` and inserts it into the server-owned allowlist service
/// (`AH_CMDTRACE_ALLOWLIST_SOCKET`); the command-trace shim rewrite-routes ONLY
/// allowlisted commands (consume-on-match), leaving helpers local.
///
/// Three agents are in this class:
///   * **claude-agent-acp** (an embedded Claude Code CLI): self-execs its Bash
///     tool through a persistent shell. In addition to the allowlist it also
///     gets a Claude Code `PreToolUse` Bash hook (see
///     [`agent_uses_claude_bash_hook`]) that does the primary rewrite.
///   * **qwen-code** (`qwen --acp`): its `run_shell_command` tool executes the
///     command IN-PROCESS via `ShellExecutionService` (node-pty /
///     `child_process.spawn` of `bash -c <cmd>`), NOT via ACP `terminal/create`.
///     So the command-trace shim is the ONLY interception point; the allowlist
///     routes exactly the declared marker command to the remote command-exec
///     service while qwen's Node/git/ripgrep helpers stay local. Without this
///     classification the routing env is stripped (see [`spawn_and_initialize`])
///     and qwen's in-process shell child writes the marker to its LOCAL cwd.
///   * **cursor-agent** (`cursor-agent acp`): its shell tool self-execs the
///     command through a local bash-state-continuity harness (NOT ACP
///     `terminal/create`), so the command-trace shim is the only interception
///     point. Cursor also forks local launch helpers, so route-everything mis-routed
///     the WHOLE process; the allowlist inserts ONLY the declared shell command
///     (learned from the `session/request_permission` `toolCall.title`, which
///     cursor sets to the backtick-wrapped command — see
///     [`crate::acp_session::AcpAgentSession::maybe_append_allowlisted_command`])
///     so only that command routes remote while cursor's helpers stay local.
///
/// @spec specs/SSH-Remote-Sessions.md §4.5
pub fn agent_uses_command_allowlist(binary: &std::path::Path) -> bool {
    binary
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains("claude") || n.contains("qwen") || n.contains("cursor"))
}

/// Whether the agent is a Claude Code build that honors a `PreToolUse` Bash hook
/// injected through `session/new` `_meta.claudeCode` (see
/// [`crate::acp_session::write_claude_remote_bash_hook`]). This is Claude-only:
/// it does the PRIMARY rewrite of Claude's Bash tool (which runs through a
/// persistent shell the shim cannot cleanly re-point). Other allowlist-class
/// agents (qwen-code) self-exec `bash -c <cmd>` directly, which the command-trace
/// shim's exec/posix_spawn hooks catch via the allowlist — no Claude hook applies
/// (qwen ignores the `_meta.claudeCode` field anyway). Kept separate from
/// [`agent_uses_command_allowlist`] so we do not write an irrelevant Claude hook
/// file for qwen. @spec specs/SSH-Remote-Sessions.md §4.5
pub fn agent_uses_claude_bash_hook(binary: &std::path::Path) -> bool {
    binary
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains("claude"))
}

#[cfg(test)]
mod agent_self_execs_tests {
    use super::{
        agent_self_execs_commands, agent_uses_claude_bash_hook, agent_uses_command_allowlist,
    };
    use std::path::Path;

    /// Component proof at the real subprocess boundary, not an inspection of an
    /// override vector. `ah-tui`'s
    /// `agent_env_vars_do_not_expose_recorder_daemon_discovery_env` proves only
    /// that the ACP client does not *explicitly* hand these keys to the agent;
    /// it never spawns anything, so it cannot see a key the child would
    /// INHERIT from the client's own environment. This test sets every
    /// forbidden key in the parent process and reads the actual child's
    /// `os.environ`, covering both vectors. The fixed Python peer only
    /// implements `initialize`; the real vendor/LLM integration remains a
    /// separate required gate.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_acp_vendor_spawn_removes_inherited_and_explicit_control_environment()
    -> anyhow::Result<()> {
        use anyhow::Context;
        use futures::FutureExt;
        use std::io::Write;

        let (mut log, log_path) = tempfile::Builder::new()
            .prefix("ah-acp-vendor-env-")
            .suffix(".log")
            .tempfile()?
            .keep()?;
        writeln!(
            log,
            "starting actual ACP vendor child environment regression"
        )?;
        log.flush()?;

        // The control-plane keys under test, followed by the four keys whose
        // existing (and different) policies must survive this change: the
        // skip-guard and the remote-routing pair are stripped for a delegating
        // peer, while HOME remains an allowed vendor input.
        let forbidden = ah_core::agent_paths::ACP_AGENT_FORBIDDEN_ENV_KEYS;
        let mut keys: Vec<&'static str> = forbidden.to_vec();
        keys.extend_from_slice(&[
            "HOME",
            "AH_CMDTRACE_SKIP_REWRITE",
            "AH_REMOTE_COMMAND_EXEC_SOCKET",
            "AH_CMDTRACE_PASSTHROUGH",
        ]);

        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    unsafe {
                        match value {
                            Some(value) => std::env::set_var(key, value),
                            None => std::env::remove_var(key),
                        }
                    }
                }
            }
        }
        let _restore = Restore(keys.iter().map(|key| (*key, std::env::var_os(key))).collect());

        let result = std::panic::AssertUnwindSafe(async {
            let root = tempfile::tempdir()?;
            let script = root.path().join("initialize_env.py");
            // Persist stderr outside the temporary script root as well. The
            // child has no descendants and waits for stdin closure before exit.
            let peer_log = log_path.with_extension("peer.log");
            std::fs::write(
                &script,
                r#"import json, os, sys, traceback
sys.stderr = open(sys.argv[1], 'w', buffering=1)
try:
    request = json.loads(sys.stdin.readline())
    keys = json.loads(sys.argv[2])
    observed = {key: os.environ[key] for key in keys if key in os.environ}
    print(json.dumps({'jsonrpc':'2.0', 'id':request['id'], 'result':{'observed':observed}}), flush=True)
    sys.stdin.read()
    print('peer released and exiting', file=sys.stderr)
except BaseException:
    traceback.print_exc()
    raise
"#,
            )?;

            // THE INHERITED VECTOR: every key is planted in this process's own
            // environment, which the child would receive by default.
            for key in &keys {
                unsafe {
                    std::env::set_var(key, format!("fixture-inherited-{key}"));
                }
            }

            let python = which::which(if cfg!(windows) { "python.exe" } else { "python3" })?;
            for explicit in [false, true] {
                let command = ah_domain_types::AcpLaunchCommand {
                    binary: python.clone(),
                    args: vec![
                        "-u".into(),
                        script.to_string_lossy().into_owned(),
                        peer_log.to_string_lossy().into_owned(),
                        serde_json::to_string(&keys)?,
                    ],
                };
                let mut config = super::AgentInitConfig::new();
                if explicit {
                    // THE EXPLICIT VECTOR, spelled in the case variant that a
                    // Windows environment map treats as the same name.
                    config = config.env_vars(
                        keys.iter()
                            .map(|key| {
                                (
                                    if cfg!(windows) {
                                        key.to_ascii_lowercase()
                                    } else {
                                        (*key).to_string()
                                    },
                                    format!("fixture-explicit-{key}"),
                                )
                            })
                            .collect(),
                    );
                }

                let mut initialized = super::spawn_and_initialize(&command, &config).await?;
                let observed = initialized.init_response.clone();
                drop(initialized.stdin_writer);
                let status = match tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    initialized.child.wait(),
                )
                .await
                {
                    Ok(status) => status?,
                    Err(error) => {
                        initialized.child.start_kill()?;
                        let status = initialized.child.wait().await?;
                        anyhow::bail!(
                            "peer did not exit after stdin closure: {error}; exact cleanup={status}"
                        );
                    }
                };
                writeln!(
                    log,
                    "explicit={explicit}; exact child exit={status}; response={observed}"
                )?;
                writeln!(log, "peer output: {}", std::fs::read_to_string(&peer_log)?)?;
                log.flush()?;
                assert!(status.success());

                let environment = observed
                    .pointer("/result/observed")
                    .context("peer environment missing")?;
                for key in forbidden {
                    assert!(
                        environment.get(*key).is_none(),
                        "actual ACP vendor inherited forbidden {key}; explicit={explicit}; \
                         observed={environment}; full log: {}",
                        log_path.display()
                    );
                }
                assert!(environment.get("AH_CMDTRACE_SKIP_REWRITE").is_none());
                // Python is a delegating peer: preserve existing remote-route
                // policy, while client HOME remains an allowed vendor input.
                assert!(environment.get("AH_REMOTE_COMMAND_EXEC_SOCKET").is_none());
                assert!(environment.get("AH_CMDTRACE_PASSTHROUGH").is_none());
                assert_eq!(
                    environment.get("HOME").and_then(serde_json::Value::as_str),
                    Some(if explicit {
                        "fixture-explicit-HOME"
                    } else {
                        "fixture-inherited-HOME"
                    })
                );
            }
            Ok::<(), anyhow::Error>(())
        })
        .catch_unwind()
        .await;

        match result {
            Ok(Ok(())) => {
                writeln!(
                    log,
                    "inherited and explicit/case-variant controls removed; HOME and remote routing preserved"
                )?;
                Ok(())
            }
            Ok(Err(error)) => {
                writeln!(log, "FAILED: {error:#}")?;
                log.flush()?;
                // Surface the evidence path through the failure itself rather
                // than `eprintln!` (disallowed, see specs/Logging-Guidelines.md).
                let bytes = log.metadata()?.len();
                Err(error.context(format!(
                    "ACP child evidence: {} ({bytes} bytes)",
                    log_path.display()
                )))
            }
            Err(panic) => {
                let message = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic");
                // The assertion messages above already carry `log_path`, so the
                // resumed panic keeps pointing at the same evidence file.
                let _ = writeln!(log, "PANIC: {message}");
                let _ = log.flush();
                std::panic::resume_unwind(panic)
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qwen_claude_and_cursor_use_command_allowlist() {
        assert!(agent_uses_command_allowlist(Path::new("claude-agent-acp")));
        assert!(agent_uses_command_allowlist(Path::new(
            "/nix/store/abc/bin/qwen"
        )));
        assert!(agent_uses_command_allowlist(Path::new("qwen-code")));
        // cursor-agent (`cursor-agent acp`) self-execs its shell tool through a
        // local bash harness (not ACP terminal/create), so it needs the allowlist
        // to route ONLY the declared command remote (RA-Cursor consent round-trip).
        assert!(agent_uses_command_allowlist(Path::new("cursor-agent")));
        assert!(agent_uses_command_allowlist(Path::new(
            "/nix/store/abc/bin/cursor-agent"
        )));
        // Delegating / self-exec-clean agents do NOT use the allowlist.
        assert!(!agent_uses_command_allowlist(Path::new("goose")));
        assert!(!agent_uses_command_allowlist(Path::new("codex-acp")));
        assert!(!agent_uses_command_allowlist(Path::new("opencode")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_claude_uses_the_claude_bash_hook() {
        assert!(agent_uses_claude_bash_hook(Path::new("claude-agent-acp")));
        // qwen is allowlist-class but does NOT get the Claude-specific Bash hook.
        assert!(!agent_uses_claude_bash_hook(Path::new("qwen")));
        assert!(!agent_uses_claude_bash_hook(Path::new("goose")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_agents_self_exec() {
        assert!(agent_self_execs_commands(Path::new("codex-acp")));
        assert!(agent_self_execs_commands(Path::new(
            "/usr/local/bin/codex-acp"
        )));
        assert!(agent_self_execs_commands(Path::new(
            "/nix/store/abc/bin/codex"
        )));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn delegating_agents_do_not_self_exec() {
        assert!(!agent_self_execs_commands(Path::new("claude-agent-acp")));
        assert!(!agent_self_execs_commands(Path::new(
            "/usr/local/bin/claude-agent-acp"
        )));
        assert!(!agent_self_execs_commands(Path::new("goose")));
        assert!(!agent_self_execs_commands(Path::new("/opt/bin/opencode")));
    }
}

#[cfg(test)]
mod agent_capabilities_tests {
    use super::{AcpAgentCapabilities, AcpSessionCapabilities, AgentInitConfig};
    use serde_json::json;

    /// Regression for the issue "The ACP client advertises agent capabilities
    /// as its own client capabilities" (recorded 2026-10-11, closed by EP10):
    /// the shared builder's default sends only client capabilities.
    #[test]
    #[serial_test::parallel(env)]
    fn default_client_capabilities_carry_no_agent_capabilities() {
        let capabilities = AgentInitConfig::new().client_capabilities;
        for agent_key in ["loadSession", "promptCapabilities", "mcpCapabilities"] {
            assert!(
                capabilities.get(agent_key).is_none(),
                "{agent_key} is an agent capability and must not be sent as a client one: \
                 {capabilities}"
            );
        }
        assert_eq!(capabilities["terminal"], json!(true));
        assert_eq!(
            capabilities["fs"],
            json!({"readTextFile": true, "writeTextFile": true})
        );
    }

    /// The three `initialize` responses below are the ones goose 1.50.1,
    /// claude-code-acp 0.52.0 and codex-acp 0.13.0 returned on 2026-10-11
    /// (trimmed to `agentCapabilities`).
    #[test]
    #[serial_test::parallel(env)]
    fn agent_capabilities_are_read_from_real_initialize_responses() {
        let goose = json!({"jsonrpc": "2.0", "id": 1, "result": {"agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": true, "sse": false},
            "sessionCapabilities": {"list": {}, "delete": {}, "close": {}}
        }}});
        let claude = json!({"jsonrpc": "2.0", "id": 1, "result": {"agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": {"additionalDirectories": {}, "close": {}, "delete": {},
                                    "fork": {}, "list": {}, "resume": {}}
        }}});
        let codex = json!({"jsonrpc": "2.0", "id": 1, "result": {"agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": {"list": {}, "close": {}}
        }}});

        let goose = AcpAgentCapabilities::from_initialize_response(&goose);
        assert!(goose.load_session);
        assert_eq!(
            goose.session,
            AcpSessionCapabilities {
                fork: false,
                close: true,
                list: true,
                delete: true,
                resume: false
            },
            "goose serves session/fork but does not advertise it"
        );
        assert_eq!(
            goose.mcp_capabilities,
            Some(json!({"http": true, "sse": false}))
        );

        let claude = AcpAgentCapabilities::from_initialize_response(&claude);
        assert!(claude.session.fork && claude.session.resume && claude.session.close);

        let codex = AcpAgentCapabilities::from_initialize_response(&codex);
        assert!(codex.load_session && !codex.session.fork && codex.session.close);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_or_failed_capabilities_take_protocol_defaults() {
        assert_eq!(
            AcpAgentCapabilities::from_initialize_response(
                &json!({"id": 1, "error": {"code": -32603, "message": "boom"}})
            ),
            AcpAgentCapabilities::default()
        );
        let explicit_false = AcpAgentCapabilities::from_agent_capabilities(&json!({
            "loadSession": false,
            "sessionCapabilities": {"fork": null, "close": false}
        }));
        assert!(!explicit_false.load_session);
        assert!(!explicit_false.session.fork && !explicit_false.session.close);
    }
}

/// macOS only: elsewhere no injected library is refused, and nothing is
/// rewritten.
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod agent_launch_command_tests {
    use super::{AcpLaunchCommand, AgentLaunch, agent_launch_command};

    /// A `#!/usr/bin/env NAME` ACP agent that is to load the command-trace
    /// shim — handed it explicitly, or inheriting it — starts through its
    /// interpreter (found in the agent's own `PATH`), so neither dyld nor
    /// `/usr/bin/env` stands between the shim and the agent; one that is not
    /// to load it (or is handed an empty value) starts as given.
    #[test]
    #[serial_test::parallel(env)]
    fn an_env_shebang_acp_agent_that_loads_the_shim_starts_through_its_interpreter() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let interpreter = bin.join("ah-test-node");
        std::fs::copy(std::env::current_exe().expect("exe"), &interpreter).expect("copy");
        let script = dir.path().join("acp-agent");
        ah_test_process_tree::write_executable(&script, "#!/usr/bin/env ah-test-node\n")
            .expect("write");
        let command = AcpLaunchCommand {
            binary: script.clone(),
            args: vec!["--acp".to_string()],
        };
        let path = (
            "PATH".to_string(),
            format!("/nonexistent:{}", bin.display()),
        );
        let shim = (
            "DYLD_INSERT_LIBRARIES".to_string(),
            "/opt/ah/libah_command_trace_shim.dylib".to_string(),
        );
        let through_interpreter = AgentLaunch {
            program: interpreter.clone(),
            argv0: Some("ah-test-node".to_string()),
            args: vec![script.to_string_lossy().into_owned(), "--acp".to_string()],
        };
        let as_given = AgentLaunch {
            program: script.clone(),
            argv0: None,
            args: vec!["--acp".to_string()],
        };

        assert_eq!(
            agent_launch_command(&command, &[shim.clone(), path.clone()], None),
            through_interpreter,
            "the interpreter env would run, given the argv[0] env would give it"
        );
        assert_eq!(
            agent_launch_command(
                &command,
                std::slice::from_ref(&path),
                Some(std::ffi::OsStr::new("/opt/ah/shim.dylib"))
            ),
            through_interpreter,
            "an inherited injection counts"
        );
        assert_eq!(
            agent_launch_command(
                &command,
                &[
                    ("DYLD_INSERT_LIBRARIES".to_string(), String::new()),
                    path.clone()
                ],
                Some(std::ffi::OsStr::new("/opt/ah/shim.dylib"))
            ),
            as_given,
            "an explicitly emptied injection is none"
        );
        assert_eq!(
            agent_launch_command(&command, std::slice::from_ref(&path), None),
            as_given
        );
    }
}

#[cfg(all(test, unix))]
mod server_secret_tests {
    use super::{AgentInitConfig, spawn_and_initialize};
    use ah_domain_types::AcpLaunchCommand;

    /// An ACP agent started through [`spawn_and_initialize`] (the access
    /// point's model discovery, a session) is a real child that reports its
    /// environment and exits: none of the server's secrets planted here reaches
    /// it, a name that is not one does, and the launch's own variable is set.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn an_acp_agent_inherits_no_server_secret() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("env.txt");
        let agent = dir.path().join("reporting-acp-agent");
        ah_test_process_tree::write_executable(
            &agent,
            format!("#!/bin/sh\nenv > '{}'\nexit 0\n", report.display()),
        )
        .expect("write stand-in");
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
            std::env::set_var("AH_SHIELD_SECRET", "planted-shield");
            std::env::set_var("AH_SESSION_ID", "kept-session");
        }
        let mut config = AgentInitConfig::new();
        config.env_vars.push((
            "AH_EXPLICIT_TOKEN".to_string(),
            "the launch's own".to_string(),
        ));
        let command = AcpLaunchCommand {
            binary: agent.clone(),
            args: Vec::new(),
        };
        // The stand-in exits without answering `initialize`: only its report matters.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            spawn_and_initialize(&command, &config),
        )
        .await;
        unsafe {
            std::env::remove_var("AH_VAULT_PASSPHRASE");
            std::env::remove_var("AH_SHIELD_SECRET");
            std::env::remove_var("AH_SESSION_ID");
        }
        let seen = std::fs::read_to_string(&report).expect("the agent ran and reported");
        assert!(
            seen.contains("AH_SESSION_ID=kept-session"),
            "vacuity: {seen}"
        );
        assert!(
            seen.contains("AH_EXPLICIT_TOKEN=the launch's own"),
            "{seen}"
        );
        assert!(!seen.contains("planted"), "{seen}");
    }
}

#[cfg(all(test, unix))]
mod group_watchdog_owner_tests {
    use super::group_watchdog_serves;

    /// A PID namespace's init (PID 1, the local sandbox's
    /// `ah tui acp-client --stdio-bridge`) gets no group watchdog: the
    /// watchdog refuses that owner and the kernel ends the namespace's
    /// processes with it. Any other owner gets one.
    #[test]
    fn no_group_watchdog_watches_a_pid_namespaces_init() {
        assert!(!group_watchdog_serves(1));
        assert!(!group_watchdog_serves(0));
        assert!(group_watchdog_serves(2));
        assert!(group_watchdog_serves(30_000));
    }
}
