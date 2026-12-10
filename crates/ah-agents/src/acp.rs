// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP client agent implementation (stdio transport)
//!
//! Milestone 1 provides a lightweight scaffold that wires the ACP Rust SDK
//! into the Agent Harbor agent abstraction. The implementation is intentionally
//! minimal: it resolves the external ACP agent binary, prepares a configured
//! command (including subcommand-style binaries such as `opencode acp`), and
//! offers helpers for building SDK connections. Subsequent milestones will
//! flesh out capability negotiation, filesystem/terminal method handling, and
//! rich event translation.

use crate::session::{export_directory, import_directory};
use crate::traits::*;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::AcpLaunchCommand;
use async_trait::async_trait;
#[cfg(test)]
use chrono::Utc;
use regex::Regex;
use serde_json::Value;
use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use tracing::{debug, warn};

const AH_TASK_MANAGER_DIRECT_SOCKET_ENV: &str = "AH_TASK_MANAGER_DIRECT_SOCKET";
const DIRECT_SOCKET_DAEMON_PID_FILE_ENV: &str =
    ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV;
const DIRECT_SOCKET_DAEMON_OBSERVED_ENV: &str =
    ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV;

/// ACP client executor that launches an external ACP-compliant agent binary
pub struct AcpAgent {
    /// Default launch command (binary + args) when `AgentLaunchConfig` does not override
    default_command: AcpLaunchCommand,
}

impl Default for AcpAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl AcpAgent {
    /// The credential name (`crate::llm_credentials`) of the agent an ACP
    /// launch runs: it decides which of the launching process's credentials
    /// the cleared environment keeps (`crate::launch_env::clear_inherited_env`).
    /// Read from the program's file name (`claude-code-acp`, `codex-acp`,
    /// `gemini`, `copilot`, `cursor-agent`, `agy`, …) or, for a package
    /// runner (`npx`, `bunx`, `pnpm dlx`, `uvx`, …), from the name of the
    /// package it runs (`@zed-industries/claude-code-acp@latest`), never from
    /// another argument or a directory: an agent whose model, flags or
    /// install path merely mention another agent (`my-agent --model
    /// claude-sonnet`, `/opt/claude-tools/my-agent`) is not that agent. An
    /// agent it does not recognise keeps none.
    fn credential_agent(program: &str, args: &[String]) -> &'static str {
        const AGENTS: &[(&str, &str)] = &[
            ("claude", "claude"),
            ("codex", "codex"),
            ("gemini", "gemini"),
            ("grok", "grok"),
            ("opencode", "opencode"),
            ("goose", "goose"),
            ("qwen", "qwen"),
            ("copilot", "copilot"),
            ("cursor", "cursor-cli"),
            ("antigravity", "antigravity"),
        ];
        // The program's file name, without a directory or an extension
        // (`agy.exe`), in either path spelling.
        let file = program.rsplit(['/', '\\']).next().unwrap_or(program);
        let stem = Path::new(file).file_stem().and_then(|stem| stem.to_str()).unwrap_or(file);
        let stem = stem.to_ascii_lowercase();
        let name = match Self::package_runner_package(&stem, args) {
            Some(package) => package,
            None => stem,
        };
        if name == "agy" {
            return "antigravity";
        }
        AGENTS
            .iter()
            .find(|(needle, _)| name.contains(needle))
            .map_or("acp", |(_, agent)| *agent)
    }

    /// The bare name of the package (or installed command) a package runner
    /// runs (`npx -y @zed-industries/claude-code-acp@latest` →
    /// `claude-code-acp`): its first argument that is not an option or an
    /// option's value, after the runner's own subcommand (`npm exec`,
    /// `pnpm dlx`, `yarn dlx`, `bun x`, `uv tool run`, `pipx run`), without
    /// its scope and version ([`Self::package_name`]). `None` when `runner`
    /// is not a package runner, or that argument names no package: a path,
    /// a URL, or nothing at all (`npx -c "<shell command>"`).
    ///
    /// An option is skipped with its value when the runner reads one
    /// (`npx --cache <dir>`, `uvx --from <package> <command>`: the command
    /// is what runs), so a value that mentions an agent never names the
    /// package. The options that take a value are the ones each runner
    /// documents (`npm help exec` and `npm help config`, `pnpm dlx --help`,
    /// `yarn dlx --help`, `bun x --help`, `uv tool run --help`,
    /// `pipx run --help`); any other option is taken as a switch.
    fn package_runner_package(runner: &str, args: &[String]) -> Option<String> {
        const NPM_VALUE_OPTIONS: &[&str] = &[
            "-p",
            "--package",
            "-c",
            "--call",
            "-w",
            "--workspace",
            "--registry",
            "--cache",
            "--userconfig",
            "--globalconfig",
            "--prefix",
            "--loglevel",
            "--node-options",
            "--script-shell",
            "--shell",
            "--npm",
            "-n",
            "--node-arg",
            "--tag",
            "--before",
        ];
        const PNPM_VALUE_OPTIONS: &[&str] = &[
            "--package",
            "--allow-build",
            "--reporter",
            "-C",
            "--dir",
            "-F",
            "--filter",
            "--registry",
            "--store-dir",
            "--cache-dir",
            "--workspace-dir",
            "--loglevel",
        ];
        const YARN_VALUE_OPTIONS: &[&str] = &["-p", "--package", "--cwd"];
        const BUN_VALUE_OPTIONS: &[&str] = &["-p", "--package", "--cwd", "-c", "--config"];
        const UV_VALUE_OPTIONS: &[&str] = &[
            "--from",
            "--with",
            "--with-editable",
            "--with-requirements",
            "-p",
            "--python",
            "--index",
            "--default-index",
            "-i",
            "--index-url",
            "--extra-index-url",
            "-f",
            "--find-links",
            "-c",
            "--constraints",
            "--overrides",
            "--build-constraints",
            "--directory",
            "--project",
            "--config-file",
            "--cache-dir",
            "--python-preference",
            "--resolution",
            "--prerelease",
            "--index-strategy",
            "--keyring-provider",
            "--exclude-newer",
            "--refresh-package",
            "--reinstall-package",
            "-P",
            "--upgrade-package",
            "-C",
            "--config-setting",
            "--link-mode",
            "--no-build-package",
            "--no-binary-package",
            "--allow-insecure-host",
            "--env-file",
            "--color",
        ];
        const PIPX_VALUE_OPTIONS: &[&str] = &[
            "--spec",
            "--python",
            "-i",
            "--index-url",
            "--pip-args",
            "--backend",
        ];
        let (subcommands, value_options): (&[&[&str]], &[&str]) = match runner {
            "npx" => (&[], NPM_VALUE_OPTIONS),
            "npm" => (&[&["exec"], &["x"]], NPM_VALUE_OPTIONS),
            "pnpx" => (&[], PNPM_VALUE_OPTIONS),
            "pnpm" => (&[&["dlx"], &["exec"]], PNPM_VALUE_OPTIONS),
            "yarn" => (&[&["dlx"], &["exec"]], YARN_VALUE_OPTIONS),
            "bunx" => (&[], BUN_VALUE_OPTIONS),
            "bun" => (&[&["x"]], BUN_VALUE_OPTIONS),
            "uvx" => (&[], UV_VALUE_OPTIONS),
            "uv" => (&[&["tool", "run"]], UV_VALUE_OPTIONS),
            "pipx" => (&[&["run"]], PIPX_VALUE_OPTIONS),
            _ => return None,
        };
        let positionals = Self::positional_arguments(args, value_options);
        let skipped = if subcommands.is_empty() {
            0
        } else {
            subcommands.iter().find(|path| positionals.starts_with(path))?.len()
        };
        Self::package_name(positionals.get(skipped)?)
    }

    /// The arguments among `args` that are neither an option nor an option's
    /// value, in order. An option in `value_options` takes the argument after
    /// it; `--name=value` and `-xVALUE` are one argument; everything after
    /// `--` is positional.
    fn positional_arguments<'a>(args: &'a [String], value_options: &[&str]) -> Vec<&'a str> {
        let mut positionals = Vec::new();
        let mut index = 0;
        while let Some(arg) = args.get(index) {
            index += 1;
            if arg == "--" {
                positionals.extend(args[index..].iter().map(String::as_str));
                break;
            }
            if arg.len() > 1 && arg.starts_with('-') {
                if value_options.contains(&arg.as_str()) {
                    index += 1;
                }
                continue;
            }
            positionals.push(arg.as_str());
        }
        positionals
    }

    /// The bare name in a package spec as a package runner takes one,
    /// lowercased: `@scope/name@version` and `name@version` (npm, bun, uv),
    /// `name==version`, `name>=version` and `name[extra]` (Python's
    /// <https://packaging.python.org/en/latest/specifications/dependency-specifiers/>).
    /// `None` for anything else, which names no registry package by itself:
    /// a path, a URL, a `git+…` or `github:…` spec.
    fn package_name(spec: &str) -> Option<String> {
        let unscoped = match spec.strip_prefix('@') {
            Some(scoped) => scoped.split_once('/')?.1,
            None => spec,
        };
        let name = unscoped.split(['@', '=', '<', '>', '~', '!', '[', ';']).next()?;
        let well_formed = !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        well_formed.then(|| name.to_ascii_lowercase())
    }

    /// Create a new ACP agent executor using the best-effort binary resolution
    pub fn new() -> Self {
        // First, honor unified command string if provided.
        if let Some(cmdline) =
            std::env::var("AH_ACP_AGENT_CMD").ok().filter(|v| !v.trim().is_empty())
        {
            match AcpLaunchCommand::from_command_string(&cmdline) {
                Ok(cmd) => {
                    return Self {
                        default_command: cmd,
                    };
                }
                Err(err) => {
                    warn!(
                        %err,
                        "ignoring invalid AH_ACP_AGENT_CMD; falling back to legacy ACP defaults"
                    );
                }
            }
        }

        // Prefer explicit legacy overrides, otherwise look for a reasonable default
        Self {
            default_command: Self::legacy_default_command(),
        }
    }

    /// Create an agent executor with an explicit binary path (used by tests)
    pub fn with_binary(path: impl Into<PathBuf>) -> Self {
        Self {
            default_command: AcpLaunchCommand {
                binary: path.into(),
                args: Vec::new(),
            },
        }
    }

    /// Create an agent executor with an explicit stdio launch command (binary + args)
    /// Useful when testing subcommand-based binaries.
    pub fn with_stdio_command(command: AcpLaunchCommand) -> Self {
        Self {
            default_command: command,
        }
    }

    fn legacy_default_command() -> AcpLaunchCommand {
        let default_binary = std::env::var("AH_ACP_BINARY")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| which::which("acp-agent").ok())
            .or_else(|| which::which("mock-agent").ok())
            .unwrap_or_else(|| PathBuf::from("acp-agent"));

        // Optional extra args for subcommand-style binaries (e.g., `opencode acp`)
        let default_args: Vec<String> = std::env::var("AH_ACP_ARGS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.split_whitespace().map(|s| s.to_string()).collect())
            .unwrap_or_default();

        AcpLaunchCommand {
            binary: default_binary,
            args: default_args,
        }
    }

    fn resolve_command(&self, config: &AgentLaunchConfig) -> AgentResult<AcpLaunchCommand> {
        if let Some(cmd) = &config.acp_stdio_command {
            return Ok(cmd.clone());
        }

        if let Some(binary) = &config.acp_binary {
            return Ok(AcpLaunchCommand {
                binary: binary.clone(),
                args: Vec::new(),
            });
        }

        Ok(self.default_command.clone())
    }

    #[cfg(feature = "grok-build")]
    pub fn is_grok_acp_command(launch: &AcpLaunchCommand) -> bool {
        let binary_name = launch.binary.file_name().and_then(|name| name.to_str()).unwrap_or("");
        let is_grok_binary = matches!(binary_name, "grok" | "grok.exe");
        is_grok_binary
            && launch.args.first().is_some_and(|arg| arg == "agent")
            && launch.args.iter().any(|arg| arg == "stdio")
    }

    #[cfg(feature = "grok-build")]
    fn grok_stdio_arg_index(args: &[String]) -> usize {
        args.iter().position(|arg| arg == "stdio").unwrap_or(args.len())
    }

    #[cfg(feature = "grok-build")]
    fn ensure_grok_arg_before_stdio(launch: &mut AcpLaunchCommand, arg: &str) {
        if launch.args.iter().any(|existing| existing == arg) {
            return;
        }

        let insert_at = Self::grok_stdio_arg_index(&launch.args);
        launch.args.insert(insert_at, arg.to_string());
    }

    #[cfg(feature = "grok-build")]
    fn ensure_grok_proxy_arg(launch: &mut AcpLaunchCommand, flag: &str, proxy_base_url: &str) {
        if launch.args.iter().any(|existing| existing == flag) {
            return;
        }

        let insert_at = Self::grok_stdio_arg_index(&launch.args);
        launch.args.insert(insert_at, flag.to_string());
        launch.args.insert(insert_at + 1, proxy_base_url.to_string());
    }

    #[cfg(feature = "grok-build")]
    fn push_or_replace_env(env_vars: &mut Vec<(String, String)>, key: &str, value: String) {
        if value.trim().is_empty() {
            return;
        }

        env_vars.retain(|(existing, _)| existing != key);
        env_vars.push((key.to_string(), value));
    }

    #[cfg(feature = "grok-build")]
    pub async fn prepare_grok_acp_session_launch(
        launch: &mut AcpLaunchCommand,
        config: &AgentLaunchConfig,
        env_vars: &mut Vec<(String, String)>,
    ) -> AgentResult<()> {
        if !Self::is_grok_acp_command(launch) {
            return Ok(());
        }

        let grok_home =
            crate::grok::GrokAgent::prepare_session_grok_home_for_launch(config).await?;
        Self::push_or_replace_env(
            env_vars,
            "GROK_HOME",
            grok_home.to_string_lossy().into_owned(),
        );

        Self::ensure_grok_arg_before_stdio(launch, "--no-leader");
        Self::ensure_grok_arg_before_stdio(launch, "--always-approve");

        if let Some(proxy) = crate::grok::GrokAgent::proxy_base_url(config) {
            Self::push_or_replace_env(env_vars, "GROK_CLI_CHAT_PROXY_BASE_URL", proxy.clone());
            Self::push_or_replace_env(env_vars, "GROK_API_BASE_URL", proxy.clone());
            Self::push_or_replace_env(env_vars, "GROK_MODELS_BASE_URL", proxy.clone());
            Self::ensure_grok_proxy_arg(launch, "--cli-chat-proxy-base-url", &proxy);
            Self::ensure_grok_proxy_arg(launch, "--xai-api-base-url", &proxy);
        }

        if let Some(api_key) = crate::grok::GrokAgent::xai_api_key(config) {
            Self::push_or_replace_env(env_vars, "XAI_API_KEY", api_key);
        }

        Ok(())
    }

    #[cfg(not(feature = "grok-build"))]
    pub async fn prepare_grok_acp_session_launch(
        _launch: &mut AcpLaunchCommand,
        _config: &AgentLaunchConfig,
        _env_vars: &mut Vec<(String, String)>,
    ) -> AgentResult<()> {
        Ok(())
    }

    #[cfg(feature = "grok-build")]
    async fn prepare_grok_acp_launch(
        launch: &mut AcpLaunchCommand,
        config: &AgentLaunchConfig,
        cmd: &mut Command,
    ) -> AgentResult<()> {
        let mut env_vars = Vec::new();
        Self::prepare_grok_acp_session_launch(launch, config, &mut env_vars).await?;
        for (key, value) in env_vars {
            cmd.env(key, value);
        }
        Ok(())
    }

    fn resolve_binary_path(&self, binary: &Path) -> AgentResult<PathBuf> {
        // If the caller supplied a path (absolute or containing separators), verify it directly.
        if binary.is_absolute() || binary.components().count() > 1 {
            if !binary.exists() {
                return Err(AgentError::VersionDetectionFailed(format!(
                    "ACP binary '{}' not found; set --acp-agent-cmd or AH_ACP_AGENT_CMD",
                    binary.display()
                )));
            }

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let meta = std::fs::metadata(binary).map_err(|e| {
                    AgentError::VersionDetectionFailed(format!(
                        "Unable to read ACP binary metadata ({}): {}",
                        binary.display(),
                        e
                    ))
                })?;

                if meta.permissions().mode() & 0o111 == 0 {
                    return Err(AgentError::VersionDetectionFailed(format!(
                        "ACP binary '{}' is not executable; chmod +x or provide an executable path",
                        binary.display()
                    )));
                }
            }

            return Ok(binary.to_path_buf());
        }

        // Otherwise search PATH
        which::which(binary).map_err(|_| {
            AgentError::VersionDetectionFailed(format!(
                "ACP binary '{}' not found in PATH; set --acp-agent-cmd/AH_ACP_AGENT_CMD or install an ACP agent",
                binary.display()
            ))
        })
    }

    fn extract_semver(text: &str) -> Option<String> {
        // Accepts versions like 0.1.0, 1.2.3-beta.1, 2.0.0+meta
        Regex::new(r"(?m)(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z\.-]+)?)")
            .ok()
            .and_then(|re| re.captures(text))
            .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
    }

    /// Detect version for a specific launch command (binary + args)
    async fn detect_version_for_launch(
        &self,
        launch: &AcpLaunchCommand,
    ) -> AgentResult<AgentVersion> {
        let resolved_binary = self.resolve_binary_path(&launch.binary)?;

        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = Command::new(&resolved_binary);
        command.args(&launch.args).arg("--version");
        let output = crate::installed_version::detect_version_output(
            command,
            &resolved_binary.to_string_lossy(),
        )
        .await?;

        if !output.status.success() {
            return Err(AgentError::VersionDetectionFailed(format!(
                "{} --version exited with status {:?}",
                resolved_binary.display(),
                output.status.code()
            )));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}\n{}", stdout, stderr);

        let version = Self::extract_semver(&combined).ok_or_else(|| {
            AgentError::VersionDetectionFailed(
                "could not parse ACP binary version from --version output".to_string(),
            )
        })?;

        Ok(AgentVersion {
            version,
            commit: None,
            release_date: None,
        })
    }

    /// Detect version using a specific AgentLaunchConfig (honors --acp-agent-cmd overrides)
    pub async fn detect_version_for_config(
        &self,
        config: &AgentLaunchConfig,
    ) -> AgentResult<AgentVersion> {
        let launch = self.resolve_command(config)?;
        self.detect_version_for_launch(&launch).await
    }

    /// Build a JSON-RPC client connection to the spawned ACP binary over stdio using the SDK.
    ///
    /// This is a convenience for callers that need to speak ACP instead of parsing stdout.
    pub async fn attach_stdio_client<H>(
        &self,
        child: &mut tokio::process::Child,
        handler: H,
    ) -> AgentResult<(
        agent_client_protocol::ClientSideConnection,
        impl std::future::Future<Output = anyhow::Result<()>>,
    )>
    where
        H: agent_client_protocol::MessageHandler<agent_client_protocol::ClientSide>
            + Clone
            + 'static,
    {
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AgentError::ConfigurationError("failed to take child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AgentError::ConfigurationError("failed to take child stdout".into()))?;

        let (client_conn, client_io) = agent_client_protocol::ClientSideConnection::new(
            handler,
            stdin.compat_write(),
            stdout.compat(),
            |task| {
                tokio::task::spawn_local(task);
            },
        );

        Ok((client_conn, client_io))
    }
}

#[async_trait]
impl AgentExecutor for AcpAgent {
    fn name(&self) -> &'static str {
        "acp"
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        self.detect_version_for_launch(&self.default_command).await
    }

    async fn prepare_launch(&self, config: AgentLaunchConfig) -> AgentResult<Command> {
        let mut launch = self.resolve_command(&config)?;

        // We exec the Harbor-owned entrypoint (`ah tui acp-client`) so sandboxing
        // can wrap the ACP session while keeping Harbor in control of IO.
        let current_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("ah"));
        let mut cmd = Command::new(current_exe);
        cmd.arg("tui").arg("acp-client");
        if let Some(prompt) = &config.prompt {
            cmd.arg("--prompt").arg(prompt);
        }
        if let Some(model) = &config.model {
            cmd.arg("--model").arg(model);
        }
        // Both the OS cwd and `$PWD`. `ah tui acp-client` is our own Rust binary
        // and reads neither, but it re-spawns the real ACP agent through
        // `agent_init::spawn_agent_process`, which inherits this environment —
        // so a stale `PWD` here propagates straight into an npm/shell-wrapped
        // agent one hop later. See `ah_core::child_working_dir`.
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        // IMPORTANT: Do NOT set HOME for `ah tui acp-client` itself.
        //
        // HOME modification policy (see specs/Credentials-Management.md):
        // - `ah tui acp-client` inherits the user's HOME to discover its own config files
        // - Only the actual ACP agent (e.g., claude-code-acp, codex-acp) should run with
        //   a session-specific HOME when using custom credentials
        //
        // We pass the session home via --session-home argument so acp-client can set
        // HOME for the actual ACP agent spawn, not for itself.
        cmd.arg("--session-home").arg(&config.home_dir);

        // Set up agent-specific home directories for ACP wrappers.
        // These env vars are passed through to `ah tui acp-client` which forwards
        // them to the actual ACP agent binary.
        let binary_name =
            launch.binary.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();

        #[cfg(feature = "grok-build")]
        Self::prepare_grok_acp_launch(&mut launch, &config, &mut cmd).await?;

        let acp_command_line = launch.to_command_string();
        let credential_agent = Self::credential_agent(&binary_name, &launch.args);
        cmd.arg("--acp-agent-cmd").arg(&acp_command_line);

        // codex-acp: Set up CODEX_HOME
        let bridged_codex_home = if binary_name.contains("codex-acp") {
            let codex_home =
                crate::codex::prepare_session_codex_home(&config.home_dir, config.copy_credentials)
                    .await
                    .unwrap_or_else(|e| {
                        warn!("Failed to prepare CODEX_HOME: {}", e);
                        config.home_dir.join(".codex")
                    });
            cmd.env("CODEX_HOME", &codex_home);
            Some(codex_home)
        } else {
            None
        };

        // claude-code-acp: Set up Claude credentials in session home
        if binary_name.contains("claude-code-acp") || binary_name.contains("claude-acp") {
            if let Err(e) = crate::claude::prepare_session_claude_home(
                &config.home_dir,
                config.copy_credentials,
            )
            .await
            {
                warn!("Failed to prepare Claude home: {}", e);
            }
        }

        // opencode: Set up OpenCode data directory in session home
        // OpenCode uses XDG directories on every platform, so with the session
        // home as HOME (and XDG_DATA_HOME unset or pinned below it) it uses
        // $HOME/.local/share/opencode/ (`ah_core::agent_paths`).
        if binary_name == "opencode" {
            if let Err(e) = crate::opencode::prepare_session_opencode_home(
                &config.home_dir,
                config.copy_credentials,
            )
            .await
            {
                warn!("Failed to prepare OpenCode home: {}", e);
            }
        }

        for (k, v) in &config.env_vars {
            cmd.env(k, v);
        }

        // codex-acp: an isolated session home holds a copy of the user's
        // `config.toml`, whose hook trust is keyed by the user's paths, so
        // Codex would treat every hook the user trusted as new. The trust is
        // carried as the native adapter carries it (decision Q101), re-keyed
        // onto the bridged Codex's home; the bridge takes Codex configuration
        // only from its `CODEX_CONFIG` object, never from `-c` arguments, so
        // it travels there, merged into any object this launch already passes
        // (decision Q127 of `specs/Remote-LLM-Proxy-Placeholder-Logins.md`).
        if let Some(codex_home) = &bridged_codex_home {
            let carried = crate::codex_hook_trust::relocated_hook_states(
                codex_home,
                &crate::codex::user_hook_trust_origins(&config),
            );
            let existing = config
                .env_vars
                .iter()
                .rev()
                .find(|(key, _)| key == crate::codex_hook_trust::CODEX_ACP_CONFIG_ENV)
                .map(|(_, value)| std::ffi::OsString::from(value))
                .or_else(|| env::var_os(crate::codex_hook_trust::CODEX_ACP_CONFIG_ENV));
            if let Some(value) = crate::codex_hook_trust::merge_hook_states_into_codex_acp_config(
                existing.as_deref(),
                &carried,
            ) {
                cmd.env(crate::codex_hook_trust::CODEX_ACP_CONFIG_ENV, value);
            }
        }

        if let Some(api) = &config.api_server {
            cmd.env("ACP_LLM_API", api);
        }

        if let Some(key) = &config.api_key {
            cmd.env("ACP_LLM_API_KEY", key);
        }

        if let Some(prompt) = &config.prompt {
            cmd.env("ACP_INITIAL_PROMPT", prompt);
        }

        // Pass output configuration to the ACP client.
        // - non_interactive: Exit after first turn completes; hide task entry when using TUI
        // - output_format: Controls whether to use TUI (text) or JSON output
        if config.output_config.non_interactive {
            cmd.arg("--non-interactive");
        }
        cmd.arg("--output-format").arg(config.output_config.output_format.to_string());

        // Log output configuration for debugging
        debug!(
            "ACP agent output config: output_format={:?}, agent_ui_style={:?}, non_interactive={}",
            config.output_config.output_format,
            config.output_config.agent_ui_style,
            config.output_config.non_interactive
        );

        if let Some(snapshot_cmd) = &config.snapshot_cmd {
            cmd.env("ACP_SNAPSHOT_CMD", snapshot_cmd);
        }

        // Treat the direct-route switch as a Harbor-owned capability. Remove
        // any value supplied through generic agent environment overrides, then
        // restore the normalized flag only for an explicitly requested route
        // that also has a task-manager socket.
        cmd.env_remove(AH_TASK_MANAGER_DIRECT_SOCKET_ENV);
        cmd.env_remove(DIRECT_SOCKET_DAEMON_PID_FILE_ENV);
        cmd.env_remove(DIRECT_SOCKET_DAEMON_OBSERVED_ENV);
        for key in ah_core::task_manager_wire::AcpClientDaemon::ENV_KEYS {
            cmd.env_remove(key);
        }

        // Pass task manager socket path for direct event forwarding.
        if let Some(socket_path) = &config.task_manager_socket {
            cmd.arg("--task-manager-socket").arg(socket_path);

            // This capability belongs to Agent Harbor's `ah tui acp-client`
            // wrapper, not the delegated ACP agent. Make it an explicit
            // command entry so bounded sandbox environments retain the REST
            // executor's direct-event route. The ACP client removes this key
            // through `ACP_AGENT_FORBIDDEN_ENV_KEYS` before spawning the
            // untrusted agent process.
            if env::var(AH_TASK_MANAGER_DIRECT_SOCKET_ENV)
                .ok()
                .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            {
                cmd.env(AH_TASK_MANAGER_DIRECT_SOCKET_ENV, "1");
                // The daemon that owns a recorded launch's direct route, so
                // the wrapper can tell a daemon still starting from one that
                // is gone while it waits for the socket. Same capability, same
                // stripping before the vendor process.
                if let Some(pid_file) = env::var_os(DIRECT_SOCKET_DAEMON_PID_FILE_ENV)
                    .filter(|pid_file| !pid_file.is_empty())
                {
                    cmd.env(DIRECT_SOCKET_DAEMON_PID_FILE_ENV, pid_file);
                    // Whether the launch could see that daemon's state, which
                    // tells the wrapper's own view of it apart when no lock
                    // file is visible from there (`ah_core::task_manager_wire`).
                    if let Some(observed) = env::var_os(DIRECT_SOCKET_DAEMON_OBSERVED_ENV)
                        .filter(|observed| !observed.is_empty())
                    {
                        cmd.env(DIRECT_SOCKET_DAEMON_OBSERVED_ENV, observed);
                    }
                }
            } else if let Some(daemon) = ah_core::task_manager_wire::AcpClientDaemon::from_env() {
                // The daemon-client route's daemon, which `ah agent start`
                // resolved before its `AH_HOME` scrub (`AcpClientDaemon`).
                // Taken from this process only, never from the generic agent
                // overrides removed above, and stripped again before the
                // vendor process like the direct route's coordinates.
                for (key, value) in daemon.env_pairs() {
                    cmd.env(key, value);
                }
            }
        }

        // Keep IO attached for interactive usage; higher layers can still pipe
        // the stdio when recording sessions.
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        // Last: the agent starts from a cleared environment plus the base
        // allowlist and what the launch set above (`crate::launch_env`).
        crate::launch_env::clear_inherited_env(&mut cmd, credential_agent);
        Ok(cmd)
    }

    async fn copy_credentials(&self, _src_home: &Path, _dst_home: &Path) -> AgentResult<()> {
        // ACP clients delegate authentication to the external agent binary; no
        // credential copy is required at this layer.
        Ok(())
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let archive = home_dir.join("acp-session.tar.gz");
        export_directory(home_dir, &archive).await?;
        Ok(archive)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        import_directory(session_archive, home_dir).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        let text = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Prefer structured SessionEvent JSON emitted by ACP-aware clients.
            if let Ok(task_event) = serde_json::from_str::<SessionEvent>(trimmed) {
                events.extend(task_event_to_agent_events(task_event));
                continue;
            }

            if trimmed.to_ascii_lowercase().contains("error") {
                events.push(AgentEvent::Error {
                    message: trimmed.to_string(),
                });
            } else if trimmed.to_ascii_lowercase().starts_with("log:") {
                events.push(AgentEvent::Log {
                    level: "info".to_string(),
                    message: trimmed.trim_start_matches("log:").trim().to_string(),
                });
            } else {
                events.push(AgentEvent::Output {
                    content: trimmed.to_string(),
                });
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".acp")
    }

    fn credential_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

fn task_event_to_agent_events(task_event: SessionEvent) -> Vec<AgentEvent> {
    match task_event {
        SessionEvent::Thought { thought, .. } => {
            vec![AgentEvent::Thinking { content: thought }]
        }
        SessionEvent::Log { level, message, .. } => vec![AgentEvent::Log {
            level: level.to_string(),
            message,
        }],
        SessionEvent::ToolUse {
            tool_name,
            tool_args,
            ..
        } => {
            vec![AgentEvent::ToolUse {
                tool_name,
                arguments: tool_args,
            }]
        }
        SessionEvent::ToolResult {
            tool_name,
            tool_output,
            ..
        } => vec![
            AgentEvent::ToolUse {
                tool_name: tool_name.clone(),
                arguments: Value::String(tool_output.clone()),
            },
            AgentEvent::Output {
                content: tool_output,
            },
        ],
        SessionEvent::FileEdit { file_path, .. } => vec![AgentEvent::Output {
            content: format!("edited {}", file_path),
        }],
        SessionEvent::FileRead { file_path, .. } => vec![AgentEvent::Output {
            content: format!("read {}", file_path),
        }],
        SessionEvent::UserInput {
            author, content, ..
        } => vec![AgentEvent::Output {
            content: format!("{author}: {content}"),
        }],
        SessionEvent::Status { status, .. } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!("status: {}", status),
        }],
        SessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!("[sandbox] Starting {}: {}", execution_id, command),
        }],
        SessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!(
                "[sandbox] Completed {}: exit code {:?}",
                execution_id, exit_code
            ),
        }],
        SessionEvent::RawAcpMessage { method, .. } => vec![AgentEvent::Log {
            level: "debug".into(),
            message: format!("[raw_acp] {}", method.as_deref().unwrap_or("unknown")),
        }],
        // Fine-grained command trace events from the shim
        SessionEvent::CommandStart {
            execution_id,
            executable,
            pid,
            ..
        } => vec![AgentEvent::Log {
            level: "debug".into(),
            message: format!(
                "[cmd-trace] Started {} (pid={}): {}",
                execution_id, pid, executable
            ),
        }],
        SessionEvent::CommandChunk { execution_id, .. } => vec![AgentEvent::Log {
            level: "trace".into(),
            message: format!("[cmd-trace] Output chunk for {}", execution_id),
        }],
        SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ..
        } => vec![AgentEvent::Log {
            level: "debug".into(),
            message: format!(
                "[cmd-trace] Ended {}: exit_code={:?}, signal={:?}",
                execution_id, exit_code, signal
            ),
        }],
        SessionEvent::WorkspacePrepared { .. } => {
            // WorkspacePrepared is an internal event for TUI tracking, not an agent event.
            // Return an empty vec as this doesn't need to be sent to the agent.
            vec![]
        }
        SessionEvent::FileWrite {
            execution_id,
            file_path,
            bytes_written,
            is_create,
            ..
        } => vec![AgentEvent::Log {
            level: "debug".into(),
            message: format!(
                "[cmd-trace] FileWrite cmd={}: {} ({} bytes, create={})",
                execution_id, file_path, bytes_written, is_create
            ),
        }],
        // Agent message detected from PTY output (M7)
        SessionEvent::AgentMessage {
            content,
            is_thinking,
            ..
        } => {
            if is_thinking {
                vec![AgentEvent::Thinking { content }]
            } else {
                vec![AgentEvent::Output { content }]
            }
        }
        SessionEvent::Plan {
            entries, is_update, ..
        } => {
            let entries_str = entries
                .iter()
                .map(|e| {
                    format!(
                        "- [{}] {}",
                        format!("{:?}", e.status).to_lowercase(),
                        e.content
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            vec![AgentEvent::Log {
                level: "info".into(),
                message: format!(
                    "[plan{}] {} items:\n{}",
                    if is_update { " update" } else { "" },
                    entries.len(),
                    entries_str
                ),
            }]
        }
        SessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!(
                "[turn_complete] {} ({}/{} tokens)",
                stop_reason, input_tokens, output_tokens
            ),
        }],
        SessionEvent::SubAgent {
            sub_agent_id,
            event,
            ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!("[sub-agent {}] event: {:?}", sub_agent_id, event,),
        }],
        SessionEvent::Delegation {
            kind, description, ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!(
                "[delegation] {}: {}",
                kind,
                description.as_deref().unwrap_or("")
            ),
        }],
        SessionEvent::Orchestration {
            kind, description, ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!(
                "[orchestration] {}: {}",
                kind,
                description.as_deref().unwrap_or("")
            ),
        }],
        SessionEvent::LlmRequest {
            model,
            usage,
            is_session_tied,
            ..
        } => {
            let token_summary = usage
                .as_ref()
                .and_then(|usage| usage.input_tokens.zip(usage.output_tokens))
                .map(|(input_tokens, output_tokens)| {
                    format!("{input_tokens}/{output_tokens} tokens")
                })
                .unwrap_or_else(|| "tokens unavailable".to_string());
            vec![AgentEvent::Log {
                level: "info".into(),
                message: format!(
                    "[llm_request] {} ({}, session_tied={})",
                    model, token_summary, is_session_tied
                ),
            }]
        }
        SessionEvent::ContextFiles {
            kind, total_count, ..
        } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!("[context] {}: {} files", kind, total_count),
        }],
        SessionEvent::AgentQuestion { kind, prompt, .. } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!("[agent_question:{:?}] {}", kind, prompt),
        }],
        SessionEvent::SessionAccount { event, .. } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!(
                "[{}] {}",
                event.kind(),
                serde_json::to_string(&event).unwrap_or_default()
            ),
        }],
        SessionEvent::PriorityChanged { from, to, by, .. } => vec![AgentEvent::Log {
            level: "info".into(),
            message: format!("[priority] {from} -> {to} (by {by})"),
        }],
        // A usage record (LRC-AREQ1) feeds the viewers' usage ledgers; the
        // agent's event stream carries no counterpart.
        SessionEvent::LlmUsage { .. }
        | SessionEvent::AgentSessionReport { .. }
        | SessionEvent::CostLineage { .. }
        | SessionEvent::PreventedHalts { .. } => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::{
        AgentNotification, AgentRequest, AgentResponse, AgentSideConnection, Client,
        ClientNotification, ClientRequest, ClientResponse, ClientSideConnection, Error, ExtRequest,
        ExtResponse,
    };
    use serde_json::value::RawValue;
    use std::collections::HashMap;
    use std::future;
    use tempfile::TempDir;
    use tokio::io::{duplex, split};
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
    use uuid::Uuid;

    fn create_test_log(test_name: &str) -> PathBuf {
        let log_dir = std::env::temp_dir().join("ah_agents_test_logs");
        std::fs::create_dir_all(&log_dir).expect("create ACP test log directory");
        let log_path = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&log_path, format!("starting {test_name}\n")).expect("create ACP test log");
        log_path
    }

    /// The agent an ACP launch runs keeps its own credentials through the
    /// cleared environment, whether its program names it, the package a
    /// package runner runs does (the Manager's `npx
    /// @zed-industries/claude-code-acp`), or it is one of the agents whose
    /// binaries do not say "acp" (Copilot, Cursor's agent, Antigravity's
    /// `agy`, a Manager ACP kind). Only the program's file name and the
    /// runner's package count: an argument or a directory that mentions
    /// another agent hands it no credentials (fleet-review-1 finding 6).
    #[test]
    fn the_credential_agent_follows_the_acp_program() {
        for (program, args, expected) in [
            ("claude-code-acp", &[][..], "claude"),
            (
                "npx",
                &["-y", "@zed-industries/claude-code-acp@latest"][..],
                "claude",
            ),
            ("bunx", &["codex-acp@1.2.0"][..], "codex"),
            (
                "pnpm",
                &["dlx", "@zed-industries/claude-code-acp"][..],
                "claude",
            ),
            ("uvx", &["goose-acp==1.0"][..], "goose"),
            ("codex-acp", &[][..], "codex"),
            ("gemini", &["--experimental-acp"][..], "gemini"),
            ("copilot", &["--acp"][..], "copilot"),
            ("cursor-agent", &["acp"][..], "cursor-cli"),
            ("agy", &["--acp"][..], "antigravity"),
            ("agy.exe", &["--acp"][..], "antigravity"),
            ("/opt/agents/bin/Claude-Code-ACP", &[][..], "claude"),
            ("my-acp-agent", &["--stdio"][..], "acp"),
            // What only an argument or a directory says is not the agent.
            ("my-agent", &["--model", "claude-sonnet"][..], "acp"),
            ("/opt/claude-tools/my-agent", &[][..], "acp"),
            (
                "npx",
                &["-y", "my-agent", "--model", "claude-sonnet"][..],
                "acp",
            ),
            ("pnpm", &["exec", "claude-code-acp"][..], "claude"),
            ("npm", &["exec", "--", "@google/gemini-cli"][..], "gemini"),
            ("pnpm", &["install", "claude-code-acp"][..], "acp"),
            ("npx", &[][..], "acp"),
            // An option's value is not the package, wherever it points.
            (
                "npx",
                &["--cache", "/home/u/claude-cache", "my-agent"][..],
                "acp",
            ),
            ("npx", &["-c", "my-agent --model claude-sonnet"][..], "acp"),
            ("uvx", &["--from", "claude-tools", "my-agent"][..], "acp"),
            (
                "pnpm",
                &["--dir", "/srv/claude", "dlx", "my-agent"][..],
                "acp",
            ),
            (
                "npx",
                &[
                    "--registry",
                    "https://r.example",
                    "@zed-industries/claude-code-acp",
                ][..],
                "claude",
            ),
            (
                "npx",
                &["--registry=https://r.example", "-y", "codex-acp"][..],
                "codex",
            ),
            (
                "npx",
                &["-p", "@zed-industries/claude-code-acp", "claude-code-acp"][..],
                "claude",
            ),
            ("bun", &["x", "opencode-ai", "acp"][..], "opencode"),
            ("bun", &["run", "claude-code-acp"][..], "acp"),
            ("uv", &["tool", "run", "goose-acp>=1.0"][..], "goose"),
            (
                "pipx",
                &["run", "--spec", "claude-x", "my-agent"][..],
                "acp",
            ),
            ("yarn", &["dlx", "-p", "claude-x", "my-agent"][..], "acp"),
            ("npx", &["-y", "--", "@google/gemini-cli"][..], "gemini"),
            // A path or a URL names no registry package.
            ("npx", &["./tools/claude-code-acp"][..], "acp"),
            ("npx", &["github:someone/claude-code-acp"][..], "acp"),
            ("npx", &["@claude"][..], "acp"),
        ] {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            assert_eq!(
                AcpAgent::credential_agent(program, &args),
                expected,
                "{program} {args:?}"
            );
        }
    }

    /// Create a platform-appropriate mock executable that outputs a fixed string.
    ///
    /// On Unix, this creates a shell script with the shebang `#!/bin/sh`.
    /// On Windows, this creates a `.cmd` batch file.
    /// Returns the path to the created executable.
    fn create_mock_executable(dir: &Path, name: &str, script_body: &str) -> PathBuf {
        #[cfg(unix)]
        {
            let binary_path = dir.join(name);
            ah_test_process_tree::write_executable(&binary_path, script_body).unwrap();
            binary_path
        }
        #[cfg(windows)]
        {
            // On Windows, translate simple shell scripts to batch equivalents.
            // Supported patterns:
            //   "#!/bin/sh\necho <text>\n"
            //   "#!/bin/sh\nif [ \"$1\" = \"acp\" ]; ..."  (subcommand dispatch)
            let binary_path = dir.join(format!("{}.cmd", name));
            let batch = if script_body.contains("if [") {
                // Subcommand-style: accept "acp --version" -> emit version
                // The original shell script shifts past "acp" then checks --version
                "@echo off\r\nif \"%1\"==\"acp\" (\r\n  if \"%2\"==\"--version\" (\r\n    echo mock-agent version v0.2.3\r\n    exit /b 0\r\n  )\r\n)\r\nif \"%1\"==\"--version\" (\r\n  echo mock-agent version v0.2.3\r\n  exit /b 0\r\n)\r\necho missing args\r\nexit /b 1\r\n".to_string()
            } else {
                // Simple echo: extract the text after "echo "
                let echo_text = script_body
                    .lines()
                    .find(|l| l.starts_with("echo "))
                    .map(|l| l.trim_start_matches("echo ").trim())
                    .unwrap_or("0.0.0");
                format!("@echo off\r\necho {}\r\n", echo_text)
            };
            std::fs::write(&binary_path, batch).unwrap();
            binary_path
        }
    }

    fn command_args(cmd: &Command) -> Vec<String> {
        cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
    }

    fn command_envs(cmd: &Command) -> HashMap<String, String> {
        cmd.as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                Some((
                    key.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect()
    }

    /// Verifies ACP client initializes with custom binary and detects version.
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_client_initialization() {
        let temp = TempDir::new().expect("tempdir");
        let binary_path =
            create_mock_executable(temp.path(), "fake-acp-agent", "#!/bin/sh\necho 0.1.0\n");

        let agent = AcpAgent::with_binary(&binary_path);
        let config = AgentLaunchConfig::new(temp.path()).acp_binary(binary_path.clone());

        let cmd = agent.prepare_launch(config).await.expect("prepare_launch");
        let args: Vec<String> =
            cmd.as_std().get_args().map(|a| a.to_string_lossy().to_string()).collect();
        // `--acp-agent-cmd` carries a COMMAND STRING, not a bare path:
        // `to_command_string` single-quotes any token containing whitespace,
        // quotes, or a BACKSLASH so the value round-trips through
        // `shell_words::split`. Every Windows path contains backslashes, so
        // comparing against the raw path fails there while the value is
        // perfectly correct. Assert the round-trip instead — it is the actual
        // contract, and it holds on every platform.
        let idx = args
            .iter()
            .position(|a| a == "--acp-agent-cmd")
            .expect("prepare_launch must pass --acp-agent-cmd");
        let passed = &args[idx + 1];
        let parsed = ah_domain_types::agent::AcpLaunchCommand::from_command_string(passed)
            .expect("--acp-agent-cmd value must parse back into a launch");
        assert_eq!(
            parsed.binary, binary_path,
            "--acp-agent-cmd must round-trip to the agent binary; got {passed:?}"
        );

        let version = agent.detect_version().await.expect("detect_version");
        assert_eq!(version.version, "0.1.0");
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial(env)]
    async fn acp_wrapper_retains_requested_direct_task_manager_route() {
        let log_path = create_test_log("acp-wrapper-direct-task-manager-route");
        let temp = TempDir::new().expect("tempdir");
        let binary_path =
            create_mock_executable(temp.path(), "fake-acp-agent", "#!/bin/sh\necho 0.1.0\n");
        let socket_path = temp.path().join("task-manager.sock");
        let agent = AcpAgent::with_binary(&binary_path);

        let daemon_pid_file = temp.path().join("server.pid");
        let requested = {
            let _direct =
                crate::test_support::EnvVarGuard::set(AH_TASK_MANAGER_DIRECT_SOCKET_ENV, "true");
            let _owner = crate::test_support::EnvVarGuard::set(
                DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
                &daemon_pid_file,
            );
            let _observed =
                crate::test_support::EnvVarGuard::set(DIRECT_SOCKET_DAEMON_OBSERVED_ENV, "1");
            agent
                .prepare_launch(
                    AgentLaunchConfig::new(temp.path())
                        .acp_binary(binary_path.clone())
                        .task_manager_socket(&socket_path),
                )
                .await
                .expect("prepare direct-route ACP launch")
        };
        let unrequested = {
            let _direct =
                crate::test_support::EnvVarGuard::remove(AH_TASK_MANAGER_DIRECT_SOCKET_ENV);
            let _owner = crate::test_support::EnvVarGuard::set(
                DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
                &daemon_pid_file,
            );
            let _observed =
                crate::test_support::EnvVarGuard::set(DIRECT_SOCKET_DAEMON_OBSERVED_ENV, "1");
            agent
                .prepare_launch(
                    AgentLaunchConfig::new(temp.path())
                        .acp_binary(binary_path)
                        .env(AH_TASK_MANAGER_DIRECT_SOCKET_ENV, "1")
                        .env(
                            DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
                            daemon_pid_file.to_string_lossy(),
                        )
                        .env(DIRECT_SOCKET_DAEMON_OBSERVED_ENV, "1")
                        .task_manager_socket(&socket_path),
                )
                .await
                .expect("prepare ordinary ACP launch")
        };
        let requested_env = command_envs(&requested);
        let unrequested_env = command_envs(&unrequested);
        std::fs::write(
            &log_path,
            format!("requested_env={requested_env:?}\nunrequested_env={unrequested_env:?}\n"),
        )
        .expect("write ACP direct-route regression log");

        assert_eq!(
            requested_env.get(AH_TASK_MANAGER_DIRECT_SOCKET_ENV).map(String::as_str),
            Some("1"),
            "the Harbor-owned ACP wrapper lost the requested direct route; log={}",
            log_path.display()
        );
        assert!(
            !unrequested_env.contains_key(AH_TASK_MANAGER_DIRECT_SOCKET_ENV),
            "generic agent environment must not synthesize a direct route; log={}",
            log_path.display()
        );
        assert_eq!(
            requested_env.get(DIRECT_SOCKET_DAEMON_PID_FILE_ENV).map(String::as_str),
            Some(daemon_pid_file.to_string_lossy().as_ref()),
            "the wrapper must learn which daemon owns its requested route; log={}",
            log_path.display()
        );
        assert!(
            !unrequested_env.contains_key(DIRECT_SOCKET_DAEMON_PID_FILE_ENV),
            "the route's daemon coordinates travel only with the route itself; log={}",
            log_path.display()
        );
        assert_eq!(
            (
                requested_env.get(DIRECT_SOCKET_DAEMON_OBSERVED_ENV).map(String::as_str),
                unrequested_env.get(DIRECT_SOCKET_DAEMON_OBSERVED_ENV).map(String::as_str)
            ),
            (Some("1"), None),
            "whether the launch saw the daemon travels with the route's daemon, and only with \
             it; log={}",
            log_path.display()
        );
    }

    /// The daemon-client route's daemon (`AcpClientDaemon`), which
    /// `ah agent start` sets in its own environment past its `AH_HOME` scrub,
    /// reaches `ah tui acp-client` as both coordinates, and only from there:
    /// the same values in the generic agent overrides are dropped, and a
    /// launch on the direct route does not carry them.
    ///
    /// @tag acp
    /// @tag unit
    /// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::serial(env)]
    async fn acp_wrapper_is_handed_the_daemon_of_its_launch_on_the_daemon_client_route() {
        use ah_core::task_manager_wire::{
            ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV as SOCK, ACP_CLIENT_DAEMON_PID_FILE_ENV as PID,
        };
        let log_path = create_test_log("acp-wrapper-daemon-client-route-daemon");
        let temp = TempDir::new().expect("tempdir");
        let binary_path =
            create_mock_executable(temp.path(), "fake-acp-agent", "#!/bin/sh\necho 0.1.0\n");
        let socket_path = temp.path().join("task-manager.sock");
        let agent = AcpAgent::with_binary(&binary_path);
        let pid_file = temp.path().join("ah-home/server.pid");
        let control_sock = temp.path().join("ah-home/control.sock");

        let workdir = temp.path().to_path_buf();
        let prepare = |direct: bool, from_process: bool, overrides: bool| {
            let agent = &agent;
            let workdir = workdir.clone();
            let binary_path = binary_path.clone();
            let socket_path = socket_path.clone();
            let (pid_file, control_sock) = (pid_file.clone(), control_sock.clone());
            async move {
                let _direct = if direct {
                    crate::test_support::EnvVarGuard::set(AH_TASK_MANAGER_DIRECT_SOCKET_ENV, "1")
                } else {
                    crate::test_support::EnvVarGuard::remove(AH_TASK_MANAGER_DIRECT_SOCKET_ENV)
                };
                let (_pid, _sock) = if from_process {
                    (
                        crate::test_support::EnvVarGuard::set(PID, &pid_file),
                        crate::test_support::EnvVarGuard::set(SOCK, &control_sock),
                    )
                } else {
                    (
                        crate::test_support::EnvVarGuard::remove(PID),
                        crate::test_support::EnvVarGuard::remove(SOCK),
                    )
                };
                let mut config = AgentLaunchConfig::new(&workdir)
                    .acp_binary(binary_path)
                    .task_manager_socket(&socket_path);
                if overrides {
                    config = config
                        .env(PID, pid_file.to_string_lossy())
                        .env(SOCK, control_sock.to_string_lossy());
                }
                command_envs(&agent.prepare_launch(config).await.expect("prepare ACP launch"))
            }
        };
        let daemon_client = prepare(false, true, false).await;
        let from_overrides = prepare(false, false, true).await;
        let direct = prepare(true, true, false).await;
        std::fs::write(
            &log_path,
            format!(
                "daemon_client={daemon_client:?}\nfrom_overrides={from_overrides:?}\n\
                 direct={direct:?}\n"
            ),
        )
        .expect("write the test log");

        assert_eq!(
            (
                daemon_client.get(PID).map(String::as_str),
                daemon_client.get(SOCK).map(String::as_str)
            ),
            (
                Some(pid_file.to_string_lossy().as_ref()),
                Some(control_sock.to_string_lossy().as_ref())
            ),
            "the wrapper learns its launch's daemon; log={}",
            log_path.display()
        );
        for (name, env) in [
            ("generic overrides", &from_overrides),
            ("direct route", &direct),
        ] {
            assert!(
                !env.contains_key(PID) && !env.contains_key(SOCK),
                "{name}: no daemon coordinates for the daemon-client route; log={}",
                log_path.display()
            );
        }
    }

    /// Verifies the production `ah grok --acp` path prepares Grok-specific
    /// state before delegating to `ah tui acp-client`.
    #[cfg(feature = "grok-build")]
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_prepare_launch_sets_up_grok_home_and_proxy() {
        let home = TempDir::new().expect("home tempdir");
        let work = TempDir::new().expect("work tempdir");
        let proxy_url = "http://127.0.0.1:43827/v1";

        let agent = AcpAgent::new();
        let config = AgentLaunchConfig::new(home.path())
            .working_dir(work.path())
            .copy_credentials(false)
            .api_server(proxy_url)
            .api_key("xai-test-key")
            .acp_stdio_command_with_args("grok", ["agent", "stdio"]);

        let cmd = agent.prepare_launch(config).await.expect("prepare_launch");
        let args = command_args(&cmd);
        let envs = command_envs(&cmd);

        assert!(
            args.windows(2).any(|w| w == ["--session-home", home.path().to_str().unwrap()]),
            "expected --session-home for ACP agent, got args={args:?}"
        );

        let delegated = args
            .windows(2)
            .find_map(|w| (w[0] == "--acp-agent-cmd").then(|| w[1].clone()))
            .expect("delegated ACP command");
        let delegated =
            AcpLaunchCommand::from_command_string(&delegated).expect("parse delegated command");

        assert_eq!(delegated.binary, PathBuf::from("grok"));
        assert_eq!(delegated.args.first().map(String::as_str), Some("agent"));
        assert!(delegated.args.iter().any(|arg| arg == "--no-leader"));
        assert!(delegated.args.iter().any(|arg| arg == "--always-approve"));
        assert!(
            delegated.args.windows(2).any(|w| w == ["--cli-chat-proxy-base-url", proxy_url]),
            "expected Grok proxy CLI flag in delegated args, got {:?}",
            delegated.args
        );
        assert!(
            delegated.args.windows(2).any(|w| w == ["--xai-api-base-url", proxy_url]),
            "expected Grok xAI API base URL flag in delegated args, got {:?}",
            delegated.args
        );
        assert_eq!(delegated.args.last().map(String::as_str), Some("stdio"));

        let grok_home = home.path().join(".grok");
        assert_eq!(
            envs.get("GROK_HOME").map(String::as_str),
            Some(grok_home.to_str().unwrap())
        );
        assert_eq!(
            envs.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_API_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("XAI_API_KEY").map(String::as_str),
            Some("xai-test-key")
        );
        assert!(
            !envs.contains_key("HOME"),
            "ah tui acp-client wrapper must keep the user's HOME; got envs={envs:?}"
        );

        let grok_config = grok_home.join("config.toml");
        let config_content =
            tokio::fs::read_to_string(&grok_config).await.expect("read Grok config");
        assert!(config_content.contains("permission_mode = \"always-approve\""));
        assert!(config_content.contains("project_picker_disabled = true"));
    }

    #[cfg(feature = "grok-build")]
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_prepare_grok_session_launch_returns_direct_session_env() {
        let home = TempDir::new().expect("home tempdir");
        let work = TempDir::new().expect("work tempdir");
        let proxy_url = "http://127.0.0.1:43827/v1";
        let mut launch =
            AcpLaunchCommand::from_command_string("grok agent stdio").expect("parse command");
        let config = AgentLaunchConfig::new(home.path())
            .working_dir(work.path())
            .copy_credentials(false)
            .api_server(proxy_url)
            .api_key("xai-test-key");
        let mut env_vars = vec![
            ("FOO".to_string(), "bar".to_string()),
            ("GROK_HOME".to_string(), "/stale/grok".to_string()),
        ];

        AcpAgent::prepare_grok_acp_session_launch(&mut launch, &config, &mut env_vars)
            .await
            .expect("prepare Grok ACP session launch");

        assert_eq!(launch.binary, PathBuf::from("grok"));
        assert_eq!(launch.args.first().map(String::as_str), Some("agent"));
        assert!(launch.args.iter().any(|arg| arg == "--no-leader"));
        assert!(launch.args.iter().any(|arg| arg == "--always-approve"));
        assert!(
            launch.args.windows(2).any(|w| w == ["--cli-chat-proxy-base-url", proxy_url]),
            "expected Grok proxy CLI flag in delegated args, got {:?}",
            launch.args
        );
        assert!(
            launch.args.windows(2).any(|w| w == ["--xai-api-base-url", proxy_url]),
            "expected Grok xAI API base URL flag in delegated args, got {:?}",
            launch.args
        );
        assert_eq!(launch.args.last().map(String::as_str), Some("stdio"));

        let envs: HashMap<String, String> = env_vars.into_iter().collect();
        let grok_home = home.path().join(".grok");
        assert_eq!(envs.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(
            envs.get("GROK_HOME").map(String::as_str),
            Some(grok_home.to_str().unwrap())
        );
        assert_eq!(
            envs.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_API_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("GROK_MODELS_BASE_URL").map(String::as_str),
            Some(proxy_url)
        );
        assert_eq!(
            envs.get("XAI_API_KEY").map(String::as_str),
            Some("xai-test-key")
        );
    }

    /// Verifies prepare_launch forwards model selection to `ah tui acp-client`.
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_client_prepare_launch_propagates_model() {
        let temp = TempDir::new().expect("tempdir");
        let binary_path = temp.path().join("fake-acp-agent-model");

        // Lightweight script returning version string
        #[cfg(unix)]
        ah_test_process_tree::write_executable(&binary_path, "#!/bin/sh\necho 0.1.0\n").unwrap();
        #[cfg(not(unix))]
        std::fs::write(&binary_path, "#!/bin/sh\necho 0.1.0\n").unwrap();

        let agent = AcpAgent::with_binary(&binary_path);
        let config = AgentLaunchConfig::new(temp.path())
            .acp_binary(binary_path.clone())
            .model("gpt-5.2-codex");

        let cmd = agent.prepare_launch(config).await.expect("prepare_launch");
        let args: Vec<String> =
            cmd.as_std().get_args().map(|a| a.to_string_lossy().to_string()).collect();

        assert!(
            args.windows(2).any(|w| w == ["--model", "gpt-5.2-codex"]),
            "expected --model to be forwarded, got args={args:?}"
        );
    }

    /// Verifies version parsing handles noisy output with extra arguments.
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_version_parses_noisy_output_with_args() {
        let temp = TempDir::new().expect("tempdir");
        let binary_path = create_mock_executable(
            temp.path(),
            "fake-acp-agent-args",
            "#!/bin/sh\nif [ \"$1\" = \"acp\" ]; then shift; fi\nif [ \"$1\" = \"--version\" ]; then echo \"mock-agent version v0.2.3\"; exit 0; fi\necho \"missing args\"; exit 1\n",
        );

        let agent = AcpAgent::with_stdio_command(AcpLaunchCommand {
            binary: binary_path.clone(),
            args: vec!["acp".to_string()],
        });

        let version = agent.detect_version().await.expect("detect_version");
        assert_eq!(version.version, "0.2.3");
    }

    /// Verifies version detection respects command from launch config override.
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_version_honors_launch_config_command() {
        let temp = TempDir::new().expect("tempdir");
        let binary_path = create_mock_executable(
            temp.path(),
            "fake-acp-from-config",
            "#!/bin/sh\necho acp client v0.3.4\n",
        );

        // Default command would fail (acp-agent likely absent), so this exercises config override.
        let agent = AcpAgent::new();
        let config =
            AgentLaunchConfig::new(temp.path()).acp_stdio_command_with_args(&binary_path, ["acp"]);

        let version = agent
            .detect_version_for_config(&config)
            .await
            .expect("detect_version_for_config");
        assert_eq!(version.version, "0.3.4");
    }

    /// Verifies helpful error message when ACP binary is missing.
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_version_missing_binary_errors_cleanly() {
        let agent = AcpAgent::with_binary("/no/such/acp-agent");
        let err = agent.detect_version().await.unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("not found"),
            "expected helpful not-found error, got {msg}"
        );
    }

    /// Verifies structured SessionEvent JSON is preferred over raw output parsing.
    #[test]
    #[serial_test::parallel(env)]
    fn parse_output_prefers_structured_task_events() {
        let agent = AcpAgent::new();
        let task_event = SessionEvent::Thought {
            thought: "structured event".into(),
            reasoning: None,
            ts: Utc::now(),
        };
        let raw = serde_json::to_string(&task_event).expect("serialize");
        let parsed = agent.parse_output(raw.as_bytes()).expect("parse");
        assert!(matches!(
            parsed.first(),
            Some(AgentEvent::Thinking { content }) if content == "structured event"
        ));
    }

    /// Verifies ACP client can dispatch requests to a stub server.
    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn acp_client_basic_dispatch() {
        let local = tokio::task::LocalSet::new();

        local
            .run_until(async {
                #[derive(Clone)]
                struct StubClient;

                impl agent_client_protocol::MessageHandler<agent_client_protocol::ClientSide>
                    for StubClient
                {
                    fn handle_request(
                        &self,
                        request: AgentRequest,
                    ) -> impl std::future::Future<Output = Result<ClientResponse, Error>> {
                        match request {
                            AgentRequest::ExtMethodRequest(_req) => {
                                let response: ExtResponse =
                                    RawValue::from_string("true".into()).expect("raw value").into();
                                future::ready(Ok(ClientResponse::ExtMethodResponse(response)))
                            }
                            other => {
                                let _ = other;
                                future::ready(Err(Error::method_not_found()))
                            }
                        }
                    }

                    fn handle_notification(
                        &self,
                        _notification: AgentNotification,
                    ) -> impl std::future::Future<Output = Result<(), Error>> {
                        future::ready(Ok(()))
                    }
                }

                #[derive(Clone)]
                struct StubAgent;

                impl agent_client_protocol::MessageHandler<agent_client_protocol::AgentSide>
                    for StubAgent
                {
                    fn handle_request(
                        &self,
                        _request: ClientRequest,
                    ) -> impl std::future::Future<Output = Result<AgentResponse, Error>> {
                        future::ready(Err(Error::method_not_found()))
                    }

                    fn handle_notification(
                        &self,
                        _notification: ClientNotification,
                    ) -> impl std::future::Future<Output = Result<(), Error>> {
                        future::ready(Ok(()))
                    }
                }

                let (client_stream, agent_stream) = duplex(8 * 1024);
                let (client_reader, client_writer) = split(client_stream);
                let (agent_reader, agent_writer) = split(agent_stream);

                let (_client_conn, client_io) = ClientSideConnection::new(
                    StubClient,
                    client_writer.compat_write(),
                    client_reader.compat(),
                    |task| {
                        tokio::task::spawn_local(task);
                    },
                );
                let (agent_conn, agent_io) = AgentSideConnection::new(
                    StubAgent,
                    agent_writer.compat_write(),
                    agent_reader.compat(),
                    |task| {
                        tokio::task::spawn_local(task);
                    },
                );

                tokio::task::spawn_local(client_io);
                tokio::task::spawn_local(agent_io);

                let req = ExtRequest {
                    method: "ping".into(),
                    params: RawValue::from_string("{}".into()).unwrap().into(),
                };

                let response = agent_conn.ext_method(req).await.expect("ext method ok");
                assert_eq!(response.get(), "true");
            })
            .await;
    }
}
