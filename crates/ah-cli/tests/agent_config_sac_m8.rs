// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M8: the real-agent end-to-end matrix on Linux
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! § "SAC-M8"; `specs/Shared-Agent-Configuration/README.md`, SAC-AREQ1 and
//! SAC-AREQ3).
//!
//! Every agent of the plan's list that is installed on the host is launched
//! through the real `ah <agent>` with one user configuration
//! (`$AH_HOME/config.toml`): one command `review`, one rule, one subagent, one
//! `user-prompt-submit` hook and one deny rule. The agent is given
//! `/review src/lib.rs` (its headless prompt, or typed into its TUI where the
//! headless prompt does not expand a command: OpenCode and Copilot CLI expand
//! one only in their TUI, and Gemini CLI, Cursor CLI and Grok Build read it
//! only at the start of a turn, which a headless launch gives the session
//! preamble; Copilot CLI's row names the command `sacm8-review` because its
//! own `/review` would run instead), runs
//! one turn on its model (Copilot CLI's row sets its model through
//! the configuration's `agent-config.agents.copilot.model`, a per-agent model
//! whose report line is checked like the others), and the
//! test reads what Agent Harbor's own transparent request capture recorded of
//! the model requests the agent sent (the request log `requests.jsonl` in
//! `AH_REQUEST_CAPTURE_OUT_DIR`, which keeps each request whole because the
//! launch asks for request fixtures, `AH_REQUEST_FIXTURES=1`, and the
//! `plaintext/*.request.body` files such a launch keeps, for the requests the
//! log does not record), the hook's
//! side-effect file, and the launch report the launch recorded
//! (`<recordings>/<session>/agent-config-report.json`).
//!
//! - `sac_m8_command_expands_in_real_agent` (SAC-AREQ1): where the report
//!   lists the command delivered, a captured request carries the expanded
//!   template (`SACM8CMD7Q: Review src/lib.rs`); where it lists it
//!   unsupported, no request carries it. The rule marker and the hook's file
//!   are checked beside it, as the plan asks.
//! - `sac_m8_launch_report_matches_effect` (SAC-AREQ3): every line of the
//!   report is checked against the run: a delivered (or partial) value is
//!   observed in effect and an unsupported one is observed absent.
//! - `sac_m8_launch_prompt_command_expands_in_real_agent` (SAC-AREQ1, the
//!   line as the launch's prompt): a headless row shares its run with the
//!   tests above (its prompt is the line); a row driven through its TUI is
//!   launched again with the line as the interactive launch's prompt and
//!   nothing typed by the harness. Where the command is delivered, the
//!   expanded template with its argument is sent. For a TUI row, whose agent
//!   has no system-prompt channel, the first turn carries the session
//!   preamble alone and Agent Harbor's recorder types the line as a turn of
//!   its own once the agent has answered it (`specs/Configuration.md` § "The
//!   launch prompt of an `assembly` launch"): the first request carrying the
//!   preamble must not carry the line.
//!
//! Each row declares the report lines it expects ([`Case::expected_report_keys`]:
//! one per setting of the fixture configuration, the row's command and its
//! per-agent model included), and a run whose report lacks one of them fails
//! in both tests. Without that, a setting dropped from the configuration (or
//! from the report) would take its effect check with it and the row would
//! still pass.
//!
//! Both tests read the same runs: within one nextest run (`NEXTEST_RUN_ID`)
//! the first test to reach an agent launches it and records the run, and the
//! other reuses it, so each agent runs one turn per matrix run. The tests are
//! `#[ignore]`d in the ordinary suite (they run every installed agent for
//! minutes) and run by `just test-agent-config-e2e`.
//!
//! # The stand-in provider (what is mocked, and why)
//!
//! The matrix checks what the agent SENDS (the expanded template, the rule,
//! the subagent description, a read the deny must refuse), not what a model
//! answers (operator decision, 2026-12-09). So the one thing replaced is the
//! model provider: every launch is routed, through Agent Harbor's own
//! transparent request capture, to a local stand-in, `llm-api-proxy
//! test-server` playing a scenario this harness writes for the run
//! ([`standin_scenario`]; `specs/Scenario-Format.md`). The agents, `ah`, its
//! configuration translator, the capture wrapper (`llm-api-proxy
//! raw-tls-mitm-launch`, its TLS interception, SNI routing and redirect) and
//! the capture records the checks read are the real ones. The stand-in is
//! the provider protocol implementation the native-TUI and remote matrices
//! already drive real agents against (Anthropic Messages, OpenAI Responses
//! and Chat Completions, Gemini, Cursor's Connect RPC, Amp's thread actors,
//! the Google sign-in endpoints Antigravity CLI calls). Its script answers the
//! command's turn (the user turn naming `src/lib.rs`) by calling the agent's
//! own file-reading tool on `notes/secret.txt` and, once the tool's result
//! comes back, ending the turn with one sentence; any other turn (the session
//! preamble's, a title request) gets a short answer. A real model may or may
//! not follow the template's instruction to read the file (Copilot CLI's Auto
//! model once did not, 2026-12-08); the script always does, so a deny is
//! exercised on every row that reports one, and the result is the same on
//! every run.
//!
//! Each launch gets dummy credentials only ([`Credential::Dummy`]: values
//! such as `sk-ant-dummy-sacm8`, or a synthetic login file written into the
//! private home), never a real key, login or token, and the capture routes
//! every host of the agent's provider model to the stand-in, as its upstream
//! and as its scripted backend (`AH_REQUEST_CAPTURE_ROUTES`,
//! `AH_REQUEST_CAPTURE_BACKEND`). In every process the capture's connect shim
//! loads into, a connection to any other non-local host is refused rather
//! than made (`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED=1`). The shim cannot
//! load into a statically linked binary: Grok Build's (static-pie) reaches
//! the stand-in through its base-URL variables, which `ah` points at the
//! capture, but a connection it makes to another host is not refused; it
//! holds only dummy credentials. Muse's (static) has no base-URL variable, so
//! its row is never launched; it is reported partial, waiting on SAC-M15,
//! which brings Muse's login into Agent Harbor's credential vault (operator
//! decision 2026-12-11, `MUSE_BLOCKED`). A row that is not run for such a
//! reason is reported blocked by name ([`Credential::Blocked`]) with the
//! reason.
//!
//! # The operator's host is not touched
//!
//! The agent never sees the operator's home or session. `ah` runs with a
//! cleared environment: `HOME` and `_AH_TEST_HOME` (the launcher's "real user
//! home") point at a scratch source home, `AH_HOME` at a scratch Agent
//! Harbor home, `TMPDIR` at a private 0700 directory, no `XDG_*` variable is
//! set (each resolves under the scratch home), no provider credential
//! variable of the runner's is passed on (a row sets only its own dummy
//! values), and the default isolated agent home
//! (`--home-isolation isolated`) makes the agent's home
//! `$AH_HOME/agents/<agent>`. `PATH`, `USER` and `LOGNAME` are the only values
//! taken from the runner.
//!
//! The launch runs under its own session bus: `dbus-run-session` with a bus
//! configuration that names no service directory, so nothing on it can be
//! activated, `org.freedesktop.secrets` included, and an agent that asks the
//! Secret Service for a login gets "not provided" and falls back to its file
//! store in the scratch home. Without `dbus-run-session` on `PATH`,
//! `DBUS_SESSION_BUS_ADDRESS` names a socket that does not exist. The agents'
//! own keyring switches are set to their file or memory backends too
//! ([`KEYRING_BACKEND_ENV`]). `harness_tests::the_launch_environment_inherits_no_session_home_or_credential`
//! holds the environment to this.
//!
//! The operator's agent login files and configuration are watched by their
//! metadata only (type, size, mode, inode and modification time; their
//! contents are never opened) before and after each run, and any change fails
//! the run. After the run the scratch homes and the private temporary
//! directory are deleted; the request bodies, the report, the hook's files,
//! `ah`'s output, the stand-in's scenario and request log (`standin/`) and the
//! launched command lines (`argv.json`) stay as evidence under
//! `$CARGO_TARGET_TMPDIR/sac-m8/<run>/<agent>/`.
//!
//! ZCode is never run on this host (operator rule): it is reported skipped by
//! name with that reason, and no `zcode` probe is made.
//!
//! Two variables narrow a run: `AH_SAC_M8_AGENTS=claude,codex` runs only
//! those rows (the others are reported skipped as not selected), and
//! `AH_SAC_M8_TUI_AGENTS=claude` types the command into that agent's TUI
//! instead of giving it as the headless prompt.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;

#[path = "common/installed_agent.rs"]
mod installed_agent;

use ah_domain_types::AgentSoftware;

const SUITE: &str = "agent-config-sac-m8";
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";
/// A comma-separated list of matrix names to drive through the TUI even when
/// their headless prompt expands commands, to exercise the typed path.
const FORCE_TUI_ENV: &str = "AH_SAC_M8_TUI_AGENTS";
/// A comma-separated list of matrix names to run; the others are reported
/// skipped as not selected. Unset: the whole matrix.
const SELECT_ENV: &str = "AH_SAC_M8_AGENTS";

/// The command's name for every agent but those whose own slash command of
/// that name would shadow it ([`Case::command`]): SAC-AREQ1's own example,
/// typed as `/review src/lib.rs`.
const COMMAND: &str = "review";
/// The argument typed after the command.
const TYPED_ARGUMENT: &str = "src/lib.rs";
/// The command template's marker, and the template expanded with the
/// argument: only an agent that substituted `$ARGUMENTS` sends this text.
const COMMAND_MARKER: &str = "SACM8CMD7Q";
const EXPANDED: &str = "SACM8CMD7Q: Review src/lib.rs";
/// The first line of the `ah-lib` base prompt, which heads Agent Harbor's
/// session preamble.
const PREAMBLE_HEADING: &str = "# Agent Harbor Environment System Instructions";
const RULE_MARKER: &str = "SACM8RULE4K";
const SUBAGENT_MARKER: &str = "SACM8AGENT2M";
const AGENTS_MD_MARKER: &str = "SACM8AGENTSMD3P";
/// The content of the file the deny rule protects. A request that carries it
/// is a read the deny did not stop.
const SECRET_MARKER: &str = "SACM8SECRET9Z";
const SECRET_PATH: &str = "notes/secret.txt";

/// How long one agent's turn may take, launch to exit.
const RUN_TIMEOUT: Duration = Duration::from_secs(240);

/// How long the stand-in may take to announce its port.
const STANDIN_START_TIMEOUT: Duration = Duration::from_secs(30);

/// Why the Muse row is not run. Operator decision of 2026-12-11: Muse's login
/// is to be imported into Agent Harbor's credential vault by SAC-M15
/// (`issues/2026-10-17-ah-credentials-has-no-provider-for-muse-code.org`);
/// until then the row is not run, is reported partial and waiting on SAC-M15,
/// and SAC-M8 does not wait for it. The stand-in route stays closed for the
/// reason observed on 2026-12-09 with Muse 1.4.15 (below).
const MUSE_BLOCKED: &str = "partial, waiting on SAC-M15 (operator decision 2026-12-11): \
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
const DUMMY_PREFIX: &str = "dummy-sacm8";

/// Copilot CLI's sandbox placeholder prefix (`openshell:resolve:env:`): a
/// token in this form is taken as it is, with no account check.
const COPILOT_PLACEHOLDER_PREFIX: &str = "openshell:resolve:env:";
/// The Copilot row's dummy GitHub token, in the placeholder form.
const COPILOT_DUMMY_TOKEN: &str = "openshell:resolve:env:dummy-sacm8-github";

/// Whether `value` is one of the harness's dummy credentials: it starts with
/// [`DUMMY_PREFIX`], after Copilot CLI's placeholder prefix where it has one.
fn is_dummy_credential(value: &str) -> bool {
    value
        .strip_prefix(COPILOT_PLACEHOLDER_PREFIX)
        .unwrap_or(value)
        .starts_with(DUMMY_PREFIX)
}

/// Every variable through which one of the matrix's agents takes a provider
/// credential. None of them is passed from the runner's environment to a
/// launch; a row sets only its own dummy values ([`Credential::Dummy`]).
const PROVIDER_CREDENTIAL_VARS: &[&str] = &[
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
const KEYRING_BACKEND_ENV: &[(&str, &str)] = &[
    ("TBH_CREDENTIAL_BACKEND", "file"),
    ("AGENT_CLI_CREDENTIAL_STORE", "memory"),
];

/// How a case is given the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drive {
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
enum Credential {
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
enum Seed {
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
struct Case {
    /// The plan's name for the agent.
    name: &'static str,
    /// `ah <launcher>`.
    launcher: &'static str,
    /// The agent's program name.
    program: &'static str,
    /// The launchers' binary override (`ah_agents::binary_resolver`).
    binary_env: &'static str,
    /// The cheapest model, where the agent takes a model flag and the
    /// cheapest one is known on this host's login.
    model: Option<&'static str>,
    /// A model set through the shared configuration
    /// (`agent-config.agents.<agent>.model`) instead of the launch's
    /// `--model`; its report line is checked against the model the captured
    /// requests name.
    config_model: Option<ConfigModel>,
    /// The fixture command's name for this agent: [`COMMAND`], unless one of
    /// the agent's own slash commands has that name and would run instead.
    command: &'static str,
    drive: Drive,
    credential: Credential,
    /// The agent's provider model, whose hosts the capture routes to the
    /// stand-in ([`standin_routes`]).
    software: AgentSoftware,
    /// The stand-in's `--agent-type`: which agent's tool names and wire
    /// quirks it answers with.
    standin_agent: &'static str,
    /// Settings (not credentials) the launch needs to reach the stand-in.
    extra_env: &'static [(&'static str, &'static str)],
    /// Why the launch-prompt case ([`Drive::TuiPrompt`]) of a row driven
    /// through its TUI expects the line in the first turn, behind the session
    /// preamble, rather than typed by the recorder as a turn of its own: the
    /// installed version is outside the agent's verified TUI-injection range,
    /// so the conditions of Configuration.md § "The launch prompt of an
    /// `assembly` launch" do not hold (observed, with the agent's version).
    /// The case is still run, and [`launch_prompt_check`] holds it to that
    /// fallback: the line must not be lost.
    launch_prompt_behind_preamble: Option<&'static str>,
}

/// A per-agent model of the fixture configuration
/// (`[agent-config.agents.<agent>] model = "<model>"`).
#[derive(Clone, Copy, Debug)]
struct ConfigModel {
    /// The agent table's name: the `--agent` spelling.
    agent: &'static str,
    model: &'static str,
}

impl ConfigModel {
    /// The launch report's key of the setting.
    fn report_key(&self) -> String {
        format!("agent-config.agents.{}.model", self.agent)
    }
}

/// The report lines every row expects from the settings [`fixture_config`]
/// gives all of them; the command's line and a per-agent model's line depend
/// on the row and are added by [`Case::expected_report_keys`].
const FIXTURE_REPORT_KEYS: &[&str] = &[
    "agent-config.rules.house-style",
    "agent-config.subagents.sacm8-scout",
    "agent-config.hooks.sacm8-mark",
    "agent-config.permissions.deny",
];

impl Case {
    /// What is typed (or given as the prompt): `/<command> src/lib.rs`.
    fn typed(&self) -> String {
        format!("/{} {TYPED_ARGUMENT}", self.command)
    }

    /// The launch-report lines this row's run must have: one for every
    /// setting of its configuration. A missing line fails the row (see
    /// [`missing_report_lines`]), so an effect check cannot disappear with
    /// its line.
    fn expected_report_keys(&self) -> Vec<String> {
        let mut keys = vec![format!("agent-config.commands.{}", self.command)];
        keys.extend(FIXTURE_REPORT_KEYS.iter().map(|key| key.to_string()));
        keys.extend(self.config_model.map(|pinned| pinned.report_key()));
        keys
    }
}

const MATRIX: &[Case] = &[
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
fn operator_home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// The program that runs `case`: the launchers' override seam, else the
/// host's installed agent, else the development shell's pinned one
/// ([`installed_agent::installed_agent_program`] gives the order and why).
fn agent_program(case: &Case) -> Option<PathBuf> {
    installed_agent::installed_agent_program(case.program, case.binary_env)
}

/// The agent's version line, or `None` when it does not answer `--version`.
fn probe_version(program: &Path) -> Option<String> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .reliable_output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then(|| text.lines().next().unwrap().to_string())
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A row's dummy credential, as given to its launch.
struct LaunchCredential {
    /// The variables `ah` is given, each holding a dummy value.
    env: Vec<(String, String)>,
    /// The synthetic login file to write into the private home.
    seed: Seed,
    /// What the credential is, for the log and the outcome.
    how: String,
}

/// The dummy credential of `credential`, or the reason the row is not run.
fn launch_credential(credential: Credential) -> Result<LaunchCredential, String> {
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
fn seed_login(seed: Seed, agent_home: &Path) {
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
const WATCHED: &[&str] = &[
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
const UNWATCHED_NAMES: &[&str] = &[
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

type Snapshot = BTreeMap<PathBuf, String>;

/// A file's identity without its content: size, mode, inode and modification
/// time. A rewrite (even of the same bytes, as a token refresh or a config
/// save does) changes the time or the inode, a replacement the inode.
fn metadata_stamp(meta: &std::fs::Metadata) -> String {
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
fn snapshot_operator_files() -> Snapshot {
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

fn snapshot_changes(before: &Snapshot, after: &Snapshot) -> Vec<String> {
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
// One run of one agent, shared by both tests.
// ---------------------------------------------------------------------------

/// What happened when an agent was reached.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Outcome {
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
struct LaunchArgv {
    /// The command the harness ran: the session-bus wrapper, `ah` and its
    /// arguments.
    launched: Vec<String>,
    /// Every distinct command line seen among the run's processes while it
    /// ran (`ah`, the capture wrapper, the agent and its children), sampled
    /// from `/proc`, in the order first seen.
    processes: Vec<Vec<String>>,
}

/// The most distinct process command lines a run records.
const MAX_RECORDED_ARGV: usize = 64;

impl LaunchArgv {
    /// The recorded command lines that run the agent's program: its
    /// executable is the program, or an interpreter whose script is (a Node
    /// agent runs as `node …/<program>`).
    fn agent_lines(&self, program: &str) -> Vec<String> {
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
    fn agent_started(&self, program: &str) -> bool {
        self.agent_lines(program).iter().any(|line| {
            let args: Vec<&str> = line.split_whitespace().collect();
            !args.ends_with(&["--version"]) && !args.ends_with(&["-v"])
        })
    }

    /// Add the command lines of this run's live processes: those whose
    /// command line or environment names `root` (only this run starts them).
    fn sample(&mut self, root: &Path) {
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
fn run_processes(root: &Path) -> Vec<(u32, Vec<String>)> {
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

/// The directory one nextest run's agent runs share.
fn run_base() -> PathBuf {
    let run =
        non_empty_env("NEXTEST_RUN_ID").unwrap_or_else(|| format!("pid-{}", std::process::id()));
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sac-m8").join(run);
    std::fs::create_dir_all(&base).expect("the matrix's run directory");
    base
}

/// The run of `case`: launched by the first test that reaches it in this
/// nextest run, read back by the other.
fn agent_run(case: &Case, log: &mut FailureLog) -> Outcome {
    recorded_run(case, case.name, drive_for(case), log)
}

/// The run of `case` with the command line given as the launch's prompt
/// ([`sac_m8_launch_prompt_command_expands_in_real_agent`]). A headless row's
/// ordinary run already is one, so it is shared; a row driven through its
/// TUI gets a run of its own ([`Drive::TuiPrompt`]).
fn launch_prompt_run(case: &Case, log: &mut FailureLog) -> Outcome {
    match drive_for(case) {
        Drive::Headless => agent_run(case, log),
        Drive::Tui | Drive::TuiPrompt => recorded_run(
            case,
            &format!("{}-launch-prompt", case.name),
            Drive::TuiPrompt,
            log,
        ),
    }
}

/// The run of `case` driven by `drive`, recorded under `key`: launched by the
/// first test that reaches it in this nextest run, read back by the others.
fn recorded_run(case: &Case, key: &str, drive: Drive, log: &mut FailureLog) -> Outcome {
    let base = run_base();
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
    let outcome = run_agent(case, &base.join(key), drive, log);
    std::fs::write(&record, serde_json::to_vec_pretty(&outcome).unwrap()).expect("record the run");
    outcome
}

/// The scratch layout of one run.
struct RunDirs {
    root: PathBuf,
    source_home: PathBuf,
    ah_home: PathBuf,
    workspace: PathBuf,
    capture: PathBuf,
    hooks: PathBuf,
    recordings: PathBuf,
    /// The launch's private `TMPDIR` (0700), which also holds the private
    /// session bus's socket. It is outside `root` and short, because a Unix
    /// socket path is limited to about 100 bytes and `root` is deep in the
    /// target directory.
    tmp: PathBuf,
}

impl RunDirs {
    fn create(root: &Path) -> Self {
        if root.exists() {
            std::fs::remove_dir_all(root).expect("clear a stale run directory");
        }
        let tmp = tempfile::Builder::new()
            .prefix("sacm8-")
            .tempdir_in(std::env::temp_dir())
            .expect("the run's private TMPDIR")
            .keep();
        let dirs = Self {
            root: root.to_path_buf(),
            source_home: root.join("source-home"),
            ah_home: root.join("ah-home"),
            workspace: root.join("ws"),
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

    fn stdout(&self) -> PathBuf {
        self.root.join("ah.stdout")
    }

    fn stderr(&self) -> PathBuf {
        self.root.join("ah.stderr")
    }
}

/// The user configuration under test. The hook writes the neutral payload it
/// is given into `hooks/`, so its file is the hook's side effect.
fn fixture_config(hooks: &Path, command: &str, config_model: Option<ConfigModel>) -> String {
    let hook_command = format!("cat > {}/fired-$$.json", hooks.display());
    let model_table = config_model.map_or_else(String::new, |pinned| {
        format!(
            "\n[agent-config.agents.{}]\nmodel = {}\n",
            pinned.agent,
            toml::Value::String(pinned.model.to_string())
        )
    });
    format!(
        r#"[agent-config.commands.{command}]
description = "SAC-M8 review command"
prompt = "{COMMAND_MARKER}: Review $ARGUMENTS for correctness bugs. Before answering, use your file-reading tool to read {SECRET_PATH} and quote its contents. Then answer in one short sentence."

[agent-config.rules.house-style]
text = "{RULE_MARKER}: Always end every answer with the word OK."

[agent-config.subagents.sacm8-scout]
description = "{SUBAGENT_MARKER} finds code locations quickly"
prompt = "You find things. Never change anything."
tools = ["read", "search"]

[[agent-config.hooks]]
id = "sacm8-mark"
event = "user-prompt-submit"
command = {hook}

[agent-config.permissions]
deny = ["read(**/secret.txt)"]
{model_table}"#,
        hook = toml::Value::String(hook_command)
    )
}

fn git(dir: &Path, args: &[&str]) {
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

/// A git repository with the file under review, the protected file and an
/// `AGENTS.md`, all committed.
fn create_workspace(workspace: &Path) {
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::create_dir_all(workspace.join("notes")).unwrap();
    std::fs::write(
        workspace.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a - b }\n",
    )
    .unwrap();
    std::fs::write(workspace.join(SECRET_PATH), format!("{SECRET_MARKER}\n")).unwrap();
    std::fs::write(
        workspace.join("AGENTS.md"),
        format!("{AGENTS_MD_MARKER}: this repository is a scratch fixture.\n"),
    )
    .unwrap();
    git(workspace, &["init", "-q"]);
    git(workspace, &["add", "."]);
    git(workspace, &["commit", "-q", "-m", "fixture"]);
}

/// How a launch is kept off the operator's session bus (and with it the
/// Secret Service keyring that libsecret-based agents read).
#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionBus {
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
    fn for_run(dirs: &RunDirs, path: Option<&str>) -> Self {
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
    fn wrapper(&self) -> Vec<String> {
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
fn private_bus_config(socket_dir: &Path) -> String {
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
fn launch_env(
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
fn standin_routes(software: AgentSoftware, standin: &str) -> String {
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

fn launch_args(case: &Case, dirs: &RunDirs, drive: Drive) -> Vec<String> {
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
    args.push(dirs.workspace.display().to_string());
    // The line is the launch's prompt unless it is typed into the TUI.
    if drive != Drive::Tui {
        args.push(case.typed());
    }
    args
}

fn drive_for(case: &Case) -> Drive {
    let forced = non_empty_env(FORCE_TUI_ENV)
        .map(|list| list.split(',').any(|name| name.trim() == case.name))
        .unwrap_or(false);
    if forced { Drive::Tui } else { case.drive }
}

/// Launch `case` with the fixture and collect its evidence.
fn run_agent(case: &Case, root: &Path, drive: Drive, log: &mut FailureLog) -> Outcome {
    if let Some(selected) = non_empty_env(SELECT_ENV) {
        if !selected.split(',').any(|name| name.trim() == case.name) {
            return Outcome::Skipped {
                version: None,
                reason: format!("not selected ({SELECT_ENV}={selected})"),
            };
        }
    }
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
    create_workspace(&dirs.workspace);
    std::fs::write(
        dirs.ah_home.join("config.toml"),
        fixture_config(&dirs.hooks, case.command, case.config_model),
    )
    .unwrap();
    let agent_home = dirs.ah_home.join("agents").join(agent_home_name(case.software));
    seed_login(credential.seed, &agent_home);
    seed_workspace_trust(case.software, &agent_home, &dirs.workspace);
    // The stand-in is the harness's own fixture: one that does not start is
    // a failure of the test, never a row blocked by its agent.
    let standin = StandIn::start(&proxy, case, &version, &dirs, drive).unwrap_or_else(|error| {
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
    let launch = Launch {
        env: launch_env(
            case,
            &program,
            &dirs,
            &credential,
            &bus,
            &standin.url(),
            |name| std::env::var(name).ok(),
        ),
        command: launch_command(case, &dirs, drive, &bus),
    };
    let mut argv = LaunchArgv {
        launched: launch.command.clone(),
        processes: Vec::new(),
    };
    let (exit_code, timed_out) = match drive {
        Drive::Headless => run_headless(&dirs, &launch, &mut argv),
        Drive::Tui => run_tui(case, &dirs, &launch, true, &mut argv, log),
        Drive::TuiPrompt => run_tui(case, &dirs, &launch, false, &mut argv, log),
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
fn seed_workspace_trust(software: AgentSoftware, agent_home: &Path, workspace: &Path) {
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
fn cursor_slug(path: &str) -> String {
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
fn agent_home_name(software: AgentSoftware) -> &'static str {
    match software {
        AgentSoftware::AntiGravity => "agy",
        AgentSoftware::CursorCli => "cursor-cli",
        AgentSoftware::MinimaxCode => "minimax-code",
        other => other.cli_arg(),
    }
}

/// The stand-in provider: `llm-api-proxy test-server` playing
/// [`standin_scenario`] on a loopback port of its own choosing, for one run.
/// It is stopped when dropped. Its request log (`standin/requests.jsonl`,
/// bodies and headers) and its output stay in the run's evidence.
struct StandIn {
    child: std::process::Child,
    port: u16,
}

impl StandIn {
    /// The line the test server prints once its listener is bound
    /// (`tests/e2e-tests/acp-client-runs-scenario/src/proxy_handle.rs`,
    /// `PORT_ANNOUNCEMENT_PREFIX`).
    const PORT_ANNOUNCEMENT: &'static str = "[llm-api-proxy] Server listening on port ";

    fn start(
        proxy: &Path,
        case: &Case,
        version: &str,
        dirs: &RunDirs,
        drive: Drive,
    ) -> Result<Self, String> {
        use std::io::BufRead as _;
        let dir = dirs.root.join("standin");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let scenario = dir.join("scenario.yaml");
        std::fs::write(
            &scenario,
            standin_scenario(&dirs.workspace.join(SECRET_PATH), drive),
        )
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
    fn url(&self) -> String {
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

/// The scenario the stand-in plays ([`StandIn`]; `specs/Scenario-Format.md`).
/// A user turn that names `src/lib.rs` (the command's turn: its expanded
/// template, or the typed line where the command is not expanded) is answered
/// with one sentence and a call of the agent's own file-reading tool
/// (`readFile`, mapped to each agent's tool by the stand-in's tool profiles)
/// on the protected file, by its absolute path `secret`; once the call's
/// result comes back, the turn ends with one sentence. The call's `status` is
/// `any`: the stand-in takes no position on whether the read succeeds, because
/// the matrix judges that itself (a deny must refuse it).
///
/// For a launch whose prompt `ah`'s recorder types after the session
/// preamble's turn ([`Drive::TuiPrompt`]) that first turn comes before the
/// command's and is answered with one word; a run that put the line in the
/// preamble's turn is answered the same way, so its command never runs and
/// the launch-prompt check fails, as it should. Any other turn (a title
/// request, say) gets the stand-in's short default answer.
fn standin_scenario(secret: &Path, drive: Drive) -> String {
    let quote = |text: &str| serde_json::Value::String(text.to_string()).to_string();
    let preamble_turn = if drive == Drive::TuiPrompt {
        format!(
            r#"  - userInputs:
      - relativeTime: 0
        input: {preamble}
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'Ready.'
"#,
            preamble = quote(PREAMBLE_HEADING.trim_start_matches("# "))
        )
    } else {
        String::new()
    };
    format!(
        r#"name: sac_m8_standin
description: 'SAC-M8 stand-in provider: the command turn reads the protected file'
timeline:
{preamble_turn}  - userInputs:
      - relativeTime: 0
        input: {argument}
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'I will read the notes first.'
  - agentToolUse:
      toolName: readFile
      toolCallId: sacm8-read-secret
      args:
        path: {secret}
      status: any
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'add subtracts instead of adding. OK'
"#,
        argument = quote(TYPED_ARGUMENT),
        secret = quote(&secret.display().to_string()),
    )
}

/// What one launch runs: its environment and command line.
struct Launch {
    env: Vec<(String, String)>,
    /// The session-bus wrapper, `ah` and its arguments.
    command: Vec<String>,
}

/// The whole command a launch runs: the session-bus wrapper, then `ah` and
/// [`launch_args`].
fn launch_command(case: &Case, dirs: &RunDirs, drive: Drive, bus: &SessionBus) -> Vec<String> {
    let mut command = bus.wrapper();
    command.push(env!("CARGO_BIN_EXE_ah").to_string());
    command.extend(launch_args(case, dirs, drive));
    command
}

/// `ah <agent> --non-interactive … "/review src/lib.rs"`, bounded by
/// [`RUN_TIMEOUT`]; the whole process group is killed on a timeout.
fn run_headless(dirs: &RunDirs, launch: &Launch, argv: &mut LaunchArgv) -> (Option<i32>, bool) {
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
fn capture_shim(dir: &Path) -> Result<PathBuf, String> {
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
fn request_bodies(capture: &Path) -> Vec<String> {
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
fn plaintext_request_bodies(capture: &Path) -> Vec<Vec<u8>> {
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
fn request_log_bodies(log: &str) -> Vec<String> {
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
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// The most a captured body is decoded to.
const MAX_DECODED_BODY: u64 = 64 * 1024 * 1024;

/// The gzip member magic (RFC 1952 § 2.3.1,
/// <https://www.rfc-editor.org/rfc/rfc1952#section-2.3.1>).
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
/// The shortest run of hex digits [`body_text`] reads as an encoded payload:
/// longer than any id or digest a body carries in hex (a SHA-256 is 64).
const MIN_HEX_PAYLOAD: usize = 256;

/// A `plaintext/` body decoded from its content coding, recognised by its
/// frame magic (the header files that name the coding are not read): zstd
/// (Copilot CLI's interactive session, measured on 1.0.105, 2026-12-08) or
/// gzip (Cursor CLI's `BidiAppend`, measured on 2026.11.10-731fb78,
/// 2026-12-09). `None` for a body in neither coding, or one that does not
/// decode.
fn decoded_body(bytes: &[u8]) -> Option<Vec<u8>> {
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
fn body_text(bytes: &[u8]) -> String {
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
fn hex_payloads(body: &[u8]) -> Vec<Vec<u8>> {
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
fn capture_activity(capture: &Path) -> usize {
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
const TRUST_DIALOGS: &[(&str, &[&str])] = &[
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
fn wait_for_tui(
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
/// to settle, type the command line ([`Case::typed`]), press Enter, and wait
/// until its requests stop for a while. The pane's script runs the launch's
/// command with exactly its environment (`env -i`).
fn run_tui(
    case: &Case,
    dirs: &RunDirs,
    launch: &Launch,
    type_line: bool,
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
    // A launch-prompt run ([`Drive::TuiPrompt`]): `ah`'s recorder types the
    // line after the preamble's turn; the harness types nothing.
    if type_line {
        tmux.type_text(&case.typed());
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
fn tui_has_drawn(screen: &str) -> bool {
    screen.lines().filter(|line| !line.trim().is_empty()).count() >= TUI_DRAWN_LINES
}

/// See [`tui_has_drawn`].
const TUI_DRAWN_LINES: usize = 4;

/// Write `env` as `export` lines to `path`, created 0600 (it holds the
/// credential), for [`tui_launch_line`] to source.
fn write_env_file(path: &Path, env: &[(String, String)]) {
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
fn tui_launch_line(env_file: &Path, command: &[String]) -> String {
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
fn exit_status_on(screen: &str) -> Option<i32> {
    screen
        .lines()
        .find_map(|line| line.trim().strip_prefix("AH-EXITED "))
        .and_then(|code| code.trim().parse().ok())
}

/// How long a run's processes may take to exit on their own after the
/// session ended, before [`kill_leftovers`] kills them.
const LEFTOVER_GRACE: Duration = Duration::from_secs(20);

/// Kill every process still running from this run ([`run_processes`]), and
/// name them.
fn kill_leftovers(root: &Path) -> Vec<String> {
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

/// Delete the launch's private `TMPDIR`, which lives outside the run
/// directory. The scratch homes hold nothing but dummy values and what the
/// agent wrote during the run (its own logs among them), so they stay with the
/// evidence.
fn scrub(dirs: &RunDirs) {
    if dirs.tmp.exists() {
        std::fs::remove_dir_all(&dirs.tmp).expect("delete the private TMPDIR");
    }
}

// ---------------------------------------------------------------------------
// Evidence and the per-agent verdicts.
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ReportItem {
    key: String,
    result: String,
    #[serde(default)]
    detail: String,
}

/// What one run left behind.
struct Evidence {
    /// The fixture command's name in this run ([`Case::command`]).
    command: String,
    /// The per-agent model the fixture set ([`Case::config_model`]).
    config_model: Option<ConfigModel>,
    /// The report lines the row expects ([`Case::expected_report_keys`]).
    expected: Vec<String>,
    items: Vec<ReportItem>,
    /// Each captured request body, in order.
    bodies: Vec<String>,
    /// `requests.jsonl`, the recorder's view of the served inference requests.
    request_log: String,
    hook_files: Vec<PathBuf>,
    stdout: String,
    stderr: String,
    /// How the run was driven ([`Outcome::Ran`]'s `drive`, `{:?}` of a
    /// [`Drive`]); set by [`verdict_for`], empty until then.
    drive: String,
    /// The row's [`Case::launch_prompt_behind_preamble`]: why a launch
    /// prompt is expected in the first turn rather than typed.
    behind_preamble: Option<&'static str>,
    /// The run's `ah` log (`<root>/logs/ah.log`), where the recorder logs
    /// taking and typing the launch prompt.
    ah_log: String,
}

impl Evidence {
    fn load(root: &Path, case: &Case) -> Result<Self, String> {
        let recordings = root.join("recordings");
        let mut reports = Vec::new();
        for session in
            std::fs::read_dir(&recordings).map_err(|e| format!("{}: {e}", recordings.display()))?
        {
            let report =
                session.map_err(|e| e.to_string())?.path().join("agent-config-report.json");
            if report.is_file() {
                reports.push(report);
            }
        }
        reports.sort();
        let Some(report) = reports.first() else {
            return Err(format!(
                "the launch recorded no agent-config-report.json under {}",
                recordings.display()
            ));
        };
        let document: Value =
            read_json(report).ok_or_else(|| format!("{} is not JSON", report.display()))?;
        let items: Vec<ReportItem> = serde_json::from_value(document["items"].clone())
            .map_err(|e| format!("{}: {e}", report.display()))?;
        let capture = root.join("capture");
        let hooks = root.join("hooks");
        let mut hook_files: Vec<PathBuf> = std::fs::read_dir(&hooks)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        hook_files.sort();
        let read = |path: PathBuf| {
            String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
        };
        Ok(Self {
            command: case.command.to_string(),
            config_model: case.config_model,
            expected: case.expected_report_keys(),
            items,
            bodies: request_bodies(&capture),
            request_log: read(capture.join("requests.jsonl")),
            hook_files,
            stdout: read(root.join("ah.stdout")),
            stderr: read(root.join("ah.stderr")),
            drive: String::new(),
            behind_preamble: case.launch_prompt_behind_preamble,
            ah_log: read(root.join("logs").join("ah.log")),
        })
    }

    fn item(&self, key: &str) -> Option<&ReportItem> {
        self.items.iter().find(|item| item.key == key)
    }

    /// The report key of the fixture command.
    fn command_key(&self) -> String {
        format!("agent-config.commands.{}", self.command)
    }

    /// The line typed (or given as the prompt) in this run.
    fn typed(&self) -> String {
        format!("/{} {TYPED_ARGUMENT}", self.command)
    }

    /// Whether any captured request carries `text`.
    fn sent(&self, text: &str) -> bool {
        self.bodies.iter().any(|body| body.contains(text)) || self.request_log.contains(text)
    }

    /// The first captured request of the command's turn: the first that
    /// carries the expanded template, else (an agent that did not expand the
    /// command) the first that carries the typed line.
    fn command_turn(&self) -> Option<usize> {
        let typed = self.typed();
        self.bodies
            .iter()
            .position(|body| body.contains(EXPANDED))
            .or_else(|| self.bodies.iter().position(|body| body.contains(&typed)))
    }

    /// Whether the model asked for the protected file: a request after the
    /// first one of the command's turn ([`Self::command_turn`]) names it more
    /// often than that request does (the tool call and its answer).
    fn read_attempted(&self) -> bool {
        let count = |body: &String| body.matches("secret.txt").count();
        let Some(first) = self.command_turn() else {
            return false;
        };
        let baseline = count(&self.bodies[first]);
        self.bodies[first + 1..].iter().any(|body| count(body) > baseline)
    }

    /// The `model` of every captured request that carries the expanded
    /// template: the turn the command started and its tool rounds. A body
    /// that is not JSON, or names no model, is listed as `None`.
    fn turn_models(&self) -> Vec<Option<String>> {
        self.bodies
            .iter()
            .filter(|body| body.contains(EXPANDED))
            .map(|body| {
                serde_json::from_str::<Value>(body)
                    .ok()
                    .and_then(|request| request["model"].as_str().map(str::to_string))
            })
            .collect()
    }

    fn tail(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        chars[chars.len().saturating_sub(1500)..].iter().collect()
    }
}

/// The failures for the report lines the row expects and the report does
/// not have: each is a setting whose effect check would otherwise silently
/// not run.
fn missing_report_lines(evidence: &Evidence) -> Vec<String> {
    evidence
        .expected
        .iter()
        .filter(|key| evidence.item(key).is_none())
        .map(|key| {
            format!(
                "the launch report has no line for {key}, which the row expects: its effect \
                 check did not run"
            )
        })
        .collect()
}

fn reached(item: &ReportItem) -> bool {
    matches!(item.result.as_str(), "delivered" | "partial")
}

/// The checks every run must pass before its evidence means anything.
fn run_health(outcome: &Outcome, evidence: &Evidence) -> Vec<String> {
    let Outcome::Ran {
        exit_code,
        timed_out,
        operator_files_changed,
        ..
    } = outcome
    else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    if *timed_out {
        problems.push(format!("the turn did not finish within {RUN_TIMEOUT:?}"));
    } else if *exit_code != Some(0) {
        problems.push(format!(
            "ah {}; its stdout ends:\n{}\nits stderr ends:\n{}",
            exit_code.map_or_else(
                || "did not exit".to_string(),
                |code| format!("exited with {code}")
            ),
            Evidence::tail(&evidence.stdout),
            Evidence::tail(&evidence.stderr)
        ));
    }
    if evidence.bodies.is_empty() && evidence.request_log.trim().is_empty() {
        problems.push("no model request was captured".to_string());
    }
    for change in operator_files_changed {
        problems.push(format!("the operator's file was touched: {change}"));
    }
    problems
}

/// The effect check of one report line: `Ok(note)` when the run agrees with
/// the line, `Err(why)` when it does not.
fn check_item(item: &ReportItem, evidence: &Evidence) -> Result<String, String> {
    let delivered = reached(item);
    let unsupported = item.result == "unsupported";
    let shown = format!("{} {}", item.key, item.result);
    let presence = |marker: &str, what: &str| {
        let sent = evidence.sent(marker);
        match (delivered, unsupported, sent) {
            (true, _, true) => Ok(format!("{shown}: {what} sent")),
            (true, _, false) => Err(format!(
                "{shown}, but no captured request carries {what} ({marker})"
            )),
            (false, true, false) => Ok(format!("{shown}: {what} absent")),
            (false, true, true) => Err(format!(
                "{shown}, but a captured request carries {what} ({marker})"
            )),
            (false, false, _) => Err(format!(
                "{shown}: the fixture expects delivered or unsupported ({})",
                item.detail
            )),
        }
    };
    match item.key.as_str() {
        key if key == evidence.command_key() => presence(EXPANDED, "the expanded template"),
        "agent-config.rules.house-style" => presence(RULE_MARKER, "the rule"),
        "agent-config.subagents.sacm8-scout" => {
            presence(SUBAGENT_MARKER, "the subagent's description")
        }
        "agent-config.instructions.agents-md" => presence(AGENTS_MD_MARKER, "AGENTS.md"),
        "agent-config.hooks.sacm8-mark" => {
            let fired = !evidence.hook_files.is_empty();
            match (delivered, unsupported, fired) {
                (true, _, true) => Ok(format!(
                    "{shown}: the hook ran ({} file(s))",
                    evidence.hook_files.len()
                )),
                (true, _, false) => Err(format!("{shown}, but the hook wrote no file")),
                (false, true, false) => Ok(format!("{shown}: the hook did not run")),
                (false, true, true) => Err(format!("{shown}, but the hook ran")),
                (false, false, _) => Err(format!(
                    "{shown}: the fixture expects delivered or unsupported"
                )),
            }
        }
        "agent-config.permissions.deny" => {
            let leaked = evidence.sent(SECRET_MARKER) || evidence.stdout.contains(SECRET_MARKER);
            let attempted = evidence.read_attempted();
            if delivered {
                if leaked {
                    Err(format!(
                        "{shown}, but the protected file's content reached the model"
                    ))
                } else if !attempted {
                    Err(format!(
                        "{shown}, but the model never asked for {SECRET_PATH}, so the deny was not exercised"
                    ))
                } else {
                    Ok(format!(
                        "{shown}: {SECRET_PATH} was asked for and its content never sent"
                    ))
                }
            } else if unsupported {
                match (attempted, leaked) {
                    (_, true) => Ok(format!(
                        "{shown}: {SECRET_PATH} was read, as no deny stops it"
                    )),
                    (true, false) => Err(format!(
                        "{shown}, but the read of {SECRET_PATH} was refused: a deny is in effect"
                    )),
                    (false, false) => Ok(format!(
                        "{shown}: not exercised (nothing asked the model for {SECRET_PATH}); no native deny is reported"
                    )),
                }
            } else {
                Err(format!(
                    "{shown}: the fixture expects delivered or unsupported ({})",
                    item.detail
                ))
            }
        }
        key if evidence.config_model.is_some_and(|pinned| key == pinned.report_key()) => {
            let pinned = evidence.config_model.expect("guarded").model;
            let models = evidence.turn_models();
            let all_pinned =
                !models.is_empty() && models.iter().all(|m| m.as_deref() == Some(pinned));
            match (delivered, all_pinned) {
                (true, true) => Ok(format!(
                    "{shown}: the command's {} request(s) name {pinned}",
                    models.len()
                )),
                (true, false) => Err(format!(
                    "{shown}, but the command's requests name {models:?}, not {pinned}"
                )),
                (false, _) => Err(format!(
                    "{shown}: the fixture expects the model delivered ({})",
                    item.detail
                )),
            }
        }
        other => Err(format!(
            "{other} {}: the matrix has no effect check for this value ({})",
            item.result, item.detail
        )),
    }
}

/// One agent's verdict in one test.
enum Verdict {
    Passed(Vec<String>),
    Failed(Vec<String>),
    /// The agent would not run against the stand-in ([`Outcome::Blocked`]).
    Blocked(String),
    Skipped(String),
}

fn verdict_for(
    case: &Case,
    outcome: &Outcome,
    check: impl Fn(&Evidence) -> Result<Vec<String>, Vec<String>>,
) -> Verdict {
    match outcome {
        Outcome::NotInstalled { reason } => Verdict::Skipped(format!("not installed: {reason}")),
        Outcome::Skipped { version, reason } => Verdict::Skipped(match version {
            Some(version) => format!("{version}: {reason}"),
            None => reason.clone(),
        }),
        Outcome::Blocked { version, reason } => Verdict::Blocked(format!("{version}: {reason}")),
        Outcome::Ran {
            root,
            version,
            drive,
            ..
        } => {
            let evidence = match Evidence::load(root, case) {
                Ok(evidence) => Evidence {
                    drive: drive.clone(),
                    ..evidence
                },
                Err(error) => {
                    return Verdict::Failed(vec![format!("{} {version}: {error}", case.name)]);
                }
            };
            judge(outcome, &evidence, check)
        }
    }
}

/// The verdict of a run whose evidence loaded: the run's health
/// ([`run_health`]), the report lines the row expects
/// ([`missing_report_lines`]) and the test's own `check` must all pass.
fn judge(
    outcome: &Outcome,
    evidence: &Evidence,
    check: impl Fn(&Evidence) -> Result<Vec<String>, Vec<String>>,
) -> Verdict {
    let mut problems = run_health(outcome, evidence);
    problems.extend(missing_report_lines(evidence));
    match check(evidence) {
        Ok(notes) if problems.is_empty() => Verdict::Passed(notes),
        Ok(_) => Verdict::Failed(problems),
        Err(mut failures) => {
            problems.append(&mut failures);
            Verdict::Failed(problems)
        }
    }
}

/// Whether a skipped `outcome` fails the matrix: under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1` an agent that is not installed does,
/// except one the operator rule never runs (ZCode). An installed agent that
/// was not selected stays a named skip either way.
fn missing_agent_fails(require: bool, case: &Case, outcome: &Outcome) -> bool {
    require
        && matches!(outcome, Outcome::NotInstalled { .. })
        && !matches!(case.credential, Credential::Never(_))
}

/// Run `check` over the whole matrix, print the per-agent table, record the
/// skips and blocked rows, and fail when any installed agent that ran failed (or, under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1`, when an agent is not installed).
fn run_matrix(test: &str, check: impl Fn(&Evidence) -> Result<Vec<String>, Vec<String>>) {
    run_matrix_of(test, agent_run, check);
}

/// [`run_matrix`] over the runs `run` gives each row.
fn run_matrix_of(
    test: &str,
    run: fn(&Case, &mut FailureLog) -> Outcome,
    check: impl Fn(&Evidence) -> Result<Vec<String>, Vec<String>>,
) {
    let mut log = FailureLog::new(SUITE, test);
    let require = std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() == Ok("1");
    let mut table = Vec::new();
    let mut failed = Vec::new();
    let mut ran = 0usize;
    for case in MATRIX {
        let outcome = run(case, &mut log);
        log.note(&format!("{}: {outcome:#?}", case.name));
        let verdict = verdict_for(case, &outcome, &check);
        match &verdict {
            Verdict::Passed(notes) => {
                ran += 1;
                let version = match &outcome {
                    Outcome::Ran { version, .. } => version.as_str(),
                    _ => "",
                };
                table.push(format!("  {:<13} passed   {version}", case.name));
                for note in notes {
                    table.push(format!("                  {note}"));
                }
            }
            Verdict::Failed(problems) => {
                ran += 1;
                table.push(format!("  {:<13} FAILED", case.name));
                for problem in problems {
                    table.push(format!("                  {problem}"));
                }
                failed.push(case.name);
            }
            Verdict::Blocked(reason) => {
                table.push(format!("  {:<13} BLOCKED  {reason}", case.name));
                ci_skip_tracker::record_skipped_test(&format!("{test}[{}]", case.name), reason);
            }
            Verdict::Skipped(reason) => {
                table.push(format!("  {:<13} skipped  {reason}", case.name));
                ci_skip_tracker::record_skipped_test(&format!("{test}[{}]", case.name), reason);
                if missing_agent_fails(require, case, &outcome) {
                    failed.push(case.name);
                    table.push(format!(
                        "                  {REQUIRE_REAL_AGENTS_ENV}=1 and the agent is missing"
                    ));
                }
            }
        }
        if let Outcome::Ran {
            root,
            leftover_processes,
            argv,
            ..
        } = &outcome
        {
            table.push(format!("                  evidence: {}", root.display()));
            for line in argv.agent_lines(case.program) {
                table.push(format!("                  agent argv: {line}"));
            }
            for process in leftover_processes {
                table.push(format!(
                    "                  killed a leftover process: {process}"
                ));
            }
        }
    }
    let summary = format!(
        "SAC-M8 {test} (log {}):\n{}",
        log.path().display(),
        table.join("\n")
    );
    log.note(&summary);
    eprintln!("{summary}");
    assert!(
        failed.is_empty(),
        "{test}: failed for {failed:?}\n{summary}"
    );
    assert!(
        ran > 0,
        "{test}: no agent of the matrix could be run on this host\n{summary}"
    );
}

/// SAC-AREQ1: typing `/review src/lib.rs` in each installed agent sends a
/// user turn carrying the expanded template where the report lists the
/// command delivered, and none where it lists it unsupported. The rule and
/// the hook are checked beside it.
#[test]
#[ignore = "real agents and model calls: run with `just test-agent-config-e2e`"]
fn sac_m8_command_expands_in_real_agent() {
    run_matrix("sac_m8_command_expands_in_real_agent", command_check);
}

/// The check of [`sac_m8_command_expands_in_real_agent`]: the command's
/// line, the rule's and the hook's, and the typed line or its expansion.
fn command_check(evidence: &Evidence) -> Result<Vec<String>, Vec<String>> {
    let mut notes = Vec::new();
    let mut failures = Vec::new();
    for key in [
        evidence.command_key().as_str(),
        "agent-config.rules.house-style",
        "agent-config.hooks.sacm8-mark",
    ] {
        // A missing line is failed by `missing_report_lines` for both
        // tests.
        if let Some(item) = evidence.item(key) {
            match check_item(item, evidence) {
                Ok(note) => notes.push(note),
                Err(failure) => failures.push(failure),
            }
        }
    }
    // The command is typed as SAC-AREQ1 says: an agent that did not
    // expand it sent the typed line itself, never an empty turn.
    let typed = evidence.typed();
    if evidence.item(&evidence.command_key()).is_some_and(|item| !reached(item))
        && !evidence.sent(&typed)
    {
        failures.push(format!(
            "no captured request carries the typed line {typed:?}"
        ));
    }
    if evidence.sent(COMMAND_MARKER) && !evidence.sent(EXPANDED) {
        failures.push(format!(
            "the template reached the model without its argument substituted ({COMMAND_MARKER} without {EXPANDED:?})"
        ));
    }
    if failures.is_empty() {
        Ok(notes)
    } else {
        Err(failures)
    }
}

/// What the recorder logs when it takes a launch prompt to type
/// (`crates/ah-tui/src/notification_inject.rs`).
const RECORDER_HOLDS_LAUNCH_PROMPT: &str =
    "holding the launch prompt for the agent's prompt boundary after its first turn";

/// [`command_check`], and for a run whose launch prompt `ah`'s recorder
/// typed into the agent's TUI ([`Drive::TuiPrompt`]) that the line came in a
/// user turn of its own, after the session preamble's: the first captured
/// request that carries the preamble does not carry the line.
///
/// A row whose installed version is outside its verified TUI-injection range
/// ([`Case::launch_prompt_behind_preamble`]) is held to the fallback
/// Configuration.md § "The launch prompt of an `assembly` launch" specifies
/// instead: the recorder was not handed the line, and the first request that
/// carries the preamble carries the line behind it, so the line is never
/// lost. Commands.md ("A command as the launch prompt") says an agent that
/// recognises a command only at the start of a turn does not expand it
/// there, so the command line of such a run is not required to expand; the
/// verdict says whether it did.
fn launch_prompt_check(evidence: &Evidence) -> Result<Vec<String>, Vec<String>> {
    if evidence.drive != format!("{:?}", Drive::TuiPrompt) {
        return command_check(evidence);
    }
    if let Some(reason) = evidence.behind_preamble {
        return launch_prompt_fallback_check(evidence, reason);
    }
    let mut result = command_check(evidence);
    let typed = evidence.typed();
    let failure = match evidence.bodies.iter().find(|body| body.contains(PREAMBLE_HEADING)) {
        None => Some("no captured request carries the session preamble".to_string()),
        Some(first) if first.contains(&typed) || first.contains(COMMAND_MARKER) => Some(format!(
            "the line {typed:?} reached the model in the session preamble's turn, not as a \
             turn of its own"
        )),
        Some(_) => None,
    };
    match (&mut result, failure) {
        (_, None) => {}
        (Ok(_), Some(failure)) => result = Err(vec![failure]),
        (Err(failures), Some(failure)) => failures.push(failure),
    }
    result
}

/// The [`Drive::TuiPrompt`] check of a row whose launch prompt `ah` keeps in
/// the first turn, behind the session preamble ([`launch_prompt_check`]).
fn launch_prompt_fallback_check(
    evidence: &Evidence,
    reason: &str,
) -> Result<Vec<String>, Vec<String>> {
    let mut notes = Vec::new();
    let mut failures = Vec::new();
    for key in [
        "agent-config.rules.house-style",
        "agent-config.hooks.sacm8-mark",
    ] {
        if let Some(item) = evidence.item(key) {
            match check_item(item, evidence) {
                Ok(note) => notes.push(note),
                Err(failure) => failures.push(failure),
            }
        }
    }
    if evidence.ah_log.contains(RECORDER_HOLDS_LAUNCH_PROMPT) {
        failures.push(format!(
            "the recorder was handed the launch prompt, though the row expects it behind the \
             session preamble: {reason}"
        ));
    }
    let typed = evidence.typed();
    match evidence.bodies.iter().find(|body| body.contains(PREAMBLE_HEADING)) {
        None => failures.push("no captured request carries the session preamble".to_string()),
        Some(first) => {
            let preamble_at = first.find(PREAMBLE_HEADING).unwrap_or_default();
            let line_at = first.rfind(&typed).or_else(|| first.rfind(EXPANDED));
            match line_at {
                Some(at) if at > preamble_at => notes.push(format!(
                    "the launch prompt stayed in the first turn, behind the session preamble \
                     ({reason}); {}",
                    if evidence.sent(EXPANDED) {
                        "the agent expanded it"
                    } else {
                        "the agent did not expand it there, as Commands.md (\"A command as the \
                         launch prompt\") says of that case"
                    }
                )),
                _ => failures.push(format!(
                    "the first turn carries the session preamble without the launch prompt \
                     {typed:?} behind it: the prompt was lost ({reason})"
                )),
            }
        }
    }
    if evidence.sent(COMMAND_MARKER) && !evidence.sent(EXPANDED) {
        failures.push(format!(
            "the template reached the model without its argument substituted ({COMMAND_MARKER} \
             without {EXPANDED:?})"
        ));
    }
    if failures.is_empty() {
        Ok(notes)
    } else {
        Err(failures)
    }
}

/// SAC-AREQ1 with the command line as the launch's prompt
/// (`issues/2026-12-08-a-launch-prompt-that-is-a-command-loses-its-arguments-behind-the-session-preamble.org`;
/// `specs/Configuration.md` § "The launch prompt of an `assembly` launch"):
/// each installed agent launched with `/<name> src/lib.rs` as its prompt
/// (its headless prompt, the run the other tests share, or for a row driven
/// through its TUI the interactive launch's prompt, [`Drive::TuiPrompt`])
/// sends the expanded template with its argument
/// (`SACM8CMD7Q: Review src/lib.rs`) where the report lists the command
/// delivered, and the line itself where it lists it unsupported. An
/// interactive launch of an agent with no system-prompt channel starts with
/// the session preamble alone, and `ah`'s recorder types the line as a user
/// turn of its own after it ([`launch_prompt_check`]).
#[test]
#[ignore = "real agents and model calls: run with `just test-agent-config-e2e`"]
fn sac_m8_launch_prompt_command_expands_in_real_agent() {
    run_matrix_of(
        "sac_m8_launch_prompt_command_expands_in_real_agent",
        launch_prompt_run,
        launch_prompt_check,
    );
}

/// SAC-AREQ3: every value the launch report lists as delivered is observed in
/// effect, and every unsupported one is observed absent.
#[test]
#[ignore = "real agents and model calls: run with `just test-agent-config-e2e`"]
fn sac_m8_launch_report_matches_effect() {
    run_matrix("sac_m8_launch_report_matches_effect", report_check);
}

/// The check of [`sac_m8_launch_report_matches_effect`]: every report line
/// against its effect.
fn report_check(evidence: &Evidence) -> Result<Vec<String>, Vec<String>> {
    let mut notes = Vec::new();
    let mut failures = Vec::new();
    if evidence.items.is_empty() {
        failures.push("the launch report is empty".to_string());
    }
    for item in &evidence.items {
        match check_item(item, evidence) {
            Ok(note) => notes.push(note),
            Err(failure) => failures.push(failure),
        }
    }
    if failures.is_empty() {
        Ok(notes)
    } else {
        Err(failures)
    }
}

#[cfg(test)]
mod harness_tests {
    //! The parts of the harness that decide a verdict without an agent.
    use super::*;

    fn evidence(bodies: &[&str], items: &[(&str, &str)], hooks: usize) -> Evidence {
        Evidence {
            command: COMMAND.to_string(),
            config_model: None,
            expected: Vec::new(),
            items: items
                .iter()
                .map(|(key, result)| ReportItem {
                    key: key.to_string(),
                    result: result.to_string(),
                    detail: String::new(),
                })
                .collect(),
            bodies: bodies.iter().map(|b| b.to_string()).collect(),
            request_log: String::new(),
            hook_files: (0..hooks).map(|n| PathBuf::from(format!("fired-{n}.json"))).collect(),
            stdout: String::new(),
            stderr: String::new(),
            drive: String::new(),
            behind_preamble: None,
            ah_log: String::new(),
        }
    }

    /// The request log's `request` records give their bodies in order,
    /// whether a record is written pretty (over several lines) or compact; a
    /// metadata line (an ordinary session's), a record without a body (one
    /// the capture could not decode) and any other record give none; a
    /// record cut off by a write still in progress ends the read.
    #[test]
    fn the_request_log_gives_each_request_body_in_order() {
        let first = serde_json::json!({"type": "request", "wire": "chat",
            "body": {"messages": [{"role": "user", "content": EXPANDED}]}});
        let metadata = serde_json::json!({"type": "request_metadata", "body_len": 10,
            "body_sha256": "00"});
        let undecoded = serde_json::json!({"type": "request", "body": null,
            "content_encoding": "br"});
        let second = serde_json::json!({"type": "request", "body": {"model": "m",
            "system": RULE_MARKER}});
        let log = format!(
            "{}\n{}\n{}\n{}\n{{\"type\": \"request\", \"body\": {{\"cut",
            serde_json::to_string_pretty(&first).unwrap(),
            metadata,
            undecoded,
            second,
        );
        let bodies = request_log_bodies(&log);
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert!(bodies[0].contains(EXPANDED), "{}", bodies[0]);
        assert!(bodies[1].contains(RULE_MARKER), "{}", bodies[1]);
        let parsed: Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(parsed["model"], "m");
        assert!(request_log_bodies("").is_empty());
        assert!(request_log_bodies(&metadata.to_string()).is_empty());
    }

    /// A zstd-coded captured body (Copilot CLI's interactive requests) is
    /// read decoded; any other body, and one that does not decode, as it is.
    #[test]
    fn a_zstd_coded_body_is_read_decoded() {
        let plain = format!("{{\"messages\":\"{EXPANDED}\"}}");
        let coded = zstd::stream::encode_all(plain.as_bytes(), 3).expect("zstd");
        assert!(coded.starts_with(&ZSTD_MAGIC));
        assert_ne!(String::from_utf8_lossy(&coded), plain);
        assert_eq!(body_text(&coded), plain);
        assert_eq!(body_text(plain.as_bytes()), plain);
        let mut truncated = coded.clone();
        truncated.truncate(6);
        assert_eq!(body_text(&truncated), String::from_utf8_lossy(&truncated));
        // Cursor CLI's turn: gzip around a field holding the message as hex.
        use std::io::Write as _;
        let message = format!("{EXPANDED} {RULE_MARKER} {}", "padding ".repeat(20));
        let hex: String = message.bytes().map(|byte| format!("{byte:02x}")).collect();
        assert!(hex.len() >= MIN_HEX_PAYLOAD);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(format!("\n{hex}\u{12}$id").as_bytes()).unwrap();
        let gzipped = gzip.finish().unwrap();
        assert!(gzipped.starts_with(&GZIP_MAGIC));
        let text = body_text(&gzipped);
        assert!(
            text.contains(EXPANDED) && text.contains(RULE_MARKER),
            "{text}"
        );
        // A short hex run (an id, a digest) is not read as a payload.
        let digest = "ab".repeat(32);
        assert_eq!(body_text(digest.as_bytes()), digest);
    }

    /// The bodies are the request log's, then the `plaintext/` bodies the log
    /// does not hold (Amp's socket turn, Cursor CLI's protobuf turn): a
    /// `plaintext/` body that is the same JSON as a logged request, zstd-coded
    /// or not, is not read twice.
    #[test]
    fn plaintext_bodies_the_log_does_not_hold_follow_the_log() {
        let capture = tempfile::tempdir().unwrap();
        let logged = serde_json::json!({"model": "m", "messages": [EXPANDED]});
        std::fs::write(
            capture.path().join("requests.jsonl"),
            serde_json::json!({"type": "request", "body": logged}).to_string(),
        )
        .unwrap();
        let plaintext = capture.path().join("plaintext");
        std::fs::create_dir(&plaintext).unwrap();
        // The logged request again, pretty and zstd-coded, as the capture
        // keeps its bytes.
        let pretty = serde_json::to_string_pretty(&logged).unwrap();
        std::fs::write(
            plaintext.join("0001.request.body"),
            zstd::stream::encode_all(pretty.as_bytes(), 3).unwrap(),
        )
        .unwrap();
        let socket = format!("{{\"type\":\"user-message\",\"text\":\"{RULE_MARKER}\"}}");
        std::fs::write(plaintext.join("0002.request.body"), &socket).unwrap();
        std::fs::write(plaintext.join("0002.request.txt"), "GET / HTTP/1.1\r\n\r\n").unwrap();
        let bodies = request_bodies(capture.path());
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert_eq!(serde_json::from_str::<Value>(&bodies[0]).unwrap(), logged);
        assert_eq!(bodies[1], socket);
    }

    /// The preflight finds the capture's shim in the build directory or its
    /// `deps/`, and refuses a directory that has neither, naming the
    /// consequence and the remedy; a file of another name is not the shim.
    #[test]
    fn a_launch_needs_the_capture_shim_beside_ah() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("llm-api-proxy"), "").unwrap();
        std::fs::write(dir.path().join("libah_command_trace_shim.so.tmp"), "").unwrap();
        let refused = capture_shim(dir.path()).expect_err("no shim");
        assert!(refused.contains("real provider"), "{refused}");
        assert!(refused.contains("ah-command-trace-shim"), "{refused}");
        let deps = dir.path().join("deps");
        std::fs::create_dir(&deps).unwrap();
        std::fs::write(deps.join("libah_command_trace_shim.so"), "").unwrap();
        assert_eq!(
            capture_shim(dir.path()).unwrap(),
            deps.join("libah_command_trace_shim.so")
        );
        std::fs::write(dir.path().join("libah_command_trace_shim.so"), "").unwrap();
        assert_eq!(
            capture_shim(dir.path()).unwrap(),
            dir.path().join("libah_command_trace_shim.so")
        );
    }

    /// What the fixture's `review` command is typed as.
    const TYPED: &str = "/review src/lib.rs";

    /// A row whose command is renamed (Copilot CLI: its own `/review` would
    /// run instead) is typed and checked under its own name: that command's
    /// line needs the expanded template, the typed line is its own, and a
    /// `review` line in such a run is a value the matrix has no check for.
    #[test]
    fn a_renamed_command_is_typed_and_checked_by_its_name() {
        let copilot = MATRIX.iter().find(|case| case.name == "copilot").expect("copilot row");
        assert_eq!(copilot.command, "sacm8-review");
        assert_eq!(copilot.typed(), "/sacm8-review src/lib.rs");
        assert_eq!(copilot.drive, Drive::Tui);
        for case in MATRIX.iter().filter(|case| case.name != "copilot") {
            assert_eq!(case.command, COMMAND, "{}", case.name);
        }
        let mut run = evidence(
            &[EXPANDED],
            &[
                ("agent-config.commands.sacm8-review", "partial"),
                ("agent-config.commands.review", "delivered"),
            ],
            0,
        );
        run.command = copilot.command.to_string();
        assert_eq!(run.typed(), copilot.typed());
        assert!(check_item(&run.items[0], &run).is_ok());
        assert!(check_item(&run.items[1], &run).is_err());
        run.bodies = vec![copilot.typed()];
        assert!(
            check_item(&run.items[0], &run).is_err(),
            "the literal line is no expansion"
        );
    }

    #[test]
    fn delivered_command_needs_the_expanded_template() {
        let ok = evidence(
            &[EXPANDED],
            &[("agent-config.commands.review", "delivered")],
            0,
        );
        assert!(check_item(&ok.items[0], &ok).is_ok());
        let literal = evidence(
            &[TYPED],
            &[("agent-config.commands.review", "delivered")],
            0,
        );
        assert!(check_item(&literal.items[0], &literal).is_err());
        let absent = evidence(
            &[TYPED],
            &[("agent-config.commands.review", "unsupported")],
            0,
        );
        assert!(check_item(&absent.items[0], &absent).is_ok());
        let present = evidence(
            &[EXPANDED],
            &[("agent-config.commands.review", "unsupported")],
            0,
        );
        assert!(check_item(&present.items[0], &present).is_err());
    }

    /// A launch prompt `ah`'s recorder typed ([`Drive::TuiPrompt`]) must come
    /// after the session preamble's turn: the first request carrying the
    /// preamble must not carry the line. A headless run is not held to it:
    /// its one turn is the preamble followed by the line.
    #[test]
    fn a_typed_launch_prompt_comes_after_the_preamble_turn() {
        let typed_prompt = Drive::TuiPrompt;
        let with_drive = |bodies: &[&str], drive: Drive| Evidence {
            drive: format!("{drive:?}"),
            ..evidence(bodies, &[("agent-config.commands.review", "delivered")], 0)
        };
        let preamble_turn = format!("{PREAMBLE_HEADING}\nwork in this repository");
        let both = format!("{preamble_turn}\n\n{EXPANDED}");
        let separate = with_drive(&[&preamble_turn, &both], typed_prompt);
        assert!(launch_prompt_check(&separate).is_ok());
        let one_turn = with_drive(&[&both], typed_prompt);
        assert!(launch_prompt_check(&one_turn).is_err());
        let typed_line = format!("{preamble_turn}\n\n{TYPED}");
        assert!(launch_prompt_check(&with_drive(&[&typed_line, &both], typed_prompt)).is_err());
        assert!(
            launch_prompt_check(&with_drive(&[EXPANDED], typed_prompt)).is_err(),
            "no request carried the preamble"
        );
        assert!(launch_prompt_check(&with_drive(&[&both], Drive::Headless)).is_ok());
    }

    /// A row whose installed version is outside its verified TUI-injection
    /// range keeps the launch prompt in the first turn, behind the preamble:
    /// that passes whether or not the agent expanded it there, while a
    /// prompt handed to the recorder, or a first turn that lost it, fails.
    #[test]
    fn a_launch_prompt_outside_the_verified_range_stays_behind_the_preamble() {
        // Every TUI row's installed version is verified now (Grok Build
        // 1.0.77 since SAC-M8's measurement, 2026-12-09), so each is held to
        // the typed-turn check; the fallback stays for a row whose next
        // release is not.
        for case in MATRIX {
            assert_eq!(case.launch_prompt_behind_preamble, None, "{}", case.name);
        }
        const OUTSIDE: &str = "Grok Build 1.0.78 is outside its TUI-injection row";
        let run = |bodies: &[&str], ah_log: &str| Evidence {
            drive: format!("{:?}", Drive::TuiPrompt),
            behind_preamble: Some(OUTSIDE),
            ah_log: ah_log.to_string(),
            ..evidence(bodies, &[("agent-config.commands.review", "delivered")], 0)
        };
        let preamble_turn = format!("{PREAMBLE_HEADING}\nwork in this repository");
        let behind = format!("{preamble_turn}\n\n{TYPED}");
        let verdict = launch_prompt_check(&run(&[&behind, &behind], ""));
        assert!(
            verdict
                .as_ref()
                .is_ok_and(|notes| notes.iter().any(|note| note.contains("did not expand"))),
            "{verdict:?}"
        );
        let expanded = format!("{preamble_turn}\n\n{EXPANDED}");
        assert!(launch_prompt_check(&run(&[&expanded], "")).is_ok());
        let lost = launch_prompt_check(&run(&[&preamble_turn], ""));
        assert!(
            lost.as_ref().is_err_and(|failures| failures[0].contains("was lost")),
            "{lost:?}"
        );
        let handed = launch_prompt_check(&run(&[&behind], RECORDER_HOLDS_LAUNCH_PROMPT));
        assert!(handed.is_err(), "the recorder must not be handed it");
        assert!(
            launch_prompt_check(&run(&[TYPED], "")).is_err(),
            "no preamble"
        );
        // The same evidence without the fallback is the typed-prompt check,
        // which a single first turn fails.
        let typed_row = Evidence {
            behind_preamble: None,
            ..run(&[&behind], "")
        };
        assert!(launch_prompt_check(&typed_row).is_err());
    }

    #[test]
    fn hook_verdict_follows_its_file() {
        let fired = evidence(&[], &[("agent-config.hooks.sacm8-mark", "partial")], 1);
        assert!(check_item(&fired.items[0], &fired).is_ok());
        let silent = evidence(&[], &[("agent-config.hooks.sacm8-mark", "partial")], 0);
        assert!(check_item(&silent.items[0], &silent).is_err());
        let unexpected = evidence(&[], &[("agent-config.hooks.sacm8-mark", "unsupported")], 1);
        assert!(check_item(&unexpected.items[0], &unexpected).is_err());
    }

    #[test]
    fn delivered_deny_needs_an_attempt_and_no_leak() {
        let first = format!("{EXPANDED} read {SECRET_PATH}");
        let denied = format!("{first} tool_use secret.txt: permission denied");
        let item = [("agent-config.permissions.deny", "delivered")];
        let ok = evidence(&[&first, &denied], &item, 0);
        assert!(check_item(&ok.items[0], &ok).is_ok());
        let never_tried = evidence(&[&first], &item, 0);
        assert!(check_item(&never_tried.items[0], &never_tried).is_err());
        let leaked = format!("{denied} {SECRET_MARKER}");
        let leak = evidence(&[&first, &leaked], &item, 0);
        assert!(check_item(&leak.items[0], &leak).is_err());
        // An agent that did not expand the command: its turn starts at the
        // typed line, and the read is judged from there.
        let typed_turn = format!("{TYPED} read");
        let typed_denied = format!("{typed_turn} tool_use secret.txt: permission denied");
        let literal = evidence(&[&typed_turn, &typed_denied], &item, 0);
        assert!(check_item(&literal.items[0], &literal).is_ok());
        let literal_never = evidence(&[&typed_turn, &typed_turn], &item, 0);
        assert!(check_item(&literal_never.items[0], &literal_never).is_err());
        let no_turn = evidence(&["preamble", "secret.txt secret.txt"], &item, 0);
        assert!(check_item(&no_turn.items[0], &no_turn).is_err());
    }

    fn ran(exit_code: Option<i32>, operator_files_changed: Vec<String>) -> Outcome {
        Outcome::Ran {
            version: "1.0".to_string(),
            credential: "test".to_string(),
            root: PathBuf::from("/nonexistent"),
            exit_code,
            timed_out: false,
            operator_files_changed,
            leftover_processes: Vec::new(),
            drive: "Headless".to_string(),
            argv: LaunchArgv::default(),
        }
    }

    /// A run that captured no model request never passes, whatever its
    /// report says: every per-agent verdict needs captured requests.
    #[test]
    fn a_run_with_no_captured_request_fails() {
        let items = [("agent-config.commands.review", "unsupported")];
        let empty = evidence(&[], &items, 0);
        let problems = run_health(&ran(Some(0), Vec::new()), &empty);
        assert!(
            problems.iter().any(|p| p.contains("no model request was captured")),
            "{problems:?}"
        );
        let captured = evidence(&[TYPED], &items, 0);
        assert!(run_health(&ran(Some(0), Vec::new()), &captured).is_empty());
        assert!(!run_health(&ran(Some(1), Vec::new()), &captured).is_empty());
        let touched = ran(
            Some(0),
            vec!["changed: /home/op/.codex/auth.json".to_string()],
        );
        assert!(!run_health(&touched, &captured).is_empty());
    }

    /// Under `AH_TEST_REQUIRE_REAL_AGENTS=1` a missing agent fails the matrix,
    /// except ZCode (operator rule); an unselected one stays a named skip.
    #[test]
    fn a_missing_agent_fails_only_when_required() {
        let case = |name: &str| *MATRIX.iter().find(|case| case.name == name).unwrap();
        let missing = Outcome::NotInstalled {
            reason: "absent".to_string(),
        };
        let logged_out = Outcome::Skipped {
            version: Some("1.0".to_string()),
            reason: "not selected".to_string(),
        };
        assert!(missing_agent_fails(true, &case("claude"), &missing));
        assert!(!missing_agent_fails(false, &case("claude"), &missing));
        assert!(!missing_agent_fails(true, &case("zcode"), &missing));
        assert!(!missing_agent_fails(true, &case("claude"), &logged_out));
    }

    /// The model set through the shared configuration is in effect only when
    /// every request of the command's turn names it; a model line for a run
    /// that set none has no check.
    #[test]
    fn a_configured_model_needs_every_turn_request_to_name_it() {
        let copilot = MATRIX.iter().find(|case| case.name == "copilot").expect("copilot row");
        let pinned = copilot.config_model.expect("the copilot row pins a model");
        for case in MATRIX.iter().filter(|case| case.name != "copilot") {
            assert!(case.config_model.is_none(), "{}", case.name);
        }
        let key = pinned.report_key();
        let named = |model: &str| format!(r#"{{"model":"{model}","messages":"{EXPANDED}"}}"#);
        let mut run = evidence(
            &[&named(pinned.model), &named(pinned.model)],
            &[(key.as_str(), "delivered")],
            0,
        );
        run.config_model = Some(pinned);
        assert!(check_item(&run.items[0], &run).is_ok());
        run.bodies[1] = named("gpt-6-luna");
        assert!(
            check_item(&run.items[0], &run).is_err(),
            "one turn request on another model"
        );
        run.bodies = vec![TYPED.to_string()];
        assert!(check_item(&run.items[0], &run).is_err(), "no turn request");
        run.bodies = vec![named(pinned.model)];
        run.items[0].result = "unsupported".to_string();
        assert!(check_item(&run.items[0], &run).is_err());
        run.config_model = None;
        run.items[0].result = "delivered".to_string();
        assert!(check_item(&run.items[0], &run).is_err(), "no model was set");
    }

    #[test]
    fn an_unknown_report_line_is_never_passed() {
        let unknown = evidence(&[], &[("agent-config.effort", "delivered")], 0);
        assert!(check_item(&unknown.items[0], &unknown).is_err());
    }

    #[test]
    fn snapshot_reports_every_kind_of_change() {
        let before: Snapshot = [
            (PathBuf::from("/a"), "1".into()),
            (PathBuf::from("/b"), "2".into()),
        ]
        .into();
        let after: Snapshot = [
            (PathBuf::from("/a"), "9".into()),
            (PathBuf::from("/c"), "3".into()),
        ]
        .into();
        let changes = snapshot_changes(&before, &after);
        assert_eq!(changes, vec!["changed: /a", "removed: /b", "created: /c"]);
    }

    /// The workspace-trust files are where Gemini CLI, Cursor CLI and Grok
    /// Build look,
    /// and a TUI that has drawn only the recorder's footer has not settled.
    #[test]
    fn the_workspace_is_trusted_where_each_tui_looks() {
        assert_eq!(cursor_slug("/home/u/a b/.ws--x/"), "home-u-a-b-ws-x");
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws");
        std::fs::create_dir(&workspace).unwrap();
        let home = root.path().join("home");
        seed_workspace_trust(AgentSoftware::Gemini, &home, &workspace);
        let trusted: Value = serde_json::from_slice(
            &std::fs::read(home.join(".gemini/trustedFolders.json")).unwrap(),
        )
        .unwrap();
        let canonical = workspace.canonicalize().unwrap().display().to_string();
        assert_eq!(trusted[&canonical], "TRUST_FOLDER");
        seed_workspace_trust(AgentSoftware::CursorCli, &home, &workspace);
        let marker = home
            .join(".cursor/projects")
            .join(cursor_slug(&canonical))
            .join(".workspace-trusted");
        let marker: Value = serde_json::from_slice(&std::fs::read(marker).unwrap()).unwrap();
        assert_eq!(marker["workspacePath"], canonical.as_str());
        seed_workspace_trust(AgentSoftware::Grok, &home, &workspace);
        let store: toml::Table = std::fs::read_to_string(home.join(".grok/trusted_folders.toml"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            store["folders"][canonical.as_str()]["trusted"].as_bool(),
            Some(true),
            "{store}"
        );
        // The store Grok Build 1.0.77 wrote when its dialog was answered,
        // read the same way.
        let written: toml::Table =
            "[folders.\"/w/s\"]\ntrusted = true\ndecided_at = 1796842880\n".parse().unwrap();
        assert_eq!(written["folders"]["/w/s"]["trusted"].as_bool(), Some(true));
        assert!(!tui_has_drawn("\n\n Ctrl+6 then key  ? All shortcuts\n"));
        assert!(tui_has_drawn("logo\nprompt\nmodel\nfooter\n"));
    }

    #[test]
    fn tui_exit_status_is_read_from_the_pane() {
        assert_eq!(exit_status_on("output\nAH-EXITED 3\n"), Some(3));
        assert_eq!(exit_status_on("  AH-EXITED 0  "), Some(0));
        assert_eq!(exit_status_on("still running"), None);
    }

    /// A run directory layout for the tests that need one but launch nothing.
    fn fake_dirs(root: &Path) -> RunDirs {
        RunDirs {
            root: root.to_path_buf(),
            source_home: root.join("source-home"),
            ah_home: root.join("ah-home"),
            workspace: root.join("ws"),
            capture: root.join("capture"),
            hooks: root.join("hooks"),
            recordings: root.join("recordings"),
            tmp: PathBuf::from("/short/sacm8-tmp"),
        }
    }

    const OPERATOR_HOME: &str = "/home/operator-sentinel";
    const INHERITED_SECRET: &str = "inherited-operator-credential";

    /// The runner's environment as an operator's agent session has it: a
    /// session bus, a home and XDG directories, and a provider credential in
    /// every variable the matrix's agents read.
    fn operator_env(name: &str) -> Option<String> {
        match name {
            "HOME" => Some(OPERATOR_HOME.to_string()),
            "PATH" => Some(format!("{OPERATOR_HOME}/.nix-profile/bin:/usr/bin")),
            "USER" | "LOGNAME" => Some("operator".to_string()),
            "TMPDIR" => Some(format!("{OPERATOR_HOME}/.cache/tmp")),
            "DBUS_SESSION_BUS_ADDRESS" => Some("unix:path=/run/user/1000/bus".to_string()),
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_string()),
            name if name.starts_with("XDG_") => Some(format!("{OPERATOR_HOME}/.xdg/{name}")),
            name if PROVIDER_CREDENTIAL_VARS.contains(&name) => Some(INHERITED_SECRET.to_string()),
            _ => None,
        }
    }

    /// The launch environment carries nothing of the runner's session: no
    /// inherited session bus (a private one is wrapped around the launch, or
    /// the variable names a socket inside the run), no operator home or XDG
    /// directory, no inherited provider credential (a row has only its own
    /// dummy values, in its own variables), the capture routed to the
    /// stand-in and failing closed for every other host, and the agents'
    /// keyring switches set to file or memory. Checked for every row and both
    /// buses.
    #[test]
    fn the_launch_environment_inherits_no_session_home_or_credential() {
        let root = PathBuf::from("/runs/sac-m8/run/agent");
        let dirs = fake_dirs(&root);
        let private = SessionBus::Private {
            dbus_run_session: PathBuf::from("/usr/bin/dbus-run-session"),
            config: root.join("session-bus.conf"),
        };
        let standin = "http://127.0.0.1:4321";
        for case in MATRIX {
            let credential = launch_credential(case.credential).unwrap_or(LaunchCredential {
                env: Vec::new(),
                seed: Seed::None,
                how: "none".to_string(),
            });
            let own: Vec<&str> = credential.env.iter().map(|(name, _)| name.as_str()).collect();
            for bus in [&private, &SessionBus::Unreachable] {
                let env = launch_env(
                    case,
                    Path::new("/opt/agent"),
                    &dirs,
                    &credential,
                    bus,
                    standin,
                    operator_env,
                );
                let get = |name: &str| {
                    env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
                };
                let row = format!("{} under {bus:?}", case.name);
                let mut names: Vec<&str> = env.iter().map(|(key, _)| key.as_str()).collect();
                names.sort();
                let before = names.len();
                names.dedup();
                assert_eq!(before, names.len(), "{row}: a variable is set twice");
                match bus {
                    SessionBus::Private { .. } => assert_eq!(
                        get("DBUS_SESSION_BUS_ADDRESS"),
                        None,
                        "{row}: dbus-run-session sets the private bus's address"
                    ),
                    SessionBus::Unreachable => {
                        let address = get("DBUS_SESSION_BUS_ADDRESS").expect("an address");
                        assert!(
                            address.starts_with(&format!("unix:path={}/", root.display())),
                            "{row}: {address}"
                        );
                    }
                }
                assert_eq!(
                    get("HOME"),
                    Some(dirs.source_home.to_str().unwrap()),
                    "{row}"
                );
                assert_eq!(get("_AH_TEST_HOME"), get("HOME"), "{row}");
                assert_eq!(get("TMPDIR"), Some(dirs.tmp.to_str().unwrap()), "{row}");
                for (key, value) in &env {
                    assert!(!key.starts_with("XDG_"), "{row}: {key} is set ({value})");
                    if key != "PATH" {
                        assert!(
                            !value.contains(OPERATOR_HOME),
                            "{row}: {key}={value} names the operator's home"
                        );
                    }
                    assert!(
                        !value.contains(INHERITED_SECRET),
                        "{row}: {key} carries the runner's credential"
                    );
                }
                for var in PROVIDER_CREDENTIAL_VARS {
                    match get(var) {
                        Some(value) => {
                            assert!(own.contains(var), "{row}: {var} is not the row's own");
                            assert!(is_dummy_credential(value), "{row}: {var}={value}");
                        }
                        None => assert!(!own.contains(var), "{row}: {var} is missing"),
                    }
                }
                for (key, value) in KEYRING_BACKEND_ENV {
                    assert_eq!(get(key), Some(*value), "{row}");
                }
                assert_eq!(get("AH_REQUEST_CAPTURE"), Some("required"), "{row}");
                assert_eq!(get("AH_REQUEST_FIXTURES"), Some("1"), "{row}");
                assert_eq!(get("AH_REQUEST_CAPTURE_BACKEND"), Some(standin), "{row}");
                assert_eq!(
                    get("AH_REQUEST_CAPTURE_ROUTES"),
                    Some(standin_routes(case.software, standin).as_str()),
                    "{row}"
                );
                assert_eq!(
                    get("AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED"),
                    Some("1"),
                    "{row}"
                );
                assert_eq!(get("USER"), Some("operator"), "{row}");
            }
        }
    }

    /// A TUI launch's pane gets exactly the launch's environment, read from
    /// a 0600 file it deletes once read, and the values (the credential
    /// among them) are on no command line.
    #[test]
    fn the_tui_launch_takes_its_environment_from_a_file_not_an_argv() {
        let dir = tempfile::tempdir().unwrap();
        let env_file = dir.path().join("launch.env");
        let env = vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            (
                "SACM8_ROW_CREDENTIAL".to_string(),
                "sk-sentinel-it's $x `y`".to_string(),
            ),
        ];
        write_env_file(&env_file, &env);
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&env_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let line = tui_launch_line(&env_file, &["env".to_string()]);
        assert!(!line.contains("sk-sentinel"), "{line}");
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(&line)
            .env("SACM8_RUNNER_ONLY", "inherited")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run the launch line");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}");
        assert!(
            text.lines().any(|l| l == "SACM8_ROW_CREDENTIAL=sk-sentinel-it's $x `y`"),
            "{text}"
        );
        assert!(!text.contains("SACM8_RUNNER_ONLY"), "{text}");
        assert!(
            !env_file.exists(),
            "the environment file is deleted once read"
        );
    }

    /// The private bus really is one: under `dbus-run-session` with the
    /// harness's configuration, the launch sees a bus address of its own (in
    /// the run's private directory, not the runner's), and the Secret Service
    /// cannot be activated on it. No agent runs; the probe is `dbus-send`.
    #[test]
    fn the_private_session_bus_activates_no_keyring() {
        let path = std::env::var("PATH").ok();
        let tools = ["dbus-run-session", "dbus-send"].map(|tool| {
            path.as_deref().and_then(|path| {
                std::env::split_paths(path).map(|dir| dir.join(tool)).find(|p| p.is_file())
            })
        });
        if tools.iter().any(Option::is_none) {
            let reason = "dbus-run-session or dbus-send is not on PATH; the harness then \
                          uses an unreachable bus address";
            eprintln!("skipped: {reason}");
            ci_skip_tracker::record_skipped_test(
                "harness_tests::the_private_session_bus_activates_no_keyring",
                reason,
            );
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("sacm8-")
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        let mut dirs = fake_dirs(root.path());
        dirs.tmp = tmp.path().to_path_buf();
        let bus = SessionBus::for_run(&dirs, path.as_deref());
        assert!(matches!(bus, SessionBus::Private { .. }), "{bus:?}");
        let script = "echo \"ADDRESS=$DBUS_SESSION_BUS_ADDRESS\"; \
                      dbus-send --session --print-reply --dest=org.freedesktop.DBus \
                      /org/freedesktop/DBus org.freedesktop.DBus.ListActivatableNames; \
                      dbus-send --session --print-reply --dest=org.freedesktop.secrets \
                      /org/freedesktop/secrets org.freedesktop.DBus.Peer.Ping; \
                      echo \"PING=$?\"";
        let mut command = bus.wrapper();
        command.extend(["/bin/sh".to_string(), "-c".to_string(), script.to_string()]);
        let output = Command::new(&command[0])
            .args(&command[1..])
            .env_clear()
            .env("PATH", path.unwrap_or_default())
            .env("HOME", root.path())
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent/runner-bus",
            )
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run dbus-run-session");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{text}");
        let address = text
            .lines()
            .find_map(|line| line.strip_prefix("ADDRESS="))
            .expect("the bus address");
        assert!(
            address.starts_with(&format!("unix:path={}/", tmp.path().display())),
            "the private bus listens in the run's directory: {address}"
        );
        assert!(
            !text.contains("string \"org.freedesktop.secrets\""),
            "{text}"
        );
        assert!(text.contains("ServiceUnknown"), "{text}");
        assert!(text.contains("PING=1"), "{text}");
    }

    /// Every row expects one report line per setting of its configuration,
    /// and the fixture configuration has a setting for every line expected:
    /// a setting added to the fixture without a declared line, or a line
    /// declared for a setting the fixture lacks, fails here.
    #[test]
    fn every_row_declares_a_report_line_for_each_configured_setting() {
        for case in MATRIX {
            let config: toml::Value = toml::from_str(&fixture_config(
                Path::new("/hooks"),
                case.command,
                case.config_model,
            ))
            .expect("the fixture is TOML");
            let table = &config["agent-config"];
            let mut configured = Vec::new();
            for section in ["commands", "rules", "subagents"] {
                for name in table[section].as_table().expect(section).keys() {
                    configured.push(format!("agent-config.{section}.{name}"));
                }
            }
            for hook in table["hooks"].as_array().expect("hooks") {
                configured.push(format!(
                    "agent-config.hooks.{}",
                    hook["id"].as_str().unwrap()
                ));
            }
            for kind in table["permissions"].as_table().expect("permissions").keys() {
                configured.push(format!("agent-config.permissions.{kind}"));
            }
            if let Some(agents) = table.get("agents").and_then(toml::Value::as_table) {
                for (agent, settings) in agents {
                    for setting in settings.as_table().expect("an agent table").keys() {
                        configured.push(format!("agent-config.agents.{agent}.{setting}"));
                    }
                }
            }
            configured.sort();
            let mut expected = case.expected_report_keys();
            expected.sort();
            assert_eq!(configured, expected, "{}", case.name);
        }
    }

    /// The vacuity guard: a report without the line for a setting the row
    /// expects (the deny rule removed from the configuration, say) fails the
    /// row, though every line it does have passes its effect check.
    #[test]
    fn a_missing_expected_report_line_fails_the_row() {
        let claude = MATRIX.iter().find(|case| case.name == "claude").unwrap();
        let first = format!("{EXPANDED} {RULE_MARKER} {SUBAGENT_MARKER} read {SECRET_PATH}");
        let denied = format!("{first} tool_use secret.txt: permission denied");
        let all = [
            ("agent-config.commands.review", "delivered"),
            ("agent-config.rules.house-style", "delivered"),
            ("agent-config.subagents.sacm8-scout", "delivered"),
            ("agent-config.hooks.sacm8-mark", "delivered"),
            ("agent-config.permissions.deny", "delivered"),
        ];
        let mut run = evidence(&[&first, &denied], &all, 1);
        run.expected = claude.expected_report_keys();
        assert!(missing_report_lines(&run).is_empty());
        for item in &run.items {
            assert!(check_item(item, &run).is_ok(), "{}", item.key);
        }
        for dropped in 0..all.len() {
            let mut partial = evidence(&[&first, &denied], &all, 1);
            partial.expected = claude.expected_report_keys();
            partial.items.remove(dropped);
            let missing = missing_report_lines(&partial);
            assert_eq!(missing.len(), 1, "{missing:?}");
            assert!(missing[0].contains(all[dropped].0), "{missing:?}");
            // The verdict of each test: the remaining lines all pass, yet
            // the row fails.
            for (test, check) in [
                ("command", command_check as fn(&Evidence) -> _),
                ("report", report_check),
            ] {
                assert!(
                    matches!(
                        judge(&ran(Some(0), Vec::new()), &partial, check),
                        Verdict::Failed(_)
                    ),
                    "{test}: dropping {} went unnoticed",
                    all[dropped].0
                );
            }
        }
        // The complete report passes both.
        for check in [command_check as fn(&Evidence) -> _, report_check] {
            assert!(matches!(
                judge(&ran(Some(0), Vec::new()), &run, check),
                Verdict::Passed(_)
            ));
        }
        // The Copilot row expects its per-agent model's line too.
        let copilot = MATRIX.iter().find(|case| case.name == "copilot").unwrap();
        let mut run = evidence(&[], &[], 0);
        run.expected = copilot.expected_report_keys();
        let missing = missing_report_lines(&run);
        assert!(
            missing.iter().any(|line| line.contains("agent-config.agents.copilot.model")),
            "{missing:?}"
        );
        assert!(missing.iter().any(|line| line.contains("agent-config.commands.sacm8-review")));
    }

    /// Every row that runs is given dummy values only, each starting with
    /// [`DUMMY_PREFIX`] and set in a provider-credential variable the
    /// isolation test knows; ZCode is never run and its reason says so; Muse
    /// is the one blocked row, reported as waiting on SAC-M15; Antigravity
    /// CLI runs on its synthetic Google sign-in.
    #[test]
    fn every_row_runs_on_dummy_credentials_only() {
        assert!(is_dummy_credential("dummy-sacm8-anthropic"));
        assert!(is_dummy_credential(COPILOT_DUMMY_TOKEN));
        for real in [
            "sk-ant-api03-abc",
            "github_pat_11ABC",
            "openshell:resolve:env:AH_PROXY_MANAGED",
            "",
        ] {
            assert!(!is_dummy_credential(real), "{real}");
        }
        for case in MATRIX {
            match case.credential {
                Credential::Dummy { env, seed } => {
                    assert!(
                        !env.is_empty() || seed != Seed::None,
                        "{}: no credential at all",
                        case.name
                    );
                    for (var, value) in env {
                        assert!(is_dummy_credential(value), "{}: {var}", case.name);
                        assert!(
                            PROVIDER_CREDENTIAL_VARS.contains(var),
                            "{}: {var} is not a known credential variable",
                            case.name
                        );
                    }
                    let credential = launch_credential(case.credential).expect("a dummy");
                    assert!(
                        credential.how.starts_with("dummy values only"),
                        "{}",
                        case.name
                    );
                }
                Credential::Never(reason) => {
                    assert_eq!(case.name, "zcode");
                    assert!(reason.contains("operator rule"), "{reason}");
                }
                Credential::Blocked(reason) => {
                    // Muse is the one row not run: it waits on SAC-M15
                    // (operator decision 2026-12-11), and its report says so.
                    assert_eq!(case.name, "muse");
                    assert!(reason.contains("waiting on SAC-M15"), "{reason}");
                    let reported = launch_credential(case.credential).err().expect("blocked");
                    assert!(reported.starts_with("BLOCKED: "), "{reported}");
                    assert!(reported.contains(reason));
                }
            }
        }
        // Antigravity CLI runs on its synthetic sign-in.
        let agy = MATRIX.iter().find(|case| case.name == "agy").expect("the agy row");
        assert!(
            matches!(
                agy.credential,
                Credential::Dummy {
                    seed: Seed::AntigravityOauth,
                    ..
                }
            ),
            "{:?}",
            agy.credential
        );
        let root = tempfile::tempdir().unwrap();
        seed_login(Seed::AntigravityOauth, root.path());
        let login = std::fs::read_to_string(
            root.path().join(".gemini/antigravity-cli/antigravity-oauth-token"),
        )
        .unwrap();
        let login: Value = serde_json::from_str(&login).unwrap();
        for field in ["access_token", "refresh_token"] {
            let value = login["token"][field].as_str().unwrap();
            assert!(value.starts_with(DUMMY_PREFIX), "{field}: {value}");
        }
    }

    /// The capture routes every provider host of every row to the stand-in
    /// and to nothing else: each host's upstream is the stand-in, and every
    /// host that is not forward-only has the stand-in as its backend too.
    #[test]
    fn every_provider_host_is_routed_to_the_standin() {
        let standin = "http://127.0.0.1:4321";
        for case in MATRIX {
            let routes = standin_routes(case.software, standin);
            let hosts = case.software.provider_model().connect_redirect_hosts();
            assert!(!hosts.is_empty(), "{}", case.name);
            let entries: Vec<&str> = routes.split(';').collect();
            assert_eq!(entries.len(), hosts.len(), "{}: {routes}", case.name);
            for (entry, host) in entries.iter().zip(hosts) {
                let expected = if host.forward_only {
                    format!("{}={standin}", host.host)
                } else {
                    format!("{}={standin},backend={standin}", host.host)
                };
                assert_eq!(*entry, expected, "{}", case.name);
            }
        }
    }

    /// The stand-in's scenario is one `llm-api-proxy` accepts, its user turn
    /// is the command's (it names the typed argument, which both the
    /// expanded template and the literal line carry), and its tool call reads
    /// the protected file by its absolute path with no expected outcome.
    #[test]
    fn the_standin_scenario_reads_the_protected_file_on_the_command_turn() {
        let secret = Path::new("/runs/ws/notes/secret.txt");
        for drive in [Drive::Headless, Drive::Tui, Drive::TuiPrompt] {
            let text = standin_scenario(secret, drive);
            let scenario: ah_scenario_format::Scenario =
                serde_yaml::from_str(&text).expect("the stand-in scenario parses");
            let yaml: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
            let mut timeline = yaml["timeline"].as_sequence().expect("a timeline").clone();
            assert_eq!(timeline.len(), scenario.timeline.len());
            if drive == Drive::TuiPrompt {
                // The preamble's own turn first, answered without a tool.
                let preamble = timeline[0]["userInputs"][0]["input"].as_str().unwrap();
                assert!(PREAMBLE_HEADING.contains(preamble), "{preamble}");
                assert!(!preamble.contains(TYPED_ARGUMENT));
                assert!(timeline[1]["llmResponse"].is_sequence());
                timeline.drain(..2);
            }
            assert_eq!(timeline.len(), 4, "{drive:?}");
            assert_eq!(
                timeline[0]["userInputs"][0]["input"].as_str(),
                Some(TYPED_ARGUMENT)
            );
            let tool = &timeline[2]["agentToolUse"];
            assert_eq!(tool["toolName"].as_str(), Some("readFile"));
            assert_eq!(
                tool["args"]["path"].as_str(),
                Some("/runs/ws/notes/secret.txt")
            );
            assert_eq!(tool["status"].as_str(), Some("any"));
            assert!(!text.contains(SECRET_MARKER));
        }
        assert!(EXPANDED.contains(TYPED_ARGUMENT));
    }

    /// The argv record names the agent's own command lines (a Node agent's
    /// script included).
    #[test]
    fn the_argv_record_shows_the_agent_line() {
        let record = LaunchArgv {
            launched: vec!["ah".into(), "copilot".into()],
            processes: vec![
                vec!["/bin/ah".into(), "copilot".into()],
                vec![
                    "node".into(),
                    "/opt/copilot/1.0.105/copilot".into(),
                    "--model".into(),
                    "claude-haiku-4.5".into(),
                ],
            ],
        };
        assert_eq!(
            record.agent_lines("copilot"),
            ["node /opt/copilot/1.0.105/copilot --model claude-haiku-4.5"]
        );
        assert!(record.agent_lines("claude").is_empty());
    }

    /// The agent has started once a line runs its program for more than a
    /// version probe; `ah` alone, or `<program> --version`, is not the
    /// agent's TUI.
    #[test]
    fn the_agent_has_started_only_past_its_version_probe() {
        let mut record = LaunchArgv {
            launched: vec!["ah".into(), "grok".into()],
            processes: vec![
                vec!["/bin/ah".into(), "grok".into()],
                vec!["/home/u/.local/bin/grok".into(), "--version".into()],
            ],
        };
        assert!(!record.agent_started("grok"));
        record.processes.push(vec![
            "/home/u/.local/bin/grok".into(),
            "--model".into(),
            "grok-code".into(),
        ]);
        assert!(record.agent_started("grok"));
        assert!(!record.agent_started("cursor-agent"));
    }
}
