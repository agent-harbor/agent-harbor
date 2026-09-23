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
//!         "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
//!         "mcpCapabilities": {"http": false, "sse": false},
//!         "loadSession": false
//!     }));
//!
//! let result = spawn_and_initialize(&command, &config).await?;
//! // Use result.stdin_writer, result.stdout_reader, result.child
//! ```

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
///     .client_capabilities(json!({"loadSession": false}));
/// ```
#[derive(Debug, Clone)]
pub struct AgentInitConfig {
    /// Protocol version to use (typically 1)
    pub protocol_version: u32,

    /// Client capabilities object (JSON)
    /// This should contain fields like:
    /// - `promptCapabilities`: capabilities for prompt handling
    /// - `mcpCapabilities`: MCP protocol capabilities
    /// - `loadSession`: whether session loading is supported
    pub client_capabilities: Value,

    /// Optional request ID for the initialize request (defaults to 99999)
    /// Some callers may want to use a specific ID for tracking purposes
    pub request_id: Option<i64>,

    /// Optional environment variables to pass to the agent subprocess.
    /// Used for command tracing and other platform integrations.
    pub env_vars: Vec<(String, String)>,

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
}

impl AgentInitConfig {
    /// Create a new configuration with default values.
    ///
    /// Default configuration:
    /// - Protocol version: 1
    /// - Client capabilities: basic ACP capabilities (no image/audio/embeddedContext)
    /// - Request ID: 99999
    /// - Environment variables: empty
    pub fn new() -> Self {
        Self {
            protocol_version: 1,
            client_capabilities: serde_json::json!({
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false},
                "loadSession": false,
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
            working_dir: None,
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

    /// The parsed initialize response (as JSON)
    /// This contains the agent's capabilities and protocol version
    pub init_response: Value,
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
    // Spawn the agent subprocess with piped stdin/stdout
    let mut cmd = Command::new(&command.binary);
    cmd.args(&command.args)
        .envs(config.env_vars.iter().cloned())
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

    // ACP binaries are frequently distribution wrappers (Bubblewrap, npm
    // launchers, shell scripts) rather than the long-lived protocol process
    // itself. Give the wrapper and every payload it spawns a dedicated process
    // group so session shutdown can terminate the whole tree even when the
    // payload reparents away from the direct `Child` handle.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.as_std_mut().process_group(0);
    }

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

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn agent process: {}",
            command.to_command_string()
        )
    })?;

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

    Ok(AgentInitResult {
        stdin_writer,
        stdout_reader,
        child,
        init_response,
    })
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
    fn only_claude_uses_the_claude_bash_hook() {
        assert!(agent_uses_claude_bash_hook(Path::new("claude-agent-acp")));
        // qwen is allowlist-class but does NOT get the Claude-specific Bash hook.
        assert!(!agent_uses_claude_bash_hook(Path::new("qwen")));
        assert!(!agent_uses_claude_bash_hook(Path::new("goose")));
    }

    #[test]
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
    fn delegating_agents_do_not_self_exec() {
        assert!(!agent_self_execs_commands(Path::new("claude-agent-acp")));
        assert!(!agent_self_execs_commands(Path::new(
            "/usr/local/bin/claude-agent-acp"
        )));
        assert!(!agent_self_execs_commands(Path::new("goose")));
        assert!(!agent_self_execs_commands(Path::new("/opt/bin/opencode")));
    }
}
