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

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_process_output::ReliableOutput;
use serde_json::Value;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;

#[path = "common/installed_agent.rs"]
mod installed_agent;

/// The rows, the hermetic launch and the capture records (shared with
/// SAC-M16's `AGENTS.md` measurement).
#[path = "common/agent_config_matrix.rs"]
mod agent_config_matrix;
use agent_config_matrix::*;

const SUITE: &str = "agent-config-sac-m8";
/// A comma-separated list of matrix names to drive through the TUI even when
/// their headless prompt expands commands, to exercise the typed path.
const FORCE_TUI_ENV: &str = "AH_SAC_M8_TUI_AGENTS";
/// A comma-separated list of matrix names to run; the others are reported
/// skipped as not selected. Unset: the whole matrix.
const SELECT_ENV: &str = "AH_SAC_M8_AGENTS";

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

/// The report lines every row expects from the settings [`fixture_config`]
/// gives all of them; the command's line and a per-agent model's line depend
/// on the row and are added by [`M8Case::expected_report_keys`].
const FIXTURE_REPORT_KEYS: &[&str] = &[
    "agent-config.rules.house-style",
    "agent-config.subagents.sacm8-scout",
    "agent-config.hooks.sacm8-mark",
    "agent-config.permissions.deny",
];

/// What SAC-M8's fixture gives each row of the shared matrix.
trait M8Case {
    /// What is typed (or given as the prompt): `/<command> src/lib.rs`.
    fn typed(&self) -> String;
    /// The launch-report lines this row's run must have.
    fn expected_report_keys(&self) -> Vec<String>;
}

impl M8Case for Case {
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

/// SAC-M8's run of a row ([`RunFixture`]): the fixture configuration, the
/// workspace with the file under review, the protected file and an
/// `AGENTS.md`, the command line as the prompt, and the scenario whose
/// command turn reads the protected file.
struct M8Fixture {
    /// The record key's suffix after the matrix name (`-launch-prompt`).
    key_suffix: &'static str,
    /// The drive, when the run does not take the row's own
    /// ([`drive_for`]).
    drive: Option<Drive>,
}

impl RunFixture for M8Fixture {
    fn suite_dir(&self) -> &'static str {
        "sac-m8"
    }

    fn select_env(&self) -> &'static str {
        SELECT_ENV
    }

    fn key(&self, case: &Case) -> String {
        format!("{}{}", case.name, self.key_suffix)
    }

    fn drive(&self, case: &Case) -> Drive {
        self.drive.unwrap_or_else(|| drive_for(case))
    }

    fn prompt(&self, case: &Case) -> String {
        case.typed()
    }

    fn config(&self, case: &Case, dirs: &RunDirs) -> String {
        fixture_config(&dirs.hooks, case.command, case.config_model)
    }

    fn create_workspace(&self, _case: &Case, dirs: &RunDirs) {
        create_workspace(&dirs.workspace);
    }

    fn scenario(&self, case: &Case, dirs: &RunDirs) -> String {
        standin_scenario(&dirs.workspace.join(SECRET_PATH), self.drive(case))
    }
}

/// The run of `case`: launched by the first test that reaches it in this
/// nextest run, read back by the other.
fn agent_run(case: &Case, log: &mut FailureLog) -> Outcome {
    recorded_run(
        case,
        &M8Fixture {
            key_suffix: "",
            drive: None,
        },
        log,
    )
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
            &M8Fixture {
                key_suffix: "-launch-prompt",
                drive: Some(Drive::TuiPrompt),
            },
            log,
        ),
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

fn drive_for(case: &Case) -> Drive {
    let forced = non_empty_env(FORCE_TUI_ENV)
        .map(|list| list.split(',').any(|name| name.trim() == case.name))
        .unwrap_or(false);
    if forced { Drive::Tui } else { case.drive }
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
        let items = load_report(root)?.ok_or_else(|| {
            format!(
                "the launch recorded no agent-config-report.json under {}",
                root.join("recordings").display()
            )
        })?;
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
    use std::process::Stdio;

    use ah_domain_types::AgentSoftware;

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
