// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agent behind an ACP client launch in remote mode (decision Q96,
//! `specs/Remote-LLM-Proxy-Launch.md` § "The ACP client").
//!
//! `ah agent start --agent acp --acp-agent-cmd "<command>"` (and `ah acp
//! client`) runs `ah tui acp-client`, which spawns the bridged agent
//! `<command>` as its child, with the session home as its `HOME` and
//! otherwise the client's own environment. The provider traffic of the
//! launch is therefore the bridged agent's, and the relay wraps the client
//! exactly as it wraps the agent of `ah <agent>`: the bridged agent inherits
//! the relay's `HTTPS_PROXY`, the trust variables and the placeholders. What
//! remote mode needs to know is *which* agent that is, so that the capture
//! session, the proxy host's account choice, the placeholders and the trust
//! variables are that agent's ([`resolve`]).
//!
//! Only the bridged agents whose remote-mode launch consists of variables
//! and a login file or variable are served ([`SERVED_BRIDGED_AGENTS`]): the
//! ACP client does not run the agent's own adapter, so an agent whose
//! remote-mode launch needs arguments or a configuration that adapter builds
//! (Goose's provider, Qwen Code's endpoint, Copilot's `--disable-builtin-mcps`,
//! cursor-agent's, Gemini CLI's and agy's session-scoped configuration) is
//! refused, as it is in a devcontainer or VM guest (decision Q65).

use std::path::{Path, PathBuf};

use ah_domain_types::{AcpLaunchCommand, AgentSoftware};

/// The bridged agents remote mode serves behind the ACP client (decision
/// Q96), with the ACP commands that name them.
pub const SERVED_BRIDGED_AGENTS: &[(AgentSoftware, &str)] = &[
    (AgentSoftware::Claude, "claude-code-acp, claude-agent-acp"),
    (AgentSoftware::Codex, "codex-acp"),
    (AgentSoftware::Opencode, "opencode acp"),
    (AgentSoftware::Grok, "grok agent stdio"),
];

/// Package runners that fetch and run an ACP adapter by its package name
/// (`npx @zed-industries/claude-code-acp`), each with the subcommand that
/// precedes the package, if any (`pnpm dlx <package>`).
const PACKAGE_RUNNERS: &[(&str, Option<&str>)] = &[
    ("npx", None),
    ("bunx", None),
    ("pnpx", None),
    ("pnpm", Some("dlx")),
    ("yarn", Some("dlx")),
    ("npm", Some("exec")),
    ("bun", Some("x")),
];

/// The package runner options that take a value as the next argument; the
/// value of `-p` / `--package` names the package to install, not the command.
const RUNNER_OPTIONS_WITH_VALUE: &[&str] = &["-p", "--package"];

/// The package runner options that run a shell command string
/// (`npm exec -c '<command>'`) instead of the package's command: what runs is
/// whatever the string names, so the invocation names no agent by its
/// package or its positional arguments.
const RUNNER_SHELL_OPTIONS: &[&str] = &["-c", "--call"];

/// The agent an ACP client launch bridges to, resolved from its
/// `--acp-agent-cmd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpBridge {
    /// The bridged agent: whose capture session, account, placeholders and
    /// trust variables the launch gets.
    pub agent: AgentSoftware,
    /// The command as given, for diagnostics.
    pub command: String,
    /// The agent's own CLI, when the bridged command runs it directly
    /// (`opencode acp`, `grok agent stdio`): `<binary> --version` is then the
    /// agent's version, which selects its credential-switching strategy. An
    /// adapter (`codex-acp`, `claude-code-acp`) has a version of its own, and
    /// a package runner would fetch the package to answer, so neither is
    /// asked; the agent's version is then unknown.
    pub agent_binary: Option<PathBuf>,
}

/// Why an ACP client launch cannot be served in remote mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeRefusal {
    /// The launch names no bridged command.
    NoCommand,
    /// The command does not parse.
    Unparsable(String),
    /// The command runs `ah`, whose own launch makes its own remote-mode
    /// decision for whatever agent it starts.
    NestedAh,
    /// The command names no known agent.
    Unknown { command: String },
    /// A known agent remote mode does not serve behind the ACP client.
    Unsupported {
        command: String,
        agent: AgentSoftware,
    },
}

impl BridgeRefusal {
    /// The diagnostic: what was refused, why, and which bridged commands are
    /// served.
    pub fn reason(&self) -> String {
        let why = match self {
            Self::NoCommand => "the launch names no bridged agent (`--acp-agent-cmd` or \
                                AH_ACP_AGENT_CMD), so the agent whose provider traffic the relay \
                                would carry is unknown"
                .to_string(),
            Self::Unparsable(error) => format!("its `--acp-agent-cmd` does not parse ({error})"),
            Self::NestedAh => "its `--acp-agent-cmd` runs `ah`, whose own launch decides remote \
                               mode for the agent it starts; launch that agent with `ah <agent>` \
                               instead"
                .to_string(),
            Self::Unknown { command } => format!(
                "its `--acp-agent-cmd` `{command}` names no agent Agent Harbor knows, so the \
                 relay cannot attribute its provider traffic to an agent's account"
            ),
            Self::Unsupported { command, agent } => format!(
                "its `--acp-agent-cmd` `{command}` bridges to `{agent}`, whose remote-mode launch \
                 needs arguments or a configuration its own adapter builds, which the ACP client \
                 does not run; launch it with `ah {agent}` instead",
                agent = agent.cli_arg()
            ),
        };
        format!("{why}. {}", served_set())
    }
}

/// The sentence naming the served bridged commands.
fn served_set() -> String {
    let listed: Vec<String> = SERVED_BRIDGED_AGENTS
        .iter()
        .map(|(agent, commands)| format!("{} ({commands})", agent.cli_arg()))
        .collect();
    format!(
        "Remote mode serves the ACP client bridged to {}, named by path or on PATH, or run \
         through npx, bunx, pnpx, pnpm dlx, yarn dlx, npm exec or bun x",
        listed.join(", ")
    )
}

/// Resolve the bridged command of an ACP client launch to the agent it runs
/// (decision Q96).
///
/// The command is split as the ACP client splits it
/// ([`AcpLaunchCommand::from_command_string`]). Its program, by file stem
/// (a path, a name on `PATH` and a Windows `.exe` resolve alike), names the
/// agent; a package runner (`npx`, `bunx`, `pnpx`, `pnpm dlx`, `yarn dlx`,
/// `npm exec`, `bun x`) names it by the command or package it runs, with any
/// npm scope and version removed (`@zed-industries/claude-code-acp@0.5` is
/// `claude-code-acp`). The agent must then be one of
/// [`SERVED_BRIDGED_AGENTS`].
pub fn resolve(acp_agent_cmd: Option<&str>) -> Result<AcpBridge, BridgeRefusal> {
    let command = acp_agent_cmd
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or(BridgeRefusal::NoCommand)?;
    let launch =
        AcpLaunchCommand::from_command_string(command).map_err(BridgeRefusal::Unparsable)?;
    let program = file_stem(&launch.binary).ok_or_else(|| BridgeRefusal::Unknown {
        command: command.to_string(),
    })?;
    if program == "ah" {
        return Err(BridgeRefusal::NestedAh);
    }
    let (name, runs_binary_directly) = match package_runner_target(&program, &launch.args) {
        Some(target) => (target, false),
        None if is_package_runner(&program) => {
            return Err(BridgeRefusal::Unknown {
                command: command.to_string(),
            });
        }
        None => (program.clone(), true),
    };
    if name == "ah" {
        return Err(BridgeRefusal::NestedAh);
    }
    let agent = agent_named(&name).ok_or_else(|| BridgeRefusal::Unknown {
        command: command.to_string(),
    })?;
    if !SERVED_BRIDGED_AGENTS.iter().any(|(served, _)| *served == agent) {
        return Err(BridgeRefusal::Unsupported {
            command: command.to_string(),
            agent,
        });
    }
    Ok(AcpBridge {
        agent,
        command: command.to_string(),
        agent_binary: (runs_binary_directly && name == agent.cli_arg()).then_some(launch.binary),
    })
}

/// The agent an ACP command bridges to, whether or not remote mode serves it
/// behind an ACP bridge: the local account selection of an ACP server's
/// adapter chooses among that agent's accounts (`specs/ACP.md`
/// § "Credentials"). `None` for a command that names no agent Agent Harbor
/// knows, or one that runs `ah`.
pub fn bridged_agent(acp_agent_cmd: &str) -> Option<AgentSoftware> {
    match resolve(Some(acp_agent_cmd)) {
        Ok(bridge) => Some(bridge.agent),
        Err(BridgeRefusal::Unsupported { agent, .. }) => Some(agent),
        Err(_) => None,
    }
}

/// The file stem of `path` (`/nix/store/…/bin/codex-acp` and `codex-acp.exe`
/// are `codex-acp`).
fn file_stem(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .or_else(|| name.strip_suffix(".cmd"))
        .unwrap_or(name);
    (!stem.is_empty()).then(|| stem.to_string())
}

fn is_package_runner(program: &str) -> bool {
    PACKAGE_RUNNERS.iter().any(|(runner, _)| *runner == program)
}

/// The command or package a package runner runs, by name: the first
/// argument after the runner's subcommand that is not an option (or an
/// option's value), else the `--package` it installs. `None` for a program
/// that is not a package runner, or a runner invocation without either.
fn package_runner_target(program: &str, args: &[String]) -> Option<String> {
    let (_, subcommand) = PACKAGE_RUNNERS.iter().find(|(runner, _)| *runner == program)?;
    let mut rest = args.iter();
    if let Some(subcommand) = subcommand {
        // `pnpm dlx`, `yarn dlx`, `npm exec`, `bun x`: anything else is not a
        // runner invocation (`npm install`), so names no agent.
        let first = rest.find(|arg| !arg.starts_with('-'))?;
        if first != subcommand && !(program == "npm" && first == "x") {
            return None;
        }
    }
    let mut package = None;
    while let Some(arg) = rest.next() {
        if arg == "--" {
            continue;
        }
        let option = arg.split_once('=').map_or(arg.as_str(), |(option, _)| option);
        if RUNNER_SHELL_OPTIONS.contains(&option) {
            return None;
        }
        if let Some((option, value)) = arg.split_once('=') {
            if option == "--package" {
                package = Some(value.to_string());
            }
            if option.starts_with('-') {
                continue;
            }
        }
        if RUNNER_OPTIONS_WITH_VALUE.contains(&arg.as_str()) {
            let value = rest.next()?;
            if arg == "-p" || arg == "--package" {
                package = Some(value.clone());
            }
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        return Some(package_name(arg));
    }
    package.map(|package| package_name(&package))
}

/// The bare name of an npm package spec: its scope and version removed
/// (`@zed-industries/codex-acp@0.3.1` is `codex-acp`).
fn package_name(spec: &str) -> String {
    let unscoped = match spec.strip_prefix('@') {
        Some(scoped) => scoped.split_once('/').map_or(scoped, |(_, name)| name),
        None => spec,
    };
    let name = unscoped.split_once('@').map_or(unscoped, |(name, _)| name);
    file_stem(Path::new(name)).unwrap_or_else(|| name.to_string())
}

/// The agent an ACP command or package name runs: the ACP client's own
/// mapping of known bridges ([`ah_domain_types::model_defaults::acp_agent`],
/// also used for the session's agent label), then the package names the
/// agents are published under.
fn agent_named(name: &str) -> Option<AgentSoftware> {
    let as_command = AcpLaunchCommand {
        binary: PathBuf::from(name),
        args: Vec::new(),
    };
    ah_domain_types::model_defaults::acp_agent(&as_command).or(match name {
        "claude-acp" => Some(AgentSoftware::Claude),
        "opencode-ai" => Some(AgentSoftware::Opencode),
        "gemini-cli" => Some(AgentSoftware::Gemini),
        "qwen-code" => Some(AgentSoftware::Qwen),
        "cursor-agent" => Some(AgentSoftware::CursorCli),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(command: &str) -> AgentSoftware {
        resolve(Some(command))
            .unwrap_or_else(|error| panic!("{command}: {error:?}"))
            .agent
    }

    #[test]
    #[serial_test::parallel(env)]
    fn known_adapters_resolve_by_name_and_by_path() {
        for (command, expected) in [
            ("claude-code-acp", AgentSoftware::Claude),
            ("claude-agent-acp", AgentSoftware::Claude),
            ("claude-acp", AgentSoftware::Claude),
            (
                "/nix/store/abc-claude-code-acp/bin/claude-code-acp",
                AgentSoftware::Claude,
            ),
            ("codex-acp", AgentSoftware::Codex),
            ("/opt/agents/codex-acp --flag", AgentSoftware::Codex),
            ("codex-acp.exe", AgentSoftware::Codex),
            ("opencode acp", AgentSoftware::Opencode),
            (
                "/usr/local/bin/opencode acp --port 0",
                AgentSoftware::Opencode,
            ),
            ("opencode-local acp", AgentSoftware::Opencode),
            ("grok agent stdio", AgentSoftware::Grok),
            ("'/path with space/grok' agent stdio", AgentSoftware::Grok),
        ] {
            assert_eq!(agent(command), expected, "{command}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn package_runner_adapters_resolve_by_package_or_command() {
        for (command, expected) in [
            ("npx @zed-industries/claude-code-acp", AgentSoftware::Claude),
            (
                "npx -y @zed-industries/claude-code-acp@0.5.1",
                AgentSoftware::Claude,
            ),
            (
                "npx --yes @agentclientprotocol/claude-agent-acp",
                AgentSoftware::Claude,
            ),
            (
                "bunx @zed-industries/codex-acp@latest",
                AgentSoftware::Codex,
            ),
            ("pnpx @zed-industries/codex-acp", AgentSoftware::Codex),
            ("pnpm dlx @zed-industries/codex-acp", AgentSoftware::Codex),
            (
                "yarn dlx @zed-industries/claude-code-acp",
                AgentSoftware::Claude,
            ),
            (
                "npm exec -- @zed-industries/codex-acp",
                AgentSoftware::Codex,
            ),
            ("npm x @zed-industries/codex-acp", AgentSoftware::Codex),
            ("bun x opencode-ai acp", AgentSoftware::Opencode),
            (
                "npx -p @zed-industries/claude-code-acp claude-code-acp",
                AgentSoftware::Claude,
            ),
            (
                "npx --package=@zed-industries/codex-acp",
                AgentSoftware::Codex,
            ),
            (
                "/usr/bin/npx opencode-ai@1.19.0 acp",
                AgentSoftware::Opencode,
            ),
        ] {
            assert_eq!(agent(command), expected, "{command}");
        }
    }

    /// Only the agent's own CLI is asked its version; an adapter or a
    /// package runner is not (the runner would fetch the package to answer).
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_agents_own_cli_is_its_version_source() {
        let bridge = resolve(Some("/opt/bin/opencode acp")).expect("opencode");
        assert_eq!(
            bridge.agent_binary,
            Some(PathBuf::from("/opt/bin/opencode"))
        );
        assert_eq!(
            resolve(Some("grok agent stdio")).expect("grok").agent_binary,
            Some(PathBuf::from("grok"))
        );
        for command in [
            "codex-acp",
            "claude-code-acp",
            "opencode-local acp",
            "npx opencode-ai acp",
            "bunx @zed-industries/codex-acp",
        ] {
            assert_eq!(
                resolve(Some(command)).expect(command).agent_binary,
                None,
                "{command}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unknown_and_empty_commands_are_refused_naming_the_served_set() {
        for command in [
            "mock-agent --scenario s.yaml",
            "/usr/bin/my-wrapper",
            "env FOO=1 claude-code-acp",
            "npx",
            "npx -y",
            "npm install @zed-industries/codex-acp",
            "pnpm add @zed-industries/codex-acp",
            // A shell string runs whatever it names, not the package.
            "npx -c my-wrapper @zed-industries/claude-code-acp",
            "npm exec --call=my-wrapper -- @zed-industries/codex-acp",
        ] {
            let refusal = resolve(Some(command)).expect_err(command);
            assert!(
                matches!(refusal, BridgeRefusal::Unknown { .. }),
                "{command}: {refusal:?}"
            );
            let reason = refusal.reason();
            assert!(reason.contains(command), "{reason}");
            for (agent, commands) in SERVED_BRIDGED_AGENTS {
                assert!(
                    reason.contains(agent.cli_arg()) && reason.contains(commands),
                    "{reason}"
                );
            }
        }
        for command in [None, Some(""), Some("   ")] {
            let refusal = resolve(command).expect_err("no command");
            assert_eq!(refusal, BridgeRefusal::NoCommand);
            assert!(
                refusal.reason().contains("--acp-agent-cmd"),
                "{}",
                refusal.reason()
            );
        }
        assert!(matches!(
            resolve(Some("claude-code-acp 'unterminated")),
            Err(BridgeRefusal::Unparsable(_))
        ));
    }

    /// A bridge to `ah` would start another launch that decides remote mode
    /// for itself; it is refused rather than attributed to anything.
    #[test]
    #[serial_test::parallel(env)]
    fn a_nested_ah_launch_is_refused() {
        for command in [
            "ah agent start --agent claude",
            "/usr/bin/ah tui acp-client",
            "npx ah claude",
        ] {
            let refusal = resolve(Some(command)).expect_err(command);
            assert_eq!(refusal, BridgeRefusal::NestedAh, "{command}");
            assert!(
                refusal.reason().contains("ah <agent>"),
                "{}",
                refusal.reason()
            );
        }
    }

    /// Known agents whose remote-mode launch needs their own adapter are
    /// refused, naming the agent and `ah <agent>`.
    #[test]
    #[serial_test::parallel(env)]
    fn agents_not_served_behind_the_acp_client_are_refused() {
        for (command, refused) in [
            ("goose acp", AgentSoftware::Goose),
            ("gemini --experimental-acp", AgentSoftware::Gemini),
            (
                "npx @google/gemini-cli --experimental-acp",
                AgentSoftware::Gemini,
            ),
            ("qwen --experimental-acp", AgentSoftware::Qwen),
            ("npx @qwen-code/qwen-code --acp", AgentSoftware::Qwen),
            ("copilot --acp", AgentSoftware::Copilot),
            ("cursor-agent acp", AgentSoftware::CursorCli),
            ("agy", AgentSoftware::AntiGravity),
        ] {
            let refusal = resolve(Some(command)).expect_err(command);
            assert_eq!(
                refusal,
                BridgeRefusal::Unsupported {
                    command: command.to_string(),
                    agent: refused
                },
                "{command}"
            );
            let reason = refusal.reason();
            assert!(
                reason.contains(&format!("ah {}", refused.cli_arg())),
                "{reason}"
            );
        }
    }
}
