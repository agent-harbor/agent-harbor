// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real-agent matrix harness of Shared Agent Configuration
//! (`specs/Shared-Agent-Configuration/README.md`): the rows of every launcher
//! agent, the hermetic launch of one through the real `ah <agent>`, and the
//! records the checks read. SAC-M8's matrix (`agent_config_sac_m8.rs`) and
//! SAC-M16's `AGENTS.md` measurement (`agent_config_sac_m16.rs`) run on it;
//! each suite says what one run sets up through [`RunFixture`] (the
//! configuration, the workspace, files in the agent's private home, the
//! prompt and the stand-in's script) and judges the evidence itself.
//!
//! What every run shares, whichever suite asks for it (the SAC-M8 module
//! documentation gives the measurements behind each point):
//!
//! - **The stand-in provider.** The model provider is the one thing
//!   replaced: every launch is routed, through Agent Harbor's own transparent
//!   request capture, to `llm-api-proxy test-server` playing the suite's
//!   scenario ([`StandIn`]), with dummy credentials only ([`Credential`]).
//!   The capture routes every host of the agent's provider model to the
//!   stand-in ([`standin_routes`]) and, in every process its connect shim
//!   loads into, refuses any other non-local connection
//!   (`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED=1`). No row is launched
//!   without the command-trace shim ([`capture_shim`]): without it `ah`
//!   launches a native agent uncaptured, straight to its real provider.
//! - **The operator's host is not touched.** `ah` runs with a cleared
//!   environment and scratch homes ([`launch_env`]), under a private session
//!   bus that activates no keyring ([`SessionBus`]), and the operator's agent
//!   login files are watched by their metadata only, before and after each
//!   run ([`snapshot_operator_files`]).
//! - **Rows that are never started.** ZCode is never run on these hosts
//!   (operator rule; no `zcode` probe is made, since one may open its GUI),
//!   and Muse is reported blocked ([`MUSE_BLOCKED`]).
//!
//! A test binary that includes this module declares the common modules it
//! uses at its root: `failure_log`, `private_tmux` and `installed_agent`.

#![allow(dead_code)] // each including test binary uses the part it needs

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::failure_log::FailureLog;
use crate::installed_agent;
use crate::private_tmux;

/// What one suite's run of one agent sets up. [`recorded_run`] and
/// [`run_agent`] read it; the harness itself adds only what every run needs
/// (the row's dummy login, the folder trust a TUI asks for, the stand-in,
/// the private environment and session bus).
pub trait RunFixture {
    /// The directory under `$CARGO_TARGET_TMPDIR` the suite's runs share
    /// (`sac-m8`, `sac-m16`).
    fn suite_dir(&self) -> &'static str;
    /// The variable whose comma-separated matrix names select the rows to
    /// run; the others are reported skipped as not selected.
    fn select_env(&self) -> &'static str;
    /// The run's record key within one nextest run: one per agent and
    /// variant, so the tests of a suite that read the same run share it.
    fn key(&self, case: &Case) -> String;
    /// How the agent is given [`Self::prompt`].
    fn drive(&self, case: &Case) -> Drive;
    /// The line the agent is given: the launch's prompt, or the line typed
    /// into its TUI ([`Drive::Tui`]).
    fn prompt(&self, case: &Case) -> String;
    /// The user configuration, `$AH_HOME/config.toml`.
    fn config(&self, case: &Case, dirs: &RunDirs) -> String;
    /// Create the workspace, a git repository, in `dirs.workspace`.
    fn create_workspace(&self, case: &Case, dirs: &RunDirs);
    /// Write the suite's own files into the agent's private home
    /// (`$AH_HOME/agents/<agent>`) before the launch.
    fn seed_agent_home(&self, _case: &Case, _agent_home: &Path) {}
    /// The directory the agent starts in (`ah --cwd`): the workspace unless
    /// the suite says otherwise.
    fn cwd(&self, _case: &Case, dirs: &RunDirs) -> PathBuf {
        dirs.workspace.clone()
    }
    /// The stand-in's scenario (`specs/Scenario-Format.md`).
    fn scenario(&self, case: &Case, dirs: &RunDirs) -> String;
    /// More `llm-api-proxy test-server` arguments for this run.
    fn standin_args(&self, _case: &Case) -> Vec<String> {
        Vec::new()
    }
    /// Variables the launch's environment gets after the harness's own (a
    /// later entry wins): SAC-M16 phase 2c points `AH_LLM_API_PROXY_BIN` at
    /// a wrapper that hands the capture wrapper a proxy-delivery spec, to
    /// measure an agent's read injection before its record is `supported`.
    fn extra_launch_env(&self, _case: &Case, _dirs: &RunDirs) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// `1` makes a launcher agent that is not installed fail a matrix test
/// instead of being reported skipped.
pub const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

/// The command's name for every agent but those whose own slash command of
/// that name would shadow it ([`Case::command`]): SAC-AREQ1's own example,
/// typed as `/review src/lib.rs`.
pub const COMMAND: &str = "review";

/// How long one agent's turn may take, launch to exit.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// How long the stand-in may take to announce its port.
pub const STANDIN_START_TIMEOUT: Duration = Duration::from_secs(30);

/// Why the Muse row is not run. Operator decision of 2026-12-11: Muse's login
/// is to be imported into Agent Harbor's credential vault by SAC-M15
/// (`issues/2026-10-17-ah-credentials-has-no-provider-for-muse-code.org`);
/// until then the row is not run, is reported partial and waiting on SAC-M15,
/// and SAC-M8 does not wait for it. The stand-in route stays closed for the
/// reason observed on 2026-12-09 with Muse 1.4.15 (below).
pub const MUSE_BLOCKED: &str = "partial, waiting on SAC-M15 (operator decision 2026-12-11): \
     Muse has no login on this host that `ah muse` can use (`ah credentials` has no Muse \
     provider: issues/2026-10-17-ah-credentials-has-no-provider-for-muse-code.org), and \
     SAC-M15 imports Muse's login into Agent Harbor's credential vault; SAC-M8 does not wait \
     for it. Nor can the row run against the stand-in: Muse 1.4.15 runs as a statically \
     linked binary (`.muse-wrapped`), which the capture's connect redirect cannot reach (its \
     shim loads only into dynamically linked processes, and Agent Harbor connect-redirects \
     Muse only from the Muse campaign's M9: Muse.md § Monitoring transport policy), and it \
     has no base-URL variable; launched once with a dummy META_API_KEY (2026-12-09) it \
     bypassed the capture and the stand-in and sent the dummy key to its real provider \
     (api.meta.ai), which rejected it. So the row is never started, not even for --version";

/// The prefix of every dummy credential value a row gives its agent: the
/// launch-environment test holds every credential variable to it, so a real
/// key cannot slip into a row.
pub const DUMMY_PREFIX: &str = "dummy-sacm8";

/// Copilot CLI's sandbox placeholder prefix (`openshell:resolve:env:`): a
/// token in this form is taken as it is, with no account check.
pub const COPILOT_PLACEHOLDER_PREFIX: &str = "openshell:resolve:env:";
/// The Copilot row's dummy GitHub token, in the placeholder form.
pub const COPILOT_DUMMY_TOKEN: &str = "openshell:resolve:env:dummy-sacm8-github";

/// Whether `value` is one of the harness's dummy credentials: it starts with
/// [`DUMMY_PREFIX`], after Copilot CLI's placeholder prefix where it has one.
pub fn is_dummy_credential(value: &str) -> bool {
    value
        .strip_prefix(COPILOT_PLACEHOLDER_PREFIX)
        .unwrap_or(value)
        .starts_with(DUMMY_PREFIX)
}

/// Every variable through which one of the matrix's agents takes a provider
/// credential. None of them is passed from the runner's environment to a
/// launch; a row sets only its own dummy values ([`Credential::Dummy`]).
pub const PROVIDER_CREDENTIAL_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_COPILOT_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "OPENCODE_API_KEY",
    "AMP_API_KEY",
    "XAI_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "META_API_KEY",
    "MINIMAX_API_KEY",
];

/// The agents' own switches away from an OS keyring, set on every launch (a
/// variable is read only by its own agent): Muse's credential backend
/// (`specs/3rd-Party-Agents/Muse.md` § Credentials) and Cursor CLI's
/// credential store. The private session bus covers the agents that have no
/// switch.
pub const KEYRING_BACKEND_ENV: &[(&str, &str)] = &[
    ("TBH_CREDENTIAL_BACKEND", "file"),
    ("AGENT_CLI_CREDENTIAL_STORE", "memory"),
];

/// How a case is given the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drive {
    /// The launch's prompt, `ah <agent> --non-interactive … "/review src/lib.rs"`:
    /// the agent's headless mode, which expands a command where the agent's
    /// measured form says it does (Commands.md § "Native forms").
    Headless,
    /// Typed into the agent's TUI in a private tmux server: OpenCode's
    /// `opencode run "/<name>"` sends the text unparsed (measured
    /// 2026-12-04), and Copilot CLI expands a skill only in its interactive
    /// session (`--prompt "/<name> …"` sent the line literally, measured on
    /// 1.0.105, 2026-12-08), so only their TUIs show whether the command
    /// expands. Gemini CLI, Cursor CLI and Grok Build expand a command only at
    /// the start of a turn, and `ah`'s headless launch puts the session
    /// preamble there (Commands.md "A command as the launch prompt"; their
    /// headless runs sent the line unexpanded, 2026-12-09), so they are typed
    /// into too. The line is typed; giving it as the interactive launch's
    /// prompt is [`Drive::TuiPrompt`], the launch-prompt test's run.
    Tui,
    /// The agent's TUI launched with the line as the interactive launch's
    /// prompt (`ah <agent> … "/<name> src/lib.rs"` without
    /// `--non-interactive`), nothing typed by the harness: the launch-prompt
    /// test ([`sac_m8_launch_prompt_command_expands_in_real_agent`]) of a row
    /// driven through its TUI. The agent has no system-prompt channel, so its
    /// first turn carries the session preamble, and `ah`'s recorder types the
    /// line into the TUI as a turn of its own once that turn has ended. Before
    /// that, `ah` put the preamble in front of this prompt in one turn, and
    /// Copilot CLI then invoked the skill with an empty `$ARGUMENTS`
    /// (2026-12-08,
    /// `issues/2026-12-08-a-launch-prompt-that-is-a-command-loses-its-arguments-behind-the-session-preamble.org`).
    TuiPrompt,
}

/// What a case's agent is given to authenticate with (the module
/// documentation's "The stand-in provider"). Never a real credential.
#[derive(Clone, Copy, Debug)]
pub enum Credential {
    /// Dummy values only: each `(variable, value)` is set on the launch (every
    /// value starts with [`DUMMY_PREFIX`]), and `seed` writes a synthetic
    /// login file into the private home where the agent takes one.
    Dummy {
        env: &'static [(&'static str, &'static str)],
        seed: Seed,
    },
    /// The row is not run: the agent will not run against the stand-in with
    /// dummy credentials (the observed reason), or waits on other work (Muse:
    /// SAC-M15). It is reported blocked by name with this reason, never as
    /// passed.
    Blocked(&'static str),
    /// Never run (the reason is the skip's).
    Never(&'static str),
}

/// A synthetic login file a row writes into the private agent home before the
/// launch ([`seed_login`]). Each holds dummy values only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seed {
    None,
    /// Antigravity CLI's structured Google sign-in file
    /// (`.gemini/antigravity-cli/antigravity-oauth-token`), with a dummy
    /// access and refresh token; the stand-in answers the token refresh and
    /// user-info calls.
    AntigravityOauth,
    /// MiniMax Code's Token Plan key route: `.minimax/config.yaml` with
    /// `minimaxModelSource: minimax_api_key` and a dummy
    /// `minimax_api.apiKey` (MiniMax-Code.md § Credentials, item 2: the key
    /// is read from there, not from `MINIMAX_API_KEY`). `ah` merges its own
    /// settings into the file.
    MinimaxApiKey,
}

/// One agent of the plan's matrix.
#[derive(Clone, Copy, Debug)]
pub struct Case {
    /// The plan's name for the agent.
    pub name: &'static str,
    /// `ah <launcher>`.
    pub launcher: &'static str,
    /// The agent's program name.
    pub program: &'static str,
    /// The launchers' binary override (`ah_agents::binary_resolver`).
    pub binary_env: &'static str,
    /// The cheapest model, where the agent takes a model flag and the
    /// cheapest one is known on this host's login.
    pub model: Option<&'static str>,
    /// A model set through the shared configuration
    /// (`agent-config.agents.<agent>.model`) instead of the launch's
    /// `--model`; its report line is checked against the model the captured
    /// requests name.
    pub config_model: Option<ConfigModel>,
    /// The fixture command's name for this agent: [`COMMAND`], unless one of
    /// the agent's own slash commands has that name and would run instead.
    pub command: &'static str,
    pub drive: Drive,
    pub credential: Credential,
    /// The agent's provider model, whose hosts the capture routes to the
    /// stand-in ([`standin_routes`]).
    pub software: AgentSoftware,
    /// The stand-in's `--agent-type`: which agent's tool names and wire
    /// quirks it answers with.
    pub standin_agent: &'static str,
    /// Settings (not credentials) the launch needs to reach the stand-in.
    pub extra_env: &'static [(&'static str, &'static str)],
    /// Why the launch-prompt case ([`Drive::TuiPrompt`]) of a row driven
    /// through its TUI expects the line in the first turn, behind the session
    /// preamble, rather than typed by the recorder as a turn of its own: the
    /// installed version is outside the agent's verified TUI-injection range,
    /// so the conditions of Configuration.md § "The launch prompt of an
    /// `assembly` launch" do not hold (observed, with the agent's version).
    /// The case is still run, and [`launch_prompt_check`] holds it to that
    /// fallback: the line must not be lost.
    pub launch_prompt_behind_preamble: Option<&'static str>,
}

/// A per-agent model of the fixture configuration
/// (`[agent-config.agents.<agent>] model = "<model>"`).
#[derive(Clone, Copy, Debug)]
pub struct ConfigModel {
    /// The agent table's name: the `--agent` spelling.
    pub agent: &'static str,
    pub model: &'static str,
}

impl ConfigModel {
    /// The launch report's key of the setting.
    pub fn report_key(&self) -> String {
        format!("agent-config.agents.{}.model", self.agent)
    }
}

pub const MATRIX: &[Case] = &[
    Case {
        name: "claude",
        launcher: "claude",
        program: "claude",
        binary_env: "AH_CLAUDE_BINARY",
        model: Some("haiku"),
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        credential: Credential::Dummy {
            env: &[("ANTHROPIC_API_KEY", "dummy-sacm8-anthropic")],
            seed: Seed::None,
        },
        software: AgentSoftware::Claude,
        standin_agent: "claude-code",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "codex",
        launcher: "codex",
        program: "codex",
        binary_env: "AH_CODEX_BINARY",
        model: Some("gpt-6-luna"),
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        credential: Credential::Dummy {
            // `codex exec` reads `CODEX_API_KEY`, its interactive session
            // `OPENAI_API_KEY` (Codex.md § Credentials).
            env: &[
                ("OPENAI_API_KEY", "dummy-sacm8-openai"),
                ("CODEX_API_KEY", "dummy-sacm8-openai"),
            ],
            seed: Seed::None,
        },
        software: AgentSoftware::Codex,
        standin_agent: "codex",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "gemini",
        launcher: "gemini",
        program: "gemini",
        binary_env: "AH_GEMINI_BINARY",
        model: Some("gemini-2.5-flash-lite"),
        config_model: None,
        command: COMMAND,
        drive: Drive::Tui,
        credential: Credential::Dummy {
            env: &[("GEMINI_API_KEY", "dummy-sacm8-gemini")],
            seed: Seed::None,
        },
        software: AgentSoftware::Gemini,
        standin_agent: "gemini-cli",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "copilot",
        launcher: "copilot",
        program: "copilot",
        binary_env: "AH_COPILOT_BINARY",
        model: None,
        // The row pins its model through the shared configuration, so the
        // per-agent model setting's report line is checked too: every
        // request of the command's turn must name it. (On the operator's
        // login, 2026-12-08, Copilot CLI ran its Auto router instead:
        // issues/2026-12-08-copilot-cli-runs-on-auto-though-the-launch-reports-its-configured-model-delivered.org.)
        config_model: Some(ConfigModel {
            agent: "copilot",
            model: "claude-haiku-4.5",
        }),
        // Copilot CLI's own `/review` (its code-review agent) runs instead of
        // a skill named `review` (measured on 1.0.105, 2026-12-08), so the
        // launch reports that command unsupported; the row types a name no
        // built-in shadows, so the delivered skill is observed.
        command: "sacm8-review",
        drive: Drive::Tui,
        // A token in Copilot CLI's sandbox-placeholder form is accepted
        // without the account check at `api.github.com` and sent as the
        // bearer to `api.githubcopilot.com` (GitHub-Copilot-CLI.md
        // § Credentials; the remote LLM proxy's device launch uses the same
        // form), which the capture routes to the stand-in.
        credential: Credential::Dummy {
            env: &[("COPILOT_GITHUB_TOKEN", COPILOT_DUMMY_TOKEN)],
            seed: Seed::None,
        },
        software: AgentSoftware::Copilot,
        standin_agent: "copilot",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "cursor-agent",
        launcher: "cursor",
        program: "cursor-agent",
        binary_env: "AH_CURSOR_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Tui,
        // An auth token (not an API key, whose hosted validation the stand-in
        // cannot answer) puts Cursor CLI on its file-credential path in the
        // private home; `AH_CURSOR_FORCE_HTTP1_AGENT` (below) writes the
        // `network.useHttp1ForAgent` setting the capture's HTTP/1.1 relay to
        // the stand-in needs (`crates/ah-agents/src/cursor.rs`
        // `configure_mock_cli_config`; the remote matrix sets the same).
        credential: Credential::Dummy {
            env: &[
                ("CURSOR_AUTH_TOKEN", "dummy-sacm8-cursor"),
                ("CURSOR_API_KEY", "dummy-sacm8-cursor"),
            ],
            seed: Seed::None,
        },
        software: AgentSoftware::CursorCli,
        standin_agent: "cursor",
        extra_env: &[("AH_CURSOR_FORCE_HTTP1_AGENT", "1")],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "opencode",
        launcher: "opencode",
        program: "opencode",
        binary_env: "AH_OPENCODE_BINARY",
        model: Some("anthropic/claude-haiku-4-5"),
        config_model: None,
        command: COMMAND,
        drive: Drive::Tui,
        // OpenCode on its Anthropic provider: the stand-in answers the
        // Messages API that `api.anthropic.com` (one of OpenCode's routed
        // hosts) serves; OpenCode Zen's `/inference/…` gateway paths have no
        // stand-in route.
        credential: Credential::Dummy {
            env: &[("ANTHROPIC_API_KEY", "dummy-sacm8-anthropic")],
            seed: Seed::None,
        },
        software: AgentSoftware::Opencode,
        standin_agent: "opencode",
        // OpenCode installs its plugins' dependencies with npm at start;
        // with every outside connection refused that waits out npm's
        // retries (about 70 s, measured 2026-12-09), so npm stays offline.
        extra_env: &[("npm_config_offline", "true")],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "amp",
        launcher: "amp",
        program: "amp",
        binary_env: "AH_AMP_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        credential: Credential::Dummy {
            env: &[("AMP_API_KEY", "dummy-sacm8-amp")],
            seed: Seed::None,
        },
        software: AgentSoftware::Amp,
        standin_agent: "amp",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "grok",
        launcher: "grok",
        program: "grok",
        binary_env: "AH_GROK_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Tui,
        credential: Credential::Dummy {
            env: &[
                ("XAI_API_KEY", "dummy-sacm8-xai"),
                ("GROK_CODE_XAI_API_KEY", "dummy-sacm8-xai"),
            ],
            seed: Seed::None,
        },
        software: AgentSoftware::Grok,
        standin_agent: "grok",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "muse",
        launcher: "muse",
        program: "muse",
        binary_env: "AH_MUSE_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        credential: Credential::Blocked(MUSE_BLOCKED),
        software: AgentSoftware::Muse,
        standin_agent: "muse",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "zcode",
        launcher: "zcode",
        program: "zcode",
        binary_env: "AH_ZCODE_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        credential: Credential::Never("operator rule: zcode is never run on this host"),
        software: AgentSoftware::Zcode,
        standin_agent: "zcode",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "mcode",
        launcher: "minimax-code",
        program: "mcode",
        binary_env: "AH_MCODE_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        credential: Credential::Dummy {
            env: &[("MINIMAX_API_KEY", "dummy-sacm8-minimax")],
            seed: Seed::MinimaxApiKey,
        },
        software: AgentSoftware::MinimaxCode,
        standin_agent: "minimax-code",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
    Case {
        name: "agy",
        launcher: "agy",
        program: "agy",
        binary_env: "AH_ANTIGRAVITY_BINARY",
        model: None,
        config_model: None,
        command: COMMAND,
        drive: Drive::Headless,
        // Antigravity CLI takes no API key (AntiGravity.md § Credentials):
        // it starts on a synthetic Google sign-in (`Seed::AntigravityOauth`).
        // It loads its rules only under the experiment flag the stand-in's
        // `listExperiments` answer turns on (`ANTIGRAVITY_EXPERIMENT_FLAGS`
        // in llm-api-proxy, measured 2026-12-12).
        credential: Credential::Dummy {
            env: &[],
            seed: Seed::AntigravityOauth,
        },
        software: AgentSoftware::AntiGravity,
        standin_agent: "agy",
        extra_env: &[],
        launch_prompt_behind_preamble: None,
    },
];

// ---------------------------------------------------------------------------
// The host: installed agents, logins, and the snapshot of the operator's files.
// ---------------------------------------------------------------------------

/// The operator's home, read from the environment the test runs in.
pub fn operator_home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
}

pub fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// The program that runs `case`: the launchers' override seam, else the
/// host's installed agent, else the development shell's pinned one
/// ([`installed_agent::installed_agent_program`] gives the order and why).
pub fn agent_program(case: &Case) -> Option<PathBuf> {
    installed_agent::installed_agent_program(case.program, case.binary_env)
}

/// The agent's version line, or `None` when it does not answer `--version`.
pub fn probe_version(program: &Path) -> Option<String> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .reliable_output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then(|| text.lines().next().unwrap().to_string())
}

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A row's dummy credential, as given to its launch.
pub struct LaunchCredential {
    /// The variables `ah` is given, each holding a dummy value.
    pub env: Vec<(String, String)>,
    /// The synthetic login file to write into the private home.
    pub seed: Seed,
    /// What the credential is, for the log and the outcome.
    pub how: String,
}

/// The dummy credential of `credential`, or the reason the row is not run.
pub fn launch_credential(credential: Credential) -> Result<LaunchCredential, String> {
    match credential {
        Credential::Never(reason) => Err(reason.to_string()),
        Credential::Blocked(reason) => Err(format!("BLOCKED: {reason}")),
        Credential::Dummy { env, seed } => {
            let mut how: Vec<String> = env.iter().map(|(name, _)| name.to_string()).collect();
            if seed != Seed::None {
                how.push(format!("{seed:?} login file"));
            }
            Ok(LaunchCredential {
                env: env
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                seed,
                how: format!("dummy values only ({})", how.join(", ")),
            })
        }
    }
}

/// Write `seed`'s synthetic login file into the private agent home
/// `agent_home` (`$AH_HOME/agents/<agent>`, the home `--home-isolation
/// isolated` gives the agent). Every value in it is a dummy.
pub fn seed_login(seed: Seed, agent_home: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    match seed {
        Seed::None => {}
        Seed::AntigravityOauth => {
            // The structured sign-in Antigravity CLI writes itself
            // (`tests/e2e-tests/acp-client-runs-scenario/src/test_credentials.rs`
            // seeds the same shape for the native-TUI matrix).
            let path = agent_home.join(".gemini/antigravity-cli/antigravity-oauth-token");
            std::fs::create_dir_all(path.parent().expect("a parent"))
                .expect("the login's directory");
            let login = serde_json::json!({
                "auth_method": "consumer",
                "token": {
                    "access_token": format!("{DUMMY_PREFIX}-google-access"),
                    "token_type": "Bearer",
                    "refresh_token": format!("{DUMMY_PREFIX}-google-refresh"),
                    "expiry": "2099-01-01T00:00:00Z"
                }
            });
            std::fs::write(&path, serde_json::to_vec_pretty(&login).unwrap())
                .expect("write the login");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("the login's mode");
        }
        Seed::MinimaxApiKey => {
            let path = agent_home.join(".minimax/config.yaml");
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("the data directory");
            std::fs::write(
                &path,
                format!(
                    "minimaxModelSource: minimax_api_key\nminimax_api:\n  apiKey: {DUMMY_PREFIX}-minimax\n"
                ),
            )
            .expect("write the configuration");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("the configuration's mode");
        }
    }
}

/// The operator's login files and agent configuration, under the operator's
/// home, that a run must leave as they were. Directories are walked; logs,
/// caches, transcripts and history (written by the operator's own sessions
/// at any time) are not part of it. Only their metadata is read (see
/// [`snapshot_operator_files`]): the harness never opens an operator login.
pub const WATCHED: &[&str] = &[
    ".claude/.credentials.json",
    ".claude/settings.json",
    ".claude/CLAUDE.md",
    ".claude/commands",
    ".claude/agents",
    ".claude/rules",
    ".codex/auth.json",
    ".codex/config.toml",
    ".codex/AGENTS.md",
    ".codex/agents",
    ".codex/prompts",
    ".gemini/oauth_creds.json",
    ".gemini/settings.json",
    ".gemini/GEMINI.md",
    ".gemini/commands",
    ".gemini/agents",
    ".gemini/extensions",
    ".gemini/antigravity-cli/antigravity-oauth-token",
    ".gemini/config",
    ".copilot/config.json",
    ".copilot/hooks",
    ".copilot/agents",
    ".copilot/instructions",
    ".config/gh/hosts.yml",
    ".cursor/cli-config.json",
    ".cursor/hooks.json",
    ".cursor/commands",
    ".cursor/rules",
    ".config/cursor",
    ".config/opencode/opencode.json",
    ".config/opencode/AGENTS.md",
    ".config/opencode/plugins",
    ".config/opencode/agents",
    ".config/opencode/commands",
    ".local/share/opencode/auth.json",
    ".config/amp",
    ".local/share/amp/secrets.json",
    ".local/share/amp/accounts.json",
    ".local/share/amp/accounts",
    ".grok/auth.json",
    ".grok/config.toml",
    ".grok/commands",
    ".grok/rules",
    ".grok/hooks",
    ".config/muse",
    ".minimax/auth",
    ".minimax/config.yaml",
    ".config/agent-harbor/credentials/accounts.toml",
];

/// Names never descended into or recorded while walking a watched directory.
pub const UNWATCHED_NAMES: &[&str] = &[
    "logs",
    "log",
    "cache",
    "tmp",
    "sessions",
    "projects",
    "history",
    "node_modules",
    "brain",
    "annotations",
    "backups",
    "file-history",
    "shell-snapshots",
];

pub type Snapshot = BTreeMap<PathBuf, String>;

/// A file's identity without its content: size, mode, inode and modification
/// time. A rewrite (even of the same bytes, as a token refresh or a config
/// save does) changes the time or the inode, a replacement the inode.
pub fn metadata_stamp(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt as _;
    format!(
        "file size={} mode={:o} ino={} mtime={}.{:09}",
        meta.len(),
        meta.mode(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec()
    )
}

/// The watched files' metadata ([`metadata_stamp`]). The contents are never
/// read: they are the operator's logins.
pub fn snapshot_operator_files() -> Snapshot {
    fn walk(path: &Path, depth: usize, into: &mut Snapshot) {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        if meta.is_file() {
            into.insert(path.to_path_buf(), metadata_stamp(&meta));
        } else if meta.is_dir() && depth < 4 {
            let Ok(entries) = std::fs::read_dir(path) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if UNWATCHED_NAMES.contains(&name.as_str()) || name.ends_with(".log") {
                    continue;
                }
                walk(&entry.path(), depth + 1, into);
            }
        } else if meta.file_type().is_symlink() {
            let target =
                std::fs::read_link(path).map(|t| t.display().to_string()).unwrap_or_default();
            into.insert(path.to_path_buf(), format!("symlink -> {target}"));
        }
    }
    let home = operator_home();
    let mut snapshot = Snapshot::new();
    for relative in WATCHED {
        walk(&home.join(relative), 0, &mut snapshot);
    }
    snapshot
}

pub fn snapshot_changes(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut changes = Vec::new();
    for (path, digest) in before {
        match after.get(path) {
            None => changes.push(format!("removed: {}", path.display())),
            Some(now) if now != digest => changes.push(format!("changed: {}", path.display())),
            Some(_) => {}
        }
    }
    for path in after.keys().filter(|path| !before.contains_key(*path)) {
        changes.push(format!("created: {}", path.display()));
    }
    changes
}

// ---------------------------------------------------------------------------
// One run of one agent, shared by the tests of a suite.
// ---------------------------------------------------------------------------

/// What happened when an agent was reached.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Outcome {
    /// Not installed (the test fails under `AH_TEST_REQUIRE_REAL_AGENTS`).
    NotInstalled { reason: String },
    /// Installed but not run, for the reason given (not selected, or the
    /// operator rule that never runs ZCode).
    Skipped {
        version: Option<String>,
        reason: String,
    },
    /// Installed but not run, for the row's reason ([`Credential::Blocked`]).
    /// Reported by name as `BLOCKED`, never as passed.
    Blocked { version: String, reason: String },
    /// Launched; the evidence is under `root`.
    Ran {
        version: String,
        /// The dummy credential the launch was given.
        credential: String,
        root: PathBuf,
        exit_code: Option<i32>,
        timed_out: bool,
        operator_files_changed: Vec<String>,
        leftover_processes: Vec<String>,
        drive: String,
        /// The launch's command lines, as written to `<root>/argv.json`.
        #[serde(default)]
        argv: LaunchArgv,
    },
}

/// The command lines of one launch, recorded so a run shows what each
/// process was actually given (issues/2026-12-08-copilot-cli-runs-on-auto-
/// though-the-launch-reports-its-configured-model-delivered.org: whether
/// `--model` reached Copilot CLI's interactive launch).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LaunchArgv {
    /// The command the harness ran: the session-bus wrapper, `ah` and its
    /// arguments.
    pub launched: Vec<String>,
    /// Every distinct command line seen among the run's processes while it
    /// ran (`ah`, the capture wrapper, the agent and its children), sampled
    /// from `/proc`, in the order first seen.
    pub processes: Vec<Vec<String>>,
}

/// The most distinct process command lines a run records.
pub const MAX_RECORDED_ARGV: usize = 64;

impl LaunchArgv {
    /// The recorded command lines that run the agent's program: its
    /// executable is the program, or an interpreter whose script is (a Node
    /// agent runs as `node …/<program>`).
    pub fn agent_lines(&self, program: &str) -> Vec<String> {
        const INTERPRETERS: &[&str] = &["node", "bun", "deno", "python", "python3"];
        let names = |arg: &String, wanted: &str| {
            Path::new(arg)
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains(wanted))
        };
        let is_interpreter = |arg: &String| {
            Path::new(arg)
                .file_name()
                .is_some_and(|name| INTERPRETERS.contains(&name.to_string_lossy().as_ref()))
        };
        self.processes
            .iter()
            .filter(|argv| match argv.as_slice() {
                [first, ..] if names(first, program) => true,
                [first, script, ..] => is_interpreter(first) && names(script, program),
                _ => false,
            })
            .map(|argv| argv.join(" "))
            .collect()
    }

    /// Whether the agent itself has started: a recorded command line runs
    /// its program ([`Self::agent_lines`]) for more than a version probe
    /// (`ah` and the harness run `<program> --version` before the launch).
    pub fn agent_started(&self, program: &str) -> bool {
        self.agent_lines(program).iter().any(|line| {
            let args: Vec<&str> = line.split_whitespace().collect();
            !args.ends_with(&["--version"]) && !args.ends_with(&["-v"])
        })
    }

    /// Add the command lines of this run's live processes: those whose
    /// command line or environment names `root` (only this run starts them).
    pub fn sample(&mut self, root: &Path) {
        if self.processes.len() >= MAX_RECORDED_ARGV {
            return;
        }
        for (_, argv) in run_processes(root) {
            if !argv.is_empty() && !self.processes.contains(&argv) {
                self.processes.push(argv);
                if self.processes.len() >= MAX_RECORDED_ARGV {
                    return;
                }
            }
        }
    }
}

/// The live processes started by the run under `root`, other than this
/// test: `(pid, argv)`. A process belongs to the run when its command line
/// or environment names the run directory.
pub fn run_processes(root: &Path) -> Vec<(u32, Vec<String>)> {
    let needle = root.display().to_string();
    let me = std::process::id();
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        let read = |name: &str| std::fs::read(entry.path().join(name)).unwrap_or_default();
        let cmdline = read("cmdline");
        let environ = read("environ");
        let mentions = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains(&needle);
        if mentions(&cmdline) || mentions(&environ) {
            let argv = cmdline
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            found.push((pid, argv));
        }
    }
    found
}

/// Names the runs to read instead of this nextest run's: a run recorded
/// under `$CARGO_TARGET_TMPDIR/<suite_dir>/<id>/` is read back, not launched
/// again, so a suite's checks can be judged again without an agent.
pub const REUSE_RUN_ENV: &str = "AH_SAC_MATRIX_RUN";

/// The directory one nextest run's agent runs of a suite share
/// (`$CARGO_TARGET_TMPDIR/<suite_dir>/<run>`; [`REUSE_RUN_ENV`] names
/// another run).
pub fn run_base(suite_dir: &str) -> PathBuf {
    let run = non_empty_env(REUSE_RUN_ENV)
        .or_else(|| non_empty_env("NEXTEST_RUN_ID"))
        .unwrap_or_else(|| format!("pid-{}", std::process::id()));
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(suite_dir).join(run);
    std::fs::create_dir_all(&base).expect("the matrix's run directory");
    base
}

/// The run of `case` that `fixture` sets up, recorded under its key
/// ([`RunFixture::key`]): launched by the first test that reaches it in this
/// nextest run, read back by the others.
pub fn recorded_run(case: &Case, fixture: &dyn RunFixture, log: &mut FailureLog) -> Outcome {
    let base = run_base(fixture.suite_dir());
    let key = fixture.key(case);
    let lock_path = base.join(format!("{key}.lock"));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .expect("the agent's lock file");
    lock.lock().expect("lock the agent's run");
    let record = base.join(format!("{key}.json"));
    if let Ok(bytes) = std::fs::read(&record) {
        let outcome: Outcome = serde_json::from_slice(&bytes).expect("a recorded run");
        log.note(&format!(
            "{key}: reusing the run recorded in {}",
            record.display()
        ));
        return outcome;
    }
    let outcome = run_agent(case, &base.join(&key), fixture, log);
    std::fs::write(&record, serde_json::to_vec_pretty(&outcome).unwrap()).expect("record the run");
    outcome
}

/// The scratch layout of one run.
pub struct RunDirs {
    pub root: PathBuf,
    pub source_home: PathBuf,
    pub ah_home: PathBuf,
    /// The workspace, `<tmp>/ws`: outside the operator's home (see
    /// [`hermetic_workspace`]), and copied to `<root>/ws` as evidence when the
    /// run ends ([`scrub`]).
    pub workspace: PathBuf,
    pub capture: PathBuf,
    pub hooks: PathBuf,
    pub recordings: PathBuf,
    /// The launch's private `TMPDIR` (0700) under `/tmp`, which also holds the
    /// private session bus's socket and the workspace. It is outside `root`
    /// and short, because a Unix socket path is limited to about 100 bytes and
    /// `root` is deep in the target directory.
    pub tmp: PathBuf,
}

impl RunDirs {
    pub fn create(root: &Path) -> Self {
        if root.exists() {
            std::fs::remove_dir_all(root).expect("clear a stale run directory");
        }
        // `/tmp`, not the runner's `TMPDIR` or the target directory: an
        // agent reads instruction files in every ancestor of the directory it
        // starts in, and the target directory is inside the operator's home
        // ([`hermetic_workspace`]).
        let tmp = tempfile::Builder::new()
            .prefix("sacm-")
            .tempdir_in("/tmp")
            .expect("the run's private TMPDIR")
            .keep();
        let dirs = Self {
            root: root.to_path_buf(),
            source_home: root.join("source-home"),
            ah_home: root.join("ah-home"),
            workspace: tmp.join("ws"),
            capture: root.join("capture"),
            hooks: root.join("hooks"),
            recordings: root.join("recordings"),
            tmp,
        };
        for dir in [
            &dirs.source_home,
            &dirs.ah_home,
            &dirs.workspace,
            &dirs.capture,
            &dirs.hooks,
            &dirs.recordings,
            &root.join("logs"),
        ] {
            std::fs::create_dir_all(dir).expect("create a run directory");
        }
        dirs
    }

    pub fn stdout(&self) -> PathBuf {
        self.root.join("ah.stdout")
    }

    pub fn stderr(&self) -> PathBuf {
        self.root.join("ah.stderr")
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.email=sac-m8@example.invalid",
            "-c",
            "user.name=SAC-M8",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// How a launch is kept off the operator's session bus (and with it the
/// Secret Service keyring that libsecret-based agents read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionBus {
    /// `dbus-run-session --config-file=<config> -- ah …`: a bus of the
    /// launch's own whose configuration ([`private_bus_config`]) names no
    /// service directory, so no keyring daemon can be activated on it.
    Private {
        dbus_run_session: PathBuf,
        config: PathBuf,
    },
    /// No `dbus-run-session` on the host: `DBUS_SESSION_BUS_ADDRESS` names a
    /// socket that does not exist, so a bus client fails to connect.
    Unreachable,
}

impl SessionBus {
    /// A private bus when `dbus-run-session` is on `path`; its configuration
    /// is written to `dirs.root` and its socket goes to `dirs.tmp`.
    pub fn for_run(dirs: &RunDirs, path: Option<&str>) -> Self {
        let Some(dbus_run_session) = path.and_then(|path| {
            std::env::split_paths(path)
                .map(|dir| dir.join("dbus-run-session"))
                .find(|candidate| candidate.is_file())
        }) else {
            return Self::Unreachable;
        };
        let config = dirs.root.join("session-bus.conf");
        std::fs::write(&config, private_bus_config(&dirs.tmp)).expect("write the bus config");
        Self::Private {
            dbus_run_session,
            config,
        }
    }

    /// The command prefix that runs `ah` under this bus.
    pub fn wrapper(&self) -> Vec<String> {
        match self {
            Self::Private {
                dbus_run_session,
                config,
            } => vec![
                dbus_run_session.display().to_string(),
                format!("--config-file={}", config.display()),
                "--".to_string(),
            ],
            Self::Unreachable => Vec::new(),
        }
    }
}

/// A session bus configuration with no `<servicedir>` and no
/// `<standard_session_servicedirs/>`: the bus serves only the clients that
/// connect to it and activates nothing, so `org.freedesktop.secrets` answers
/// `ServiceUnknown`. Its socket is created in `socket_dir`. The elements are
/// those of the D-Bus daemon's configuration format
/// (<https://dbus.freedesktop.org/doc/dbus-daemon.1.html>, "CONFIGURATION
/// FILE"); the policy is the stock session bus's.
pub fn private_bus_config(socket_dir: &Path) -> String {
    format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
        socket_dir.display()
    )
}

/// The environment `ah` runs with: nothing of the runner's own (its agent
/// session, its capture proxy, its session bus, its home, its XDG
/// directories, its provider credentials), only what the launch needs.
/// `inherited` is the runner's environment; only `PATH`, `USER` and
/// `LOGNAME` are taken from it. `standin` is the stand-in provider's address
/// (`http://127.0.0.1:<port>`): the capture routes every host of the agent's
/// provider model to it ([`standin_routes`]) and refuses every other
/// non-local connection.
pub fn launch_env(
    case: &Case,
    program: &Path,
    dirs: &RunDirs,
    credential: &LaunchCredential,
    bus: &SessionBus,
    standin: &str,
    inherited: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name("llm-api-proxy");
    let path = |p: &Path| p.display().to_string();
    let mut env: Vec<(String, String)> = vec![
        ("PATH".into(), inherited("PATH").unwrap_or_default()),
        ("TERM".into(), "xterm-256color".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("HOME".into(), path(&dirs.source_home)),
        ("_AH_TEST_HOME".into(), path(&dirs.source_home)),
        ("TMPDIR".into(), path(&dirs.tmp)),
        ("AH_HOME".into(), path(&dirs.ah_home)),
        ("AH_LOG_FILE".into(), path(&dirs.root.join("logs/ah.log"))),
        ("AH_RECORDINGS_DIR".into(), path(&dirs.recordings)),
        ("AH_REQUEST_CAPTURE".into(), "required".into()),
        ("AH_REQUEST_CAPTURE_OUT_DIR".into(), path(&dirs.capture)),
        ("AH_REQUEST_CAPTURE_BACKEND".into(), standin.to_string()),
        // Request fixtures, so the capture's request log keeps each request
        // whole and the per-request `plaintext/` files are kept after the
        // recorder has the events ([`request_bodies`]; LLM-Request-Capture.md
        // LRC-AREQ8): an ordinary session's log holds metadata only, and it
        // writes no `plaintext/`.
        ("AH_REQUEST_FIXTURES".into(), "1".into()),
        (
            "AH_REQUEST_CAPTURE_ROUTES".into(),
            standin_routes(case.software, standin),
        ),
        // A process carrying the capture's connect shim refuses a TCP
        // connection to a non-local address the redirect does not cover
        // rather than making it, so nothing of the launch reaches a real
        // provider or any other host.
        (
            "AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED".into(),
            "1".into(),
        ),
        ("AH_LLM_API_PROXY_BIN".into(), path(&proxy)),
        (case.binary_env.into(), path(program)),
    ];
    // The capture's connect shim, pinned to the file the preflight found
    // ([`capture_shim`], checked by [`run_agent`] before any launch), so `ah`
    // preloads exactly that one.
    if let Ok(shim) = capture_shim(proxy.parent().unwrap_or(Path::new("."))) {
        env.push(("AH_CMDTRACE_SHIM_PATH".into(), path(&shim)));
    }
    if *bus == SessionBus::Unreachable {
        env.push((
            "DBUS_SESSION_BUS_ADDRESS".into(),
            format!("unix:path={}", dirs.root.join("no-session-bus").display()),
        ));
    }
    env.extend(KEYRING_BACKEND_ENV.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    for name in ["USER", "LOGNAME"] {
        if let Some(value) = inherited(name).filter(|value| !value.trim().is_empty()) {
            env.push((name.into(), value));
        }
    }
    env.extend(credential.env.iter().cloned());
    env.extend(case.extra_env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    env
}

/// `AH_REQUEST_CAPTURE_ROUTES` for `software`: every host of its provider
/// model (`AgentSoftware::provider_model`, production and hermetic-test
/// hosts alike) goes to the stand-in at `standin`, as the route's upstream
/// and, for every host but a forward-only (sign-in) one, as its scripted
/// backend too (the shape `crates/ah-cli/tests/remote_agent_matrix.rs`'s
/// `capture_routes` uses), so neither inference nor any other request on
/// those hosts leaves the machine.
pub fn standin_routes(software: AgentSoftware, standin: &str) -> String {
    software
        .provider_model()
        .connect_redirect_hosts()
        .iter()
        .map(|host| {
            if host.forward_only {
                format!("{}={standin}", host.host)
            } else {
                format!("{}={standin},backend={standin}", host.host)
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// `ah`'s arguments for `case`: the launcher, the hermetic flags, the row's
/// model, the directory the agent starts in (`cwd`) and, unless the line is
/// typed into the TUI ([`Drive::Tui`]), `prompt` as the launch's prompt.
pub fn launch_args(case: &Case, cwd: &Path, drive: Drive, prompt: &str) -> Vec<String> {
    let headless = drive == Drive::Headless;
    let mut args = vec![case.launcher.to_string()];
    if headless {
        args.push("--non-interactive".into());
    }
    args.extend(
        [
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
        ]
        .map(String::from),
    );
    if let Some(model) = case.model {
        args.push("--model".into());
        args.push(model.into());
    }
    args.push("--cwd".into());
    args.push(cwd.display().to_string());
    // The line is the launch's prompt unless it is typed into the TUI.
    if drive != Drive::Tui {
        args.push(prompt.to_string());
    }
    args
}

/// Launch `case` with what `fixture` sets up, in the run directory `root`,
/// and collect its evidence.
pub fn run_agent(
    case: &Case,
    root: &Path,
    fixture: &dyn RunFixture,
    log: &mut FailureLog,
) -> Outcome {
    let select_env = fixture.select_env();
    if let Some(selected) = non_empty_env(select_env) {
        if !selected.split(',').any(|name| name.trim() == case.name) {
            return Outcome::Skipped {
                version: None,
                reason: format!("not selected ({select_env}={selected})"),
            };
        }
    }
    let drive = fixture.drive(case);
    let Some(program) = agent_program(case) else {
        return Outcome::NotInstalled {
            reason: format!(
                "{} is not installed (not on PATH, no {})",
                case.program, case.binary_env
            ),
        };
    };
    if let Credential::Never(reason) = case.credential {
        // Not even `--version`: a ZCode probe may open its GUI.
        return Outcome::Skipped {
            version: None,
            reason: reason.to_string(),
        };
    }
    if let Credential::Blocked(_) = case.credential {
        // Not even `--version`: a blocked row's program is never started
        // (Muse's static binary is out of the capture's reach, and one of its
        // launches reached its real provider with a dummy key).
        return Outcome::Blocked {
            version: "not probed".to_string(),
            reason: launch_credential(case.credential).err().unwrap_or_default(),
        };
    }
    // Fail closed before the agent is started at all: without the
    // command-trace shim `ah` launches a native agent uncaptured, straight to
    // its real provider ([`capture_shim`]).
    let ah_bin = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    if let Err(reason) = capture_shim(ah_bin.parent().unwrap_or(Path::new("."))) {
        panic!("{}: not launched: {reason}", case.name);
    }
    let Some(version) = probe_version(&program) else {
        return Outcome::NotInstalled {
            reason: format!("{} does not answer --version", program.display()),
        };
    };
    let credential = match launch_credential(case.credential) {
        Ok(credential) => credential,
        Err(reason) => {
            return Outcome::Skipped {
                version: Some(version),
                reason,
            };
        }
    };
    let proxy = PathBuf::from(env!("CARGO_BIN_EXE_ah")).with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "{} is missing: build it first (`cargo build -p llm-api-proxy --bin llm-api-proxy`; \
         `just test-agent-config-e2e` does)",
        proxy.display()
    );

    let dirs = RunDirs::create(root);
    // Fail closed, as for the shim: a workspace whose ancestors hold the
    // operator's instruction files would send them to the stand-in and
    // change what the agent loads.
    if let Err(reason) = hermetic_workspace(&dirs.workspace, &operator_home()) {
        panic!("{}: not launched: {reason}", case.name);
    }
    fixture.create_workspace(case, &dirs);
    std::fs::write(
        dirs.ah_home.join("config.toml"),
        fixture.config(case, &dirs),
    )
    .unwrap();
    let agent_home = dirs.ah_home.join("agents").join(agent_home_name(case.software));
    seed_login(credential.seed, &agent_home);
    // The workspace, and the directory the agent starts in when that is
    // another, are trusted as a user who works there has trusted them.
    let cwd = fixture.cwd(case, &dirs);
    seed_workspace_trust(case.software, &agent_home, &dirs.workspace);
    if cwd != dirs.workspace {
        seed_workspace_trust(case.software, &agent_home, &cwd);
    }
    fixture.seed_agent_home(case, &agent_home);
    let prompt = fixture.prompt(case);
    // The stand-in is the harness's own fixture: one that does not start is
    // a failure of the test, never a row blocked by its agent.
    let standin = StandIn::start(
        &proxy,
        case,
        &version,
        &dirs,
        &fixture.scenario(case, &dirs),
        &fixture.standin_args(case),
    )
    .unwrap_or_else(|error| {
        panic!(
            "{}: the stand-in provider did not start: {error}",
            case.name
        )
    });
    let bus = SessionBus::for_run(&dirs, std::env::var("PATH").ok().as_deref());
    log.note(&format!(
        "{} {version} ({}): credential: {}; stand-in {}; session bus: {bus:?}; run directory {}",
        case.name,
        program.display(),
        credential.how,
        standin.url(),
        dirs.root.display()
    ));

    let before = snapshot_operator_files();
    let mut env = launch_env(
        case,
        &program,
        &dirs,
        &credential,
        &bus,
        &standin.url(),
        |name| std::env::var(name).ok(),
    );
    env.extend(fixture.extra_launch_env(case, &dirs));
    let launch = Launch {
        env,
        command: launch_command(case, &cwd, drive, &prompt, &bus),
    };
    let mut argv = LaunchArgv {
        launched: launch.command.clone(),
        processes: Vec::new(),
    };
    let (exit_code, timed_out) = match drive {
        Drive::Headless => run_headless(&dirs, &launch, &mut argv),
        Drive::Tui => run_tui(case, &dirs, &launch, Some(&prompt), &mut argv, log),
        Drive::TuiPrompt => run_tui(case, &dirs, &launch, None, &mut argv, log),
    };
    // The stand-in names the run directory on its command line: stop it
    // first, so the sweep below finds only what the launch left running.
    drop(standin);
    let leftover_processes = kill_leftovers(&dirs.root);
    let after = snapshot_operator_files();
    let operator_files_changed = snapshot_changes(&before, &after);
    std::fs::write(
        dirs.root.join("argv.json"),
        serde_json::to_vec_pretty(&argv).expect("serialise the argv"),
    )
    .expect("record the argv");
    scrub(&dirs);
    Outcome::Ran {
        version,
        credential: credential.how,
        root: dirs.root.clone(),
        exit_code,
        timed_out,
        operator_files_changed,
        leftover_processes,
        drive: format!("{drive:?}"),
        argv,
    }
}

/// Trust the fixture workspace in the private agent home, as a user who has
/// worked in it before has: Gemini CLI's, Cursor CLI's and Grok Build's
/// interactive TUIs otherwise open a folder-trust dialog that takes the typed
/// line as its answer (measured 2026-12-09: Gemini CLI 0.68.0 restarted to
/// apply the trust and dropped the line; Cursor CLI 2026.11.10 read its `a`
/// as "Trust this workspace"), and Gemini CLI and Grok Build 1.0.77 load
/// hooks only in a trusted folder. Grok Build's dialog, answered with `y`
/// before the first turn, also held a launch prompt the recorder was to
/// type: the recorder's composer model counted the `y` as unsent text in the
/// agent's composer (`hold=Composing`, evidence
/// `56264756-b0e6-42ce-ba1c-038a5e60e21c/grok-launch-prompt/logs/ah.log`;
/// `issues/2026-12-09-a-key-that-answers-an-agents-startup-dialog-holds-the-typed-launch-prompt.org`).
/// Each file is the one the agent writes when the user answers its dialog.
pub fn seed_workspace_trust(software: AgentSoftware, agent_home: &Path, workspace: &Path) {
    let workspace = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
    let workspace_text = workspace.display().to_string();
    match software {
        // `~/.gemini/trustedFolders.json`: path to trust level
        // (<https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/trusted-folders.md>).
        AgentSoftware::Gemini => {
            let path = agent_home.join(".gemini/trustedFolders.json");
            std::fs::create_dir_all(path.parent().expect("a parent"))
                .expect("the .gemini directory");
            let trusted = serde_json::json!({ workspace_text: "TRUST_FOLDER" });
            std::fs::write(&path, serde_json::to_vec_pretty(&trusted).unwrap())
                .expect("write trustedFolders.json");
        }
        // `~/.cursor/projects/<slug>/.workspace-trusted`, the slug being the
        // path with every run of non-alphanumeric characters made one `-`
        // (cursor-agent's `slugifyPath`; the native-TUI harness seeds the
        // same, `tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs`).
        AgentSoftware::CursorCli => {
            let dir = agent_home.join(".cursor/projects").join(cursor_slug(&workspace_text));
            std::fs::create_dir_all(&dir).expect("the Cursor project directory");
            let marker = serde_json::json!({
                "trustedAt": "2026-12-09T00:00:00.000Z",
                "workspacePath": workspace_text,
                "trustMethod": "cli-flag",
            });
            std::fs::write(dir.join(".workspace-trusted"), marker.to_string())
                .expect("write the trust marker");
        }
        // `~/.grok/trusted_folders.toml`, the unified folder-trust store
        // (Grok Build 1.0.77's embedded docs/user-guide/10-hooks.md, "Trusting
        // a project"): one `[folders."<path>"]` table per folder, as Grok
        // Build 1.0.77 itself wrote it when its dialog was answered `y`.
        AgentSoftware::Grok => {
            let path = agent_home.join(".grok/trusted_folders.toml");
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("the .grok directory");
            let mut folder = toml::Table::new();
            folder.insert("trusted".into(), toml::Value::Boolean(true));
            folder.insert("decided_at".into(), toml::Value::Integer(1_796_774_400));
            let mut folders = toml::Table::new();
            folders.insert(workspace_text.clone(), toml::Value::Table(folder));
            let mut store = toml::Table::new();
            store.insert("folders".into(), toml::Value::Table(folders));
            std::fs::write(
                &path,
                toml::to_string(&store).expect("serialise the trust store"),
            )
            .expect("write trusted_folders.toml");
        }
        _ => {}
    }
}

/// cursor-agent's `slugifyPath`: every run of non-alphanumeric characters
/// becomes one `-`, and leading and trailing `-` are trimmed.
pub fn cursor_slug(path: &str) -> String {
    let mut slug = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// The private agent home `--home-isolation isolated` gives `software`
/// (`$AH_HOME/agents/<name>`; `AgentStartArgs::managed_agent_home_name` in
/// `crates/ah-cli/src/agent/start.rs`), for the rows that seed a login.
pub fn agent_home_name(software: AgentSoftware) -> &'static str {
    match software {
        AgentSoftware::AntiGravity => "agy",
        AgentSoftware::CursorCli => "cursor-cli",
        AgentSoftware::MinimaxCode => "minimax-code",
        other => other.cli_arg(),
    }
}

/// The stand-in provider: `llm-api-proxy test-server` playing
/// the suite's scenario ([`RunFixture::scenario`]) on a loopback port of its
/// own choosing, for one run.
/// It is stopped when dropped. Its request log (`standin/requests.jsonl`,
/// bodies and headers) and its output stay in the run's evidence.
pub struct StandIn {
    pub child: std::process::Child,
    pub port: u16,
}

impl StandIn {
    /// The line the test server prints once its listener is bound
    /// (`tests/e2e-tests/acp-client-runs-scenario/src/proxy_handle.rs`,
    /// `PORT_ANNOUNCEMENT_PREFIX`).
    pub const PORT_ANNOUNCEMENT: &'static str = "[llm-api-proxy] Server listening on port ";

    /// Start the stand-in for `case` (the agent at `version`) playing
    /// `scenario_text`, with `extra_args` after its own arguments.
    pub fn start(
        proxy: &Path,
        case: &Case,
        version: &str,
        dirs: &RunDirs,
        scenario_text: &str,
        extra_args: &[String],
    ) -> Result<Self, String> {
        use std::io::BufRead as _;
        let dir = dirs.root.join("standin");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let scenario = dir.join("scenario.yaml");
        std::fs::write(&scenario, scenario_text)
            .map_err(|e| format!("{}: {e}", scenario.display()))?;
        let stderr = std::fs::File::create(dir.join("stderr.log")).map_err(|e| e.to_string())?;
        let mut child = Command::new(proxy)
            .args(["test-server", "--host", "127.0.0.1", "--port", "0"])
            .arg("--scenario-file")
            .arg(&scenario)
            .args([
                "--agent-type",
                case.standin_agent,
                "--agent-version",
                version,
            ])
            .arg("--request-log")
            .arg(dir.join("requests.jsonl"))
            .args([
                "--log-headers",
                "--log-body",
                "--log-responses",
                "--minimize-logs",
            ])
            // The row's model is in the stand-in's model catalog, as it is in
            // the provider's: Copilot CLI 1.0.105 ran another model when its
            // catalog did not list the one it was given (2026-12-09).
            .args(
                case.config_model
                    .map(|pinned| pinned.model)
                    .into_iter()
                    .chain(case.model)
                    .flat_map(|model| ["--catalog-model", model]),
            )
            .args(extra_args)
            // The stand-in runs with nothing of the runner's either.
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &dir)
            .env("TMPDIR", &dirs.tmp)
            .env(
                "LLM_API_PROXY_AGENT_REQUESTS_DIR",
                dir.join("agent-requests"),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("start {}: {e}", proxy.display()))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        let out_path = dir.join("stdout.log");
        std::thread::spawn(move || {
            use std::io::Write as _;
            let mut out = std::fs::File::create(out_path).ok();
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = line
                    .strip_prefix(Self::PORT_ANNOUNCEMENT)
                    .and_then(|port| port.trim().parse::<u16>().ok())
                {
                    let _ = sender.send(port);
                }
                if let Some(out) = out.as_mut() {
                    let _ = writeln!(out, "{line}");
                }
            }
        });
        match receiver.recv_timeout(STANDIN_START_TIMEOUT) {
            Ok(port) => Ok(Self { child, port }),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(format!(
                    "no port announced within {STANDIN_START_TIMEOUT:?}; see {}",
                    dir.join("stderr.log").display()
                ))
            }
        }
    }

    /// The stand-in's base URL.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        // SAFETY: a negative pid names the process group the stand-in leads,
        // which `start` created with `process_group(0)`.
        unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

/// What one launch runs: its environment and command line.
pub struct Launch {
    pub env: Vec<(String, String)>,
    /// The session-bus wrapper, `ah` and its arguments.
    pub command: Vec<String>,
}

/// The whole command a launch runs: the session-bus wrapper, then `ah` and
/// [`launch_args`].
pub fn launch_command(
    case: &Case,
    cwd: &Path,
    drive: Drive,
    prompt: &str,
    bus: &SessionBus,
) -> Vec<String> {
    let mut command = bus.wrapper();
    command.push(env!("CARGO_BIN_EXE_ah").to_string());
    command.extend(launch_args(case, cwd, drive, prompt));
    command
}

/// `ah <agent> --non-interactive … "<prompt>"`, bounded by
/// [`RUN_TIMEOUT`]; the whole process group is killed on a timeout.
pub fn run_headless(dirs: &RunDirs, launch: &Launch, argv: &mut LaunchArgv) -> (Option<i32>, bool) {
    let stdout = std::fs::File::create(dirs.stdout()).unwrap();
    let stderr = std::fs::File::create(dirs.stderr()).unwrap();
    let (program, args) = launch.command.split_first().expect("a launch command");
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&dirs.workspace)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .expect("start ah");
    let deadline = Instant::now() + RUN_TIMEOUT;
    loop {
        argv.sample(&dirs.root);
        if let Some(status) = child.try_wait().expect("wait for ah") {
            return (status.code(), false);
        }
        if Instant::now() > deadline {
            // SAFETY: a negative pid names the process group `ah` leads,
            // which this test created with `process_group(0)`.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return (None, true);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The command-trace shim beside `ah` and `llm-api-proxy` in `dir` (the build
/// directory), or in its `deps/`: the library the capture wrapper preloads
/// into a native agent to redirect its connections to the stand-in.
///
/// `ah` looks for it in the proxy's directory and, when it finds none,
/// starts no capture wrapper and launches the agent directly, even under
/// `AH_REQUEST_CAPTURE=required`. On 2026-12-15 a fresh target directory
/// without it sent Claude Code's, Codex's and MiniMax Code's dummy keys to
/// their real providers
/// (`issues/2026-12-15-the-sac-m8-matrix-launches-native-agents-uncaptured-when-the-target-has-no-command-trace-shim.org`).
/// So no row is launched without it ([`run_agent`]), and the launch pins it
/// through `AH_CMDTRACE_SHIM_PATH` ([`launch_env`]).
pub fn capture_shim(dir: &Path) -> Result<PathBuf, String> {
    [dir.to_path_buf(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .ok_or_else(|| {
            format!(
                "no command-trace shim (libah_command_trace_shim) in {} or its deps/, so the \
                 capture could not redirect the agent and it would reach its real provider; \
                 build it first (`cargo build -p ah-command-trace-shim`; \
                 `just test-agent-config-e2e` does)",
                dir.display()
            )
        })
}

/// Every captured request body so far: the `body` of each `request` record
/// of the capture's request log (`requests.jsonl`), as JSON text, in log
/// order, then the bodies of the capture's per-request `plaintext/` files
/// that the log does not hold, in capture order.
///
/// The launch asks for request fixtures (`AH_REQUEST_FIXTURES=1`,
/// [`launch_env`]), under which the request log keeps each inference
/// request whole (`specs/LLM-Request-Capture.md` LRC-AREQ8, "No request
/// bodies in `requests.jsonl` unless fixtures are asked for"), decoded from
/// its `Content-Encoding` (Copilot CLI's interactive session sends `zstd`).
/// The log records inference endpoints only, so Amp's turns (its thread-actor
/// WebSocket) and Cursor CLI's (`aiserver.v1.BidiService/BidiAppend`, a
/// gzip-coded protobuf) are not in it; a launch with request fixtures keeps
/// its `plaintext/` files after the recorder has the events (LRC-AREQ8,
/// "Recovery bodies only while a reader may need them"), and those bodies
/// are read from there ([`body_text`]). A `plaintext/` body that decodes to
/// the same JSON as a log body is the same request and is left out, so the
/// log's requests are not counted twice ([`Evidence::turn_models`]).
pub fn request_bodies(capture: &Path) -> Vec<String> {
    let mut bodies = request_log_bodies(
        &std::fs::read_to_string(capture.join("requests.jsonl")).unwrap_or_default(),
    );
    let logged: Vec<Value> =
        bodies.iter().filter_map(|body| serde_json::from_str(body).ok()).collect();
    for bytes in plaintext_request_bodies(capture) {
        let decoded = decoded_body(&bytes);
        let body = decoded.as_deref().unwrap_or(&bytes);
        if serde_json::from_slice::<Value>(body).is_ok_and(|request| logged.contains(&request)) {
            continue;
        }
        bodies.push(body_text(&bytes));
    }
    bodies
}

/// The `plaintext/<seq>.request.body` files of a capture, in capture order.
pub fn plaintext_request_bodies(capture: &Path) -> Vec<Vec<u8>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(capture.join("plaintext"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.to_string_lossy().ends_with(".request.body"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files.iter().filter_map(|path| std::fs::read(path).ok()).collect()
}

/// The bodies of the `request` records of a request log's text (see
/// [`request_bodies`]). The log is a sequence of JSON values, written pretty
/// or compact (`llm_api_proxy::request_recorder`); reading stops at the first
/// value that does not parse (a record still being written).
pub fn request_log_bodies(log: &str) -> Vec<String> {
    serde_json::Deserializer::from_str(log)
        .into_iter::<Value>()
        .map_while(Result::ok)
        .filter(|record| record["type"] == "request")
        .filter(|record| !record["body"].is_null())
        .map(|record| record["body"].to_string())
        .collect()
}

/// The zstd frame magic number (RFC 8878 § 3.1.1,
/// <https://www.rfc-editor.org/rfc/rfc8878#section-3.1.1>).
pub const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// The most a captured body is decoded to.
pub const MAX_DECODED_BODY: u64 = 64 * 1024 * 1024;

/// The gzip member magic (RFC 1952 § 2.3.1,
/// <https://www.rfc-editor.org/rfc/rfc1952#section-2.3.1>).
pub const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
/// The shortest run of hex digits [`body_text`] reads as an encoded payload:
/// longer than any id or digest a body carries in hex (a SHA-256 is 64).
pub const MIN_HEX_PAYLOAD: usize = 256;

/// A `plaintext/` body decoded from its content coding, recognised by its
/// frame magic (the header files that name the coding are not read): zstd
/// (Copilot CLI's interactive session, measured on 1.0.105, 2026-12-08) or
/// gzip (Cursor CLI's `BidiAppend`, measured on 2026.11.10-731fb78,
/// 2026-12-09). `None` for a body in neither coding, or one that does not
/// decode.
pub fn decoded_body(bytes: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut decoded = Vec::new();
    let read = if bytes.starts_with(&ZSTD_MAGIC) {
        zstd::stream::read::Decoder::new(bytes)
            .and_then(|decoder| decoder.take(MAX_DECODED_BODY).read_to_end(&mut decoded))
            .is_ok()
    } else if bytes.starts_with(&GZIP_MAGIC) {
        flate2::read::MultiGzDecoder::new(bytes)
            .take(MAX_DECODED_BODY)
            .read_to_end(&mut decoded)
            .is_ok()
    } else {
        false
    };
    read.then_some(decoded)
}

/// A captured `plaintext/` request body as text, as far as the agent's own
/// encodings can be read. The capture keeps the HTTP message body as it was
/// sent, content coding included, so it is decoded first ([`decoded_body`]);
/// Cursor CLI's turn is a protobuf whose payload field holds the agent's
/// message protobuf as a hex string (measured on 2026.11.10-731fb78,
/// 2026-12-09), so each run of at least [`MIN_HEX_PAYLOAD`] hex digits in
/// the body is read as bytes and appended. A body that does not decode is
/// read as it is.
pub fn body_text(bytes: &[u8]) -> String {
    let decoded = decoded_body(bytes);
    let body = decoded.as_deref().unwrap_or(bytes);
    let mut text = String::from_utf8_lossy(body).into_owned();
    for payload in hex_payloads(body) {
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&payload));
    }
    text
}

/// The bytes of every run of at least [`MIN_HEX_PAYLOAD`] lowercase or
/// uppercase hex digit pairs in `body` (an odd trailing digit is dropped).
pub fn hex_payloads(body: &[u8]) -> Vec<Vec<u8>> {
    let digit = |byte: u8| (byte as char).to_digit(16).map(|value| value as u8);
    let mut payloads = Vec::new();
    let mut start = 0;
    while start < body.len() {
        let run = body[start..].iter().take_while(|byte| digit(**byte).is_some()).count();
        if run >= MIN_HEX_PAYLOAD {
            let run = &body[start..start + run - run % 2];
            payloads.push(
                run.chunks(2)
                    .map(|pair| digit(pair[0]).unwrap() << 4 | digit(pair[1]).unwrap())
                    .collect(),
            );
        }
        start += run.max(1);
    }
    payloads
}

/// How many exchanges the capture has recorded so far: the lines of its
/// exchange log (`captures.ndjson`, one per exchange of any kind, written by
/// every capture) and the records of its request log. It only grows while
/// the agent is sending, which is all [`run_tui`] needs to see the turn
/// end.
pub fn capture_activity(capture: &Path) -> usize {
    let exchanges = std::fs::read_to_string(capture.join("captures.ndjson"))
        .map(|log| log.lines().count())
        .unwrap_or(0);
    let requests = std::fs::read_to_string(capture.join("requests.jsonl"))
        .map(|log| {
            serde_json::Deserializer::from_str(&log)
                .into_iter::<Value>()
                .map_while(Result::ok)
                .count()
        })
        .unwrap_or(0);
    exchanges + requests
}

/// The folder-trust questions an agent's TUI asks on its first run in a
/// folder, and the keys that answer "trust" (measured 2026-12-09): Gemini CLI
/// 0.68.0 (option 1, "Trust folder", is selected), Cursor CLI 2026.11.10
/// (`[a] Trust this workspace`) and Grok Build 1.0.77 (`Yes, proceed  y`).
/// Each of the three has its trust seeded ([`seed_workspace_trust`]), so a
/// dialog answered here is a fallback; for a launch-prompt run it holds the
/// prompt (see there).
pub const TRUST_DIALOGS: &[(&str, &[&str])] = &[
    ("Do you trust the files in this folder?", &["Enter"]),
    ("Workspace Trust Required", &["a"]),
    ("Do you trust the contents of this directory?", &["y"]),
];

/// Wait, from `started`, until the agent's TUI has drawn itself: the
/// agent's own process has started ([`LaunchArgv::agent_started`]), the
/// screen shows a TUI ([`tui_has_drawn`]) and it has not changed for three
/// seconds (at least eight seconds after `started`, at most ninety), or `ah`
/// has exited; return the last screen.
///
/// The process condition is there because `ah` can print several lines into
/// the pane before it starts the agent: on 2026-12-12 a launch whose local
/// daemon would not start printed its four-line "could not open the session
/// database" warning and started Grok Build about five seconds later, and a
/// harness that took those lines for the TUI typed the command into the
/// pane before Grok was there to read it.
pub fn wait_for_tui(
    tmux: &private_tmux::PrivateTmux,
    dirs: &RunDirs,
    argv: &mut LaunchArgv,
    program: &str,
    started: Instant,
) -> String {
    let mut last = String::new();
    let mut stable_since = Instant::now();
    while started.elapsed() < Duration::from_secs(90) {
        argv.sample(&dirs.root);
        let screen = tmux.screen();
        if screen.contains("AH-EXITED") {
            return screen;
        }
        if screen != last {
            last = screen;
            stable_since = Instant::now();
        } else if argv.agent_started(program)
            && tui_has_drawn(&last)
            && stable_since.elapsed() > Duration::from_secs(3)
            && started.elapsed() > Duration::from_secs(8)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    last
}

/// The agent's interactive launch in a private tmux server: wait for its TUI
/// to settle, type the line `typed` (none for [`Drive::TuiPrompt`]), press
/// Enter, and wait
/// until its requests stop for a while. The pane's script runs the launch's
/// command with exactly its environment (`env -i`).
pub fn run_tui(
    case: &Case,
    dirs: &RunDirs,
    launch: &Launch,
    typed: Option<&str>,
    argv: &mut LaunchArgv,
    log: &mut FailureLog,
) -> (Option<i32>, bool) {
    if !private_tmux::tmux_available() {
        log.note("tmux is not available");
        return (Some(127), false);
    }
    // A short socket directory: a socket path is limited to about 100 bytes.
    let tmux_dir = tempfile::Builder::new().prefix("sacm8").tempdir_in("/tmp").expect("tmux dir");
    let env_file = tmux_dir.path().join("launch.env");
    write_env_file(&env_file, &launch.env);
    // The pane's shell survives the Ctrl-C that ends the session: a trap with
    // a handler (unlike an ignored signal) is reset to the default in the
    // launch it starts, so `ah` and the agent still get Ctrl-C, but a shell
    // whose child died of SIGINT runs the trap and goes on instead of exiting
    // (and closing the pane, which takes the private server with it). Once
    // `ah` has exited, the pane ignores Ctrl-C altogether (an ignored signal
    // stays ignored in `sleep`).
    let mut script = String::from("trap ':' INT; cd ");
    script.push_str(&private_tmux::shell_quote(
        &dirs.workspace.display().to_string(),
    ));
    script.push_str(" && ");
    script.push_str(&tui_launch_line(&env_file, &launch.command));
    script.push_str("; status=$?; trap '' INT; echo \"AH-EXITED $status\"; sleep 3600\n");
    let tmux = private_tmux::PrivateTmux::start(tmux_dir.path(), case.name, &script, 160, 50);
    let started = Instant::now();
    let mut settled = wait_for_tui(&tmux, dirs, argv, case.program, started);
    // A first run in a folder asks whether to trust it; the harness answers
    // as the user would, then waits for the TUI again. Gemini CLI and Cursor
    // CLI and Grok Build have their trust seeded ([`seed_workspace_trust`]),
    // so this is a fallback.
    for _ in 0..3 {
        let Some((question, keys)) =
            TRUST_DIALOGS.iter().find(|(question, _)| settled.contains(question))
        else {
            break;
        };
        log.note(&format!(
            "{}: answering the trust dialog ({question:?}) with {keys:?}",
            case.name
        ));
        tmux.keys(keys);
        std::thread::sleep(Duration::from_secs(1));
        settled = wait_for_tui(&tmux, dirs, argv, case.program, Instant::now());
    }
    log.note(&format!(
        "{}: the TUI before typing:\n{}",
        case.name,
        tmux.screen()
    ));
    // A launch-prompt run ([`Drive::TuiPrompt`], `typed` is `None`): `ah`'s
    // recorder types the line after the preamble's turn; the harness types
    // nothing.
    if let Some(line) = typed {
        tmux.type_text(line);
        std::thread::sleep(Duration::from_millis(800));
        tmux.keys(&["Enter"]);
    }
    // Done when the requests have stopped for ten seconds after one arrived.
    let quiet = Duration::from_secs(10);
    let typed_at = Instant::now();
    let mut count = capture_activity(&dirs.capture);
    let mut quiet_since = Instant::now();
    let mut timed_out = true;
    // `ah`'s own exit status when it ended before the test ended the session.
    let mut exited_on_its_own = None;
    while typed_at.elapsed() < RUN_TIMEOUT {
        argv.sample(&dirs.root);
        let screen = tmux.screen();
        if screen.contains("AH-EXITED") {
            timed_out = false;
            exited_on_its_own = Some(exit_status_on(&screen));
            break;
        }
        let now = capture_activity(&dirs.capture);
        if now != count {
            count = now;
            quiet_since = Instant::now();
        } else if count > 0 && quiet_since.elapsed() > quiet {
            timed_out = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    log.note(&format!(
        "{}: the TUI after the turn:\n{}",
        case.name,
        tmux.screen()
    ));
    // End the session as a user does (Ctrl-C twice exits every measured
    // TUI), so `ah` tears its delivery down before the server is killed.
    // One Ctrl-C at a time, looking at the screen in between, so none is
    // sent once `ah` has exited.
    let ending = Instant::now();
    while ending.elapsed() < Duration::from_secs(20) && !tmux.screen().contains("AH-EXITED") {
        tmux.keys(&["C-c"]);
        std::thread::sleep(Duration::from_millis(700));
    }
    let screen = tmux.screen();
    log.note(&format!("{}: the TUI at the end:\n{screen}", case.name));
    std::fs::write(dirs.stdout(), &screen).unwrap();
    // A session that ended by itself reports its own status. The status of
    // one the test ended with Ctrl-C is not the turn's outcome, so a clean end
    // counts as 0; one that never exited is reported as such.
    let exit = match exited_on_its_own {
        Some(status) => status,
        None if screen.contains("AH-EXITED") => Some(0),
        None => None,
    };
    drop(tmux);
    (exit, timed_out)
}

/// Whether an agent's TUI has drawn itself on `screen`: at least
/// [`TUI_DRAWN_LINES`] non-blank lines, so the recorder's own footer alone
/// does not count.
pub fn tui_has_drawn(screen: &str) -> bool {
    screen.lines().filter(|line| !line.trim().is_empty()).count() >= TUI_DRAWN_LINES
}

/// See [`tui_has_drawn`].
pub const TUI_DRAWN_LINES: usize = 4;

/// Write `env` as `export` lines to `path`, created 0600 (it holds the
/// credential), for [`tui_launch_line`] to source.
pub fn write_env_file(path: &Path, env: &[(String, String)]) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .expect("create the launch's environment file");
    for (key, value) in env {
        writeln!(file, "export {key}={}", private_tmux::shell_quote(value))
            .expect("write the launch's environment file");
    }
}

/// The shell command line that runs `command` in the TUI pane with exactly
/// the environment [`write_env_file`] wrote to `env_file`. The values are not
/// put on any command line, because every user can read a process's argv
/// (`/proc/<pid>/cmdline`) and the environment carries the credential: a shell
/// started with an empty environment (`env -i`) sources the file (`export` is
/// a builtin, so no value reaches an argv), deletes it and `exec`s the
/// launch. That shell adds only its own bookkeeping variables (`PWD`, and
/// `SHLVL` where the shell is bash).
pub fn tui_launch_line(env_file: &Path, command: &[String]) -> String {
    let quote = private_tmux::shell_quote;
    let mut line = format!(
        "env -i /bin/sh -c '. \"$0\" && rm -f -- \"$0\" && exec \"$@\"' {}",
        quote(&env_file.display().to_string())
    );
    for arg in command {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    line
}

/// The status the pane's script printed after `ah` exited (`AH-EXITED <n>`).
pub fn exit_status_on(screen: &str) -> Option<i32> {
    screen
        .lines()
        .find_map(|line| line.trim().strip_prefix("AH-EXITED "))
        .and_then(|code| code.trim().parse().ok())
}

/// How long a run's processes may take to exit on their own after the
/// session ended, before [`kill_leftovers`] kills them.
pub const LEFTOVER_GRACE: Duration = Duration::from_secs(20);

/// Kill every process still running from this run ([`run_processes`]), and
/// name them.
pub fn kill_leftovers(root: &Path) -> Vec<String> {
    // Give a launch's own teardown time to finish first: `ah` still writes
    // its recording after the session bus wrapper has gone.
    let grace = Instant::now();
    while grace.elapsed() < LEFTOVER_GRACE && !run_processes(root).is_empty() {
        std::thread::sleep(Duration::from_millis(500));
    }
    run_processes(root)
        .into_iter()
        .map(|(pid, argv)| {
            // SAFETY: plain kill(2) of a process this run started.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            format!(
                "{pid}: {}",
                argv.join(" ").chars().take(200).collect::<String>()
            )
        })
        .collect()
}

/// Copy the workspace to `<root>/ws` as evidence, then delete the launch's
/// private `TMPDIR`, which lives outside the run directory and holds it. The
/// scratch homes hold nothing but dummy values and what the agent wrote
/// during the run (its own logs among them), so they stay with the evidence.
pub fn scrub(dirs: &RunDirs) {
    if dirs.workspace.is_dir() {
        copy_tree(&dirs.workspace, &dirs.root.join("ws"));
    }
    if dirs.tmp.exists() {
        std::fs::remove_dir_all(&dirs.tmp).expect("delete the private TMPDIR");
    }
}

/// Copy the files and directories under `from` to `to`; a symbolic link is
/// recorded as `<name>.symlink` holding its target, never followed.
pub fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the evidence copy's directory");
    let Ok(entries) = std::fs::read_dir(from) else {
        return;
    };
    for entry in entries.flatten() {
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            let link = std::fs::read_link(&source).unwrap_or_default();
            let mut name = target.into_os_string();
            name.push(".symlink");
            let _ = std::fs::write(name, link.display().to_string());
        } else if kind.is_dir() {
            copy_tree(&source, &target);
        } else if kind.is_file() {
            let _ = std::fs::copy(&source, &target);
        }
    }
}

/// The instruction files an agent reads from the directories above the one it
/// starts in (Claude Code walks to `/`, reading `CLAUDE.md`,
/// `.claude/CLAUDE.md` and `CLAUDE.local.md`; Amp and OpenCode walk to the
/// home; the others stop at the git root).
const ANCESTOR_INSTRUCTION_FILES: &[&str] = &[
    "AGENTS.md",
    "AGENT.md",
    "Agents.md",
    "AGENTS.override.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
    ".claude/CLAUDE.md",
    "GEMINI.md",
    "QWEN.md",
    ".goosehints",
    ".cursorrules",
];

/// Why `workspace` is not hermetic, if it is not: it lies inside the
/// operator's home `home`, or a directory above it holds an instruction file
/// ([`ANCESTOR_INSTRUCTION_FILES`]). Either lets an agent read the operator's
/// own instructions as the project's and send them in its requests, and an
/// ancestor `CLAUDE.md` also stops Claude Code from reading `AGENTS.md`
/// (measured 2026-12-15: with the workspace in the target directory under
/// `/home/<user>/.cache`, Claude Code 2.1.322 sent the operator's
/// `~/.claude/CLAUDE.md` as "project instructions" and no `AGENTS.md`).
pub fn hermetic_workspace(workspace: &Path, home: &Path) -> Result<(), String> {
    if workspace.starts_with(home) {
        return Err(format!(
            "the workspace {} is inside the operator's home {}, whose instruction files the              agents read as the project's",
            workspace.display(),
            home.display()
        ));
    }
    let found: Vec<String> = workspace
        .ancestors()
        .skip(1)
        .flat_map(|dir| ANCESTOR_INSTRUCTION_FILES.iter().map(move |name| dir.join(name)))
        .filter(|path| path.exists())
        .map(|path| path.display().to_string())
        .collect();
    if found.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "a directory above the workspace {} holds instruction files an agent reads as the              project's: {}",
            workspace.display(),
            found.join(", ")
        ))
    }
}

// ---------------------------------------------------------------------------
// The launch report.
// ---------------------------------------------------------------------------

/// One line of a launch report (`agent-config-report.json`'s `items`).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReportItem {
    pub key: String,
    pub result: String,
    #[serde(default)]
    pub detail: String,
}

/// The launch report a run recorded: the items of the first
/// `agent-config-report.json` under `<root>/recordings/<session>/`
/// (`specs/Shared-Agent-Configuration/README.md` § "Capability facets and
/// the launch report"). `Ok(None)` when the launch recorded none (a launch
/// whose report is empty writes no file).
pub fn load_report(root: &Path) -> Result<Option<Vec<ReportItem>>, String> {
    let recordings = root.join("recordings");
    let mut reports = Vec::new();
    for session in
        std::fs::read_dir(&recordings).map_err(|e| format!("{}: {e}", recordings.display()))?
    {
        let report = session.map_err(|e| e.to_string())?.path().join("agent-config-report.json");
        if report.is_file() {
            reports.push(report);
        }
    }
    reports.sort();
    let Some(report) = reports.first() else {
        return Ok(None);
    };
    let document: Value =
        read_json(report).ok_or_else(|| format!("{} is not JSON", report.display()))?;
    serde_json::from_value(document["items"].clone())
        .map(Some)
        .map_err(|e| format!("{}: {e}", report.display()))
}
