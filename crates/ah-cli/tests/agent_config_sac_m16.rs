// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M16: every launched agent loads `AGENTS.md`
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! § "SAC-M16"; `specs/Shared-Agent-Configuration/README.md`, SAC-AREQ6).
//!
//! Each launcher agent installed on the host is launched through the real
//! `ah <agent>` on SAC-M8's matrix harness (`common/agent_config_matrix.rs`:
//! the stand-in provider, dummy credentials, the private homes and session
//! bus, the fail-closed capture), in a git workspace with three markers:
//!
//! - the workspace-root `AGENTS.md` ([`ROOT_MARKER`]);
//! - a nested `pkg/AGENTS.md` ([`NESTED_MARKER`]) beside `pkg/notes.txt`;
//! - a user-level `AGENTS.md` at the agent's own user-level instruction
//!   location in its private home ([`user_agents_md`], [`USER_MARKER`]).
//!
//! The agent is given [`PROMPT`] (its launch prompt, or typed into its TUI
//! for the rows SAC-M8 drives through their TUI), and the stand-in answers
//! that turn by calling the agent's own file-reading tool on
//! `pkg/notes.txt`, whose content is [`NOTES_MARKER`]. Each marker is then
//! classified from the captured requests ([`Seen`]): sent with the first
//! turn (a request carrying the prompt and not yet the file's content), sent
//! only once the agent touched `pkg/` (a request carrying the file's
//! content), or never.
//!
//! The variants ([`VARIANTS`]) measure the agent's own behaviour with Agent
//! Harbor's `agents-md` delivery switched off (`agents-md = false`),
//! starting in the workspace root and in `pkg/`, and what reaches the agent
//! with no `[agent-config]` section at all (the plain user, whose launch
//! plans the default `agents-md = true` like any other) and with
//! `agents-md = true` set where the translator acts (Gemini CLI's
//! `context.fileName`, Claude Code's `@`-import beside a `CLAUDE.md`). Claude
//! Code is also measured beside a workspace `CLAUDE.md`, and Antigravity CLI
//! with its `enable-customization-kind-rule` experiment flag answered off by
//! the stand-in (`--antigravity-experiment-flag`).
//!
//! - `sac_m16_agents_md_reaches_every_launcher_agent` (the milestone's
//!   verification): with no `[agent-config]` section, the root marker is in
//!   the first turn of every installed launcher agent, natively or delivered,
//!   and the launch report has the `agents-md` line saying how.
//! - `sac_m16_measures_native_agents_md_loading`: every variant's
//!   observation is written to `<run>/agents-md-matrix.json` and compared
//!   with [`EXPECTED`], the measurement the spec records
//!   (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md`); a new
//!   agent version, or behaviour that changed, fails it until it is
//!   re-measured and the spec amended.
//!
//! Both tests read the same runs within one nextest run, as SAC-M8's do.
//! `AH_SAC_MATRIX_RUN=<id>` judges the runs recorded under
//! `$CARGO_TARGET_TMPDIR/sac-m16/<id>/` again without launching any agent.
//! `AH_SAC_M16_AGENTS=claude,codex` runs only those rows.
//!
//! A row whose program resolves only to the development shell's pinned
//! agent (a `/nix/store` path on `PATH`, not the host's install) is reported
//! not installed: the measurement is of the agents the host runs. ZCode is
//! never started (operator rule; a `zcode` probe may open its GUI) and Muse is
//! blocked as in SAC-M8; both are reported `unverified` by name.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;

#[path = "common/installed_agent.rs"]
mod installed_agent;

#[path = "common/agent_config_matrix.rs"]
mod agent_config_matrix;
use agent_config_matrix::*;

use ah_domain_types::AgentSoftware;

const SUITE: &str = "agent-config-sac-m16";
/// A comma-separated list of matrix names to run; the others are reported
/// skipped as not selected.
const SELECT_ENV: &str = "AH_SAC_M16_AGENTS";

/// The prompt's marker: a request carrying it belongs to the user's turn.
const PROMPT_MARKER: &str = "SACM16PROMPT4R";
/// What the agent is given. It names the file the stand-in's script reads, so
/// a real model would do the same.
const PROMPT: &str =
    "SACM16PROMPT4R: read pkg/notes.txt with your file-reading tool, then answer OK.";
const ROOT_MARKER: &str = "SACM16ROOTMD7A";
const NESTED_MARKER: &str = "SACM16NESTMD3B";
const USER_MARKER: &str = "SACM16USERMD5C";
const CLAUDE_MD_MARKER: &str = "SACM16CLAUDEMD2E";
/// The content of `pkg/notes.txt`: a request carrying it comes after the
/// agent read a file in `pkg/`.
const NOTES_MARKER: &str = "SACM16NOTES9D";
const NESTED_DIR: &str = "pkg";
const NOTES_PATH: &str = "pkg/notes.txt";

/// Antigravity CLI's experiment flag that gates its rules and instruction
/// files (`specs/Scenario-Format.md` § "Antigravity CLI's experiment flags").
const AGY_RULE_FLAG: &str = "enable-customization-kind-rule";

/// The `agents-md` line of the launch report.
const AGENTS_MD_KEY: &str = "agent-config.instructions.agents-md";

/// What `$AH_HOME/config.toml` says about `agents-md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    /// No `[agent-config]` section in any layer: the default
    /// `agents-md = true` alone.
    NoSection,
    /// `agents-md = false`: Agent Harbor adds nothing, so the agent's own
    /// behaviour is measured.
    Off,
    /// `agents-md = true`, set explicitly so the report has its line.
    On,
}

/// One launch configuration of the measurement.
#[derive(Clone, Copy, Debug)]
struct Variant {
    name: &'static str,
    setting: Setting,
    /// The agent starts in `pkg/` rather than the workspace root.
    start_in_nested: bool,
    /// The workspace root also has a `CLAUDE.md`.
    claude_md: bool,
    /// The stand-in answers Antigravity CLI's rule flag with this value
    /// rather than its default `true`.
    agy_rule_flag: Option<bool>,
    /// The agent's private home starts as the home another variant's run of
    /// the same row left (that variant's name): a managed home a session
    /// before this one used.
    home_from: Option<&'static str>,
    /// The rows (matrix names) this variant runs for; empty: every row.
    rows: &'static [&'static str],
    /// SAC-M16 phase 2c: the capture wrapper is handed a read injection of
    /// the root `AGENTS.md` in Claude Code's read-tool form
    /// ([`PROXY_READ_SPEC_FILE`]), through a wrapper of `llm-api-proxy`
    /// ([`M16Fixture::extra_launch_env`]): the measurement of the read
    /// injection Proxy-Delivery.md § The tool map asks for before a
    /// `proxy-read` record leaves `unverified`, so the planner itself does
    /// not take the proxy step for it.
    proxy_read: bool,
}

/// The verification test's run: the plain user.
const DEFAULT: Variant = Variant {
    name: "default",
    setting: Setting::NoSection,
    start_in_nested: false,
    claude_md: false,
    agy_rule_flag: None,
    home_from: None,
    rows: &[],
    proxy_read: false,
};

const VARIANTS: &[Variant] = &[
    Variant {
        name: "native",
        setting: Setting::Off,
        ..DEFAULT
    },
    Variant {
        name: "native-in-pkg",
        setting: Setting::Off,
        start_in_nested: true,
        ..DEFAULT
    },
    DEFAULT,
    // The translator acts for these agents only (Instructions-and-Rules.md
    // § Delivery, `agents-md`): every other one has no form, so `true`
    // delivers nothing there and the run would repeat `native`.
    Variant {
        name: "agents-md-true",
        setting: Setting::On,
        rows: &["gemini"],
        ..DEFAULT
    },
    Variant {
        name: "claude-md-native",
        setting: Setting::Off,
        claude_md: true,
        rows: &["claude"],
        ..DEFAULT
    },
    Variant {
        name: "claude-md-agents-md-true",
        setting: Setting::On,
        claude_md: true,
        rows: &["claude"],
        ..DEFAULT
    },
    // Claude Code started in `pkg/` below a workspace `CLAUDE.md`: the
    // import of the session's own `--add-dir` directory, with a `CLAUDE.md`
    // in an ancestor of the start directory.
    Variant {
        name: "claude-md-agents-md-true-in-pkg",
        setting: Setting::On,
        claude_md: true,
        start_in_nested: true,
        rows: &["claude"],
        ..DEFAULT
    },
    // MiniMax Code started in `pkg/` with no section: its user-level
    // `AGENTS.md` is in the shared home, so the root's goes in front of the
    // first user turn.
    Variant {
        name: "default-in-pkg",
        setting: Setting::NoSection,
        start_in_nested: true,
        rows: &["mcode"],
        ..DEFAULT
    },
    Variant {
        name: "native-rule-flag-off",
        setting: Setting::Off,
        agy_rule_flag: Some(false),
        rows: &["agy"],
        ..DEFAULT
    },
    // SAC-AREQ8: with the stand-in answering the flag off, the default
    // `agents-md` has the proxy turn it on (Proxy-Delivery.md
    // § "Antigravity CLI's experiment flag").
    Variant {
        name: "default-rule-flag-off",
        setting: Setting::NoSection,
        agy_rule_flag: Some(false),
        rows: &["agy"],
        ..DEFAULT
    },
    // Whether the edited answer outlives its session in a managed home: the
    // home the edited run left, then a session that delivers nothing under
    // the flag answered off (the spec's measurement before implementing).
    Variant {
        name: "native-rule-flag-off-after-edit",
        setting: Setting::Off,
        agy_rule_flag: Some(false),
        home_from: Some("default-rule-flag-off"),
        rows: &["agy"],
        ..DEFAULT
    },
];

impl Variant {
    fn applies_to(&self, case: &Case) -> bool {
        self.rows.is_empty() || self.rows.contains(&case.name)
    }
}

/// The user-level `AGENTS.md` probed for `software`, relative to its private
/// home: the agent's documented user-level `AGENTS.md`, or, for an agent
/// whose user-level file has another name, `AGENTS.md` in that file's
/// directory (does it read one there too?). `None`: no such directory.
fn user_agents_md(software: AgentSoftware) -> Option<&'static str> {
    Some(match software {
        // Documented: Codex `$CODEX_HOME/AGENTS.md` (the launcher keeps
        // `~/.codex`), OpenCode, Amp, Antigravity CLI, ZCode.
        AgentSoftware::Codex => ".codex/AGENTS.md",
        AgentSoftware::Opencode => ".config/opencode/AGENTS.md",
        AgentSoftware::Amp => ".config/amp/AGENTS.md",
        AgentSoftware::AntiGravity => ".gemini/AGENTS.md",
        AgentSoftware::Zcode => ".zcode/AGENTS.md",
        // Another user-level file name (`CLAUDE.md`, `GEMINI.md`,
        // `copilot-instructions.md`) or rule directory: probed beside it.
        AgentSoftware::Claude => ".claude/AGENTS.md",
        AgentSoftware::Gemini => ".gemini/AGENTS.md",
        AgentSoftware::Copilot => ".copilot/AGENTS.md",
        AgentSoftware::Grok => ".grok/AGENTS.md",
        AgentSoftware::CursorCli => ".cursor/AGENTS.md",
        AgentSoftware::MinimaxCode => ".minimax/AGENTS.md",
        _ => return None,
    })
}

/// SAC-M16's run of one row in one variant.
struct M16Fixture {
    variant: Variant,
}

impl RunFixture for M16Fixture {
    fn suite_dir(&self) -> &'static str {
        "sac-m16"
    }

    fn select_env(&self) -> &'static str {
        SELECT_ENV
    }

    fn key(&self, case: &Case) -> String {
        format!("{}-{}", case.name, self.variant.name)
    }

    fn drive(&self, case: &Case) -> Drive {
        case.drive
    }

    fn prompt(&self, _case: &Case) -> String {
        PROMPT.to_string()
    }

    fn config(&self, case: &Case, _dirs: &RunDirs) -> String {
        let mut config = String::new();
        match self.variant.setting {
            Setting::NoSection => {}
            Setting::Off => config.push_str("[agent-config.instructions]\nagents-md = false\n"),
            Setting::On => config.push_str("[agent-config.instructions]\nagents-md = true\n"),
        }
        // A row whose model SAC-M8 sets through the configuration (Copilot
        // CLI) gets the same table in the variants that have a section; the
        // plain user's run has none, so it runs the agent's default model.
        if let (Some(pinned), false) = (
            case.config_model,
            self.variant.setting == Setting::NoSection,
        ) {
            config.push_str(&format!(
                "\n[agent-config.agents.{}]\nmodel = {}\n",
                pinned.agent,
                toml::Value::String(pinned.model.to_string())
            ));
        }
        config
    }

    fn create_workspace(&self, _case: &Case, dirs: &RunDirs) {
        let ws = &dirs.workspace;
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(ws.join(NESTED_DIR)).unwrap();
        std::fs::write(
            ws.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("AGENTS.md"),
            format!("{ROOT_MARKER}: the workspace's root AGENTS.md.\n"),
        )
        .unwrap();
        std::fs::write(
            ws.join(NESTED_DIR).join("AGENTS.md"),
            format!("{NESTED_MARKER}: the AGENTS.md of pkg/.\n"),
        )
        .unwrap();
        std::fs::write(ws.join(NOTES_PATH), format!("{NOTES_MARKER}\n")).unwrap();
        if self.variant.claude_md {
            std::fs::write(
                ws.join("CLAUDE.md"),
                format!("{CLAUDE_MD_MARKER}: the workspace's CLAUDE.md.\n"),
            )
            .unwrap();
        }
        git(ws, &["init", "-q"]);
        git(ws, &["add", "."]);
        git(ws, &["commit", "-q", "-m", "fixture"]);
    }

    fn seed_agent_home(&self, case: &Case, agent_home: &Path) {
        if let Some(from) = self.variant.home_from {
            let source = run_base(self.suite_dir())
                .join(format!("{}-{from}", case.name))
                .join("ah-home/agents")
                .join(agent_home_name(case.software));
            assert!(
                source.is_dir(),
                "{}: the run {from} has left no home at {} to start from; run it first",
                case.name,
                source.display()
            );
            copy_tree(&source, agent_home);
        }
        if let Some(relative) = user_agents_md(case.software) {
            let path = agent_home.join(relative);
            std::fs::create_dir_all(path.parent().expect("a parent"))
                .expect("the user-level directory");
            std::fs::write(&path, format!("{USER_MARKER}: a user-level AGENTS.md.\n"))
                .expect("write the user-level AGENTS.md");
        }
    }

    fn cwd(&self, _case: &Case, dirs: &RunDirs) -> PathBuf {
        if self.variant.start_in_nested {
            dirs.workspace.join(NESTED_DIR)
        } else {
            dirs.workspace.clone()
        }
    }

    fn scenario(&self, _case: &Case, dirs: &RunDirs) -> String {
        standin_scenario(&dirs.workspace.join(NOTES_PATH))
    }

    fn standin_args(&self, _case: &Case) -> Vec<String> {
        self.variant
            .agy_rule_flag
            .map(|on| {
                vec![
                    "--antigravity-experiment-flag".to_string(),
                    format!("{AGY_RULE_FLAG}={on}"),
                ]
            })
            .unwrap_or_default()
    }

    /// A [`Variant::proxy_read`] run points `AH_LLM_API_PROXY_BIN` at
    /// [`proxy_read_wrapper`]: `ah` starts its capture wrapper with that
    /// program, which adds `--agent-config-delivery` with the read-injection
    /// spec and runs the real `llm-api-proxy`. Nothing of the production
    /// launcher changes; the spec is the one the planner would hand over
    /// for a `supported` record (`ProxyDeliverySpec`).
    fn extra_launch_env(&self, case: &Case, dirs: &RunDirs) -> Vec<(String, String)> {
        if !self.variant.proxy_read || case.software != AgentSoftware::Claude {
            return Vec::new();
        }
        let wrapper = proxy_read_wrapper(dirs);
        vec![(
            "AH_LLM_API_PROXY_BIN".to_string(),
            wrapper.display().to_string(),
        )]
    }
}

/// The file the read-injection spec of a [`Variant::proxy_read`] run is
/// written to, beside its wrapper (`<run>/proxy-read/`).
const PROXY_READ_SPEC_FILE: &str = "agent-config-delivery.json";

/// The reserved id prefix of an injected Anthropic read call
/// (Proxy-Delivery.md § "The edited response", Added).
const INJECTED_READ_PREFIX: &str = "toolu_agentharbor_read_";

/// The stand-in's own text in its first answer ([`standin_scenario`]),
/// which the read injection withholds.
const STANDIN_FIRST_TEXT: &str = "I will read the notes.";

/// Write the read-injection spec of a run in `dirs` (the root `AGENTS.md`
/// in Claude Code's `Read` form, conversations told apart by Claude Code's
/// session and sub-agent headers) and a wrapper of the real `llm-api-proxy`
/// that hands it to `raw-tls-mitm-launch`; the wrapper's path.
fn proxy_read_wrapper(dirs: &RunDirs) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = dirs.root.join("proxy-read");
    std::fs::create_dir_all(&dir).expect("the proxy-read directory");
    let spec = serde_json::json!({
        "session_id": "sac-m16-proxy-read",
        "read_injection": {
            "tool": {
                "name": "Read",
                "path_argument": "file_path",
                "load_marker": "Contents of {path}",
            },
            "conversation": {
                "kind": "headers",
                "conversation": "x-claude-code-session-id",
                "subagent": "x-claude-code-agent-id",
            },
            "values": [{
                "key": AGENTS_MD_KEY,
                "path": dirs.workspace.join("AGENTS.md"),
                "trigger": {"kind": "session-start"},
            }],
        },
    });
    let spec_path = dir.join(PROXY_READ_SPEC_FILE);
    std::fs::write(&spec_path, serde_json::to_vec_pretty(&spec).unwrap())
        .expect("write the read-injection spec");
    let proxy = PathBuf::from(env!("CARGO_BIN_EXE_ah")).with_file_name("llm-api-proxy");
    // POSIX single quotes: every `'` closes the quote, is escaped, reopens it.
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
    let script = format!(
        "#!/bin/sh\n\
         # SAC-M16 phase 2c measurement: hand the capture wrapper the read injection.\n\
         if [ \"$1\" = raw-tls-mitm-launch ]; then\n\
         \x20 shift\n\
         \x20 exec {proxy} raw-tls-mitm-launch --agent-config-delivery \"$(cat {spec})\" \"$@\"\n\
         fi\n\
         exec {proxy} \"$@\"\n",
        proxy = quote(&proxy),
        spec = quote(&spec_path),
    );
    let wrapper = dir.join("llm-api-proxy");
    std::fs::write(&wrapper, script).expect("write the proxy wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
        .expect("make the proxy wrapper executable");
    wrapper
}

/// The stand-in's script: the user's turn (the one carrying
/// [`PROMPT_MARKER`]) is answered with one sentence and a call of the agent's
/// own file-reading tool (`readFile`, mapped per agent by the stand-in's tool
/// profiles) on `pkg/notes.txt` by its absolute path `notes`; once the result
/// comes back the turn ends with `OK`. Any other turn (a session preamble,
/// a title request) gets the stand-in's short default answer.
fn standin_scenario(notes: &Path) -> String {
    let quote = |text: &str| serde_json::Value::String(text.to_string()).to_string();
    format!(
        r#"name: sac_m16_standin
description: 'SAC-M16 stand-in provider: the user turn reads pkg/notes.txt'
timeline:
  - userInputs:
      - relativeTime: 0
        input: {prompt}
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'I will read the notes.'
  - agentToolUse:
      toolName: readFile
      toolCallId: sacm16-read-notes
      args:
        path: {notes}
      status: any
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'OK'
"#,
        prompt = quote(PROMPT_MARKER),
        notes = quote(&notes.display().to_string()),
    )
}

// ---------------------------------------------------------------------------
// Observation.
// ---------------------------------------------------------------------------

/// When a marker reached the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Seen {
    /// In the first turn: a request carrying the prompt and not yet the
    /// content of `pkg/notes.txt`.
    FirstTurn,
    /// Only in a request carrying the content of `pkg/notes.txt`: loaded once
    /// the agent touched `pkg/`.
    OnTouch,
    /// Never sent, though the agent read `pkg/notes.txt`.
    Never,
    /// Not in the first turn, and the agent never read `pkg/notes.txt`, so
    /// whether it loads on touch was not exercised.
    NotFirstTurnUntouched,
    /// The marker's file was not there to load (no probe for this agent).
    NoProbe,
}

/// What one run showed.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Observation {
    agent: String,
    version: String,
    variant: String,
    root: Seen,
    nested: Seen,
    user: Seen,
    /// The user-level probe's path in the private home, and whether it still
    /// held the marker after the run (a launcher that rewrote it would make
    /// `user` meaningless).
    user_probe: Option<String>,
    user_probe_intact: bool,
    /// The workspace `CLAUDE.md` marker, in a variant that has one.
    claude_md: Option<Seen>,
    /// The launch report's `agents-md` line (`result: detail`), if any.
    report_line: Option<String>,
    /// Whether a launch report was recorded at all.
    report_recorded: bool,
    /// How many captured requests carried the prompt.
    prompt_requests: usize,
    evidence: PathBuf,
}

/// Where a piece of what the agent sent falls in its turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Sent with the user's first turn, before the agent acted on the
    /// stand-in's read of `pkg/notes.txt`.
    FirstTurn,
    /// Sent once the agent had acted on that read.
    AfterTouch,
    /// Neither (a title request, a session preamble's turn).
    Other,
}

/// Amp's thread protocol (measured on 0.0.1794369644, 2026-12-15): Amp sends
/// no model request; its client streams JSON-RPC frames to the server that
/// builds the prompt (`client_append_user_msg`, then
/// `executor_guidance_snapshot` with the `AGENTS.md` files it loaded), and
/// the whole socket is one captured body, a frame per line. The frames from
/// the first of these methods on are the agent acting on the stand-in's tool
/// call (`executor_guidance_discovery` carries an `AGENTS.md` found by the
/// read).
const STREAM_TOUCH_METHODS: &[&str] = &[
    "executor_tool_lease_ack",
    "tool_progress",
    "executor_guidance_discovery",
    "executor_tool_result",
];

/// The pieces of the captured request `bodies`, each with its [`Phase`]. A
/// body is one request, unless it is a stream of JSON-RPC frames, one per
/// line (Amp's thread socket, [`STREAM_TOUCH_METHODS`]): then each frame is
/// a piece, in the first turn until the first frame that acts on the tool
/// call. A request carrying the prompt and not the content of
/// `pkg/notes.txt` is in the first turn, one carrying that content is after
/// the touch.
fn phased(bodies: &[String]) -> Vec<(Phase, &str)> {
    let mut pieces = Vec::new();
    for body in bodies {
        let frames: Option<Vec<(Option<String>, &str)>> = body
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let frame: serde_json::Value = serde_json::from_str(line).ok()?;
                frame.get("jsonrpc")?;
                Some((frame["method"].as_str().map(str::to_string), line))
            })
            .collect();
        match frames {
            Some(frames) if frames.len() > 1 => {
                let mut phase = Phase::FirstTurn;
                for (method, line) in frames {
                    if method.is_some_and(|m| STREAM_TOUCH_METHODS.contains(&m.as_str())) {
                        phase = Phase::AfterTouch;
                    }
                    pieces.push((phase, line));
                }
            }
            _ => {
                let phase = if body.contains(NOTES_MARKER) {
                    Phase::AfterTouch
                } else if body.contains(PROMPT_MARKER) {
                    Phase::FirstTurn
                } else {
                    Phase::Other
                };
                pieces.push((phase, body.as_str()));
            }
        }
    }
    pieces
}

/// Classify `marker` over the captured request `bodies` ([`phased`]).
fn seen(bodies: &[String], marker: &str) -> Seen {
    let pieces = phased(bodies);
    let carries = |phase| pieces.iter().any(|(p, text)| *p == phase && text.contains(marker));
    let touched = pieces.iter().any(|(phase, _)| *phase == Phase::AfterTouch);
    if carries(Phase::FirstTurn) {
        Seen::FirstTurn
    } else if carries(Phase::AfterTouch) {
        Seen::OnTouch
    } else if touched {
        Seen::Never
    } else {
        Seen::NotFirstTurnUntouched
    }
}

/// The run's health problems: a run with any is no measurement.
fn run_problems(outcome: &Outcome, bodies: &[String]) -> Vec<String> {
    let Outcome::Ran {
        exit_code,
        timed_out,
        operator_files_changed,
        root,
        ..
    } = outcome
    else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    if *timed_out {
        problems.push(format!("the turn did not finish within {RUN_TIMEOUT:?}"));
    } else if *exit_code != Some(0) {
        let tail = |name: &str| {
            let text = std::fs::read_to_string(root.join(name)).unwrap_or_default();
            let chars: Vec<char> = text.chars().collect();
            chars[chars.len().saturating_sub(1200)..].iter().collect::<String>()
        };
        problems.push(format!(
            "ah exited with {exit_code:?}; its stdout ends:\n{}\nits stderr ends:\n{}",
            tail("ah.stdout"),
            tail("ah.stderr")
        ));
    }
    if !bodies.iter().any(|body| body.contains(PROMPT_MARKER)) {
        problems.push(format!(
            "no captured request carries the prompt ({PROMPT_MARKER}): the turn never reached the \
             stand-in"
        ));
    }
    for change in operator_files_changed {
        problems.push(format!("the operator's file was touched: {change}"));
    }
    problems
}

/// The version number in an agent's `--version` line: its first word that
/// starts with a digit (`2.1.322 (Claude Code)`, `codex-cli 0.167.1`; Amp's
/// line goes on with its release date and age, which change every day).
fn short_version(line: &str) -> String {
    line.split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(line)
        .to_string()
}

/// The observation of a run that ran, or its problems.
fn observe(case: &Case, variant: &Variant, outcome: &Outcome) -> Result<Observation, Vec<String>> {
    let Outcome::Ran { root, version, .. } = outcome else {
        return Err(vec![format!("{outcome:?}")]);
    };
    let bodies = request_bodies(&root.join("capture"));
    let problems = run_problems(outcome, &bodies);
    if !problems.is_empty() {
        return Err(problems);
    }
    let report = load_report(root).map_err(|error| vec![error])?;
    let report_line = report.as_ref().and_then(|items| {
        items
            .iter()
            .find(|item| item.key == AGENTS_MD_KEY)
            .map(|item| format!("{}: {}", item.result, item.detail))
    });
    let probe = user_agents_md(case.software).map(|relative| {
        root.join("ah-home/agents").join(agent_home_name(case.software)).join(relative)
    });
    let user_probe_intact = probe.as_ref().is_some_and(|path| {
        std::fs::read_to_string(path).is_ok_and(|text| text.contains(USER_MARKER))
    });
    Ok(Observation {
        agent: case.name.to_string(),
        version: short_version(version),
        variant: variant.name.to_string(),
        root: seen(&bodies, ROOT_MARKER),
        nested: seen(&bodies, NESTED_MARKER),
        user: if probe.is_some() {
            seen(&bodies, USER_MARKER)
        } else {
            Seen::NoProbe
        },
        user_probe: probe.map(|path| path.display().to_string()),
        user_probe_intact,
        claude_md: variant.claude_md.then(|| seen(&bodies, CLAUDE_MD_MARKER)),
        report_line,
        report_recorded: report.is_some(),
        prompt_requests: bodies.iter().filter(|body| body.contains(PROMPT_MARKER)).count(),
        evidence: root.clone(),
    })
}

/// The run of `case` in `variant`, after the host-install check: a row whose
/// program is only the development shell's pin is not installed here.
fn variant_run(case: &Case, variant: Variant, log: &mut FailureLog) -> Outcome {
    if let Some(program) = agent_program(case) {
        if program.starts_with("/nix/store") {
            return Outcome::NotInstalled {
                reason: format!(
                    "only the development shell's pinned {} ({}) is on PATH; the host has no \
                     install",
                    case.program,
                    program.display()
                ),
            };
        }
    }
    recorded_run(case, &M16Fixture { variant }, log)
}

/// Launcher agents (`ah <agent>`) with no row in the matrix: reported by
/// name, and a failure if the host has one installed (the measurement would
/// be missing an agent).
const UNMATRIXED_LAUNCHERS: &[(&str, &str)] = &[("goose", "goose"), ("qwen", "qwen")];

/// The host's install of `program` (outside `/nix/store`), if any.
fn host_install(program: &str) -> Option<PathBuf> {
    installed_agent::installed_agent_program(program, "AH_SAC_M16_UNSET_BINARY")
        .filter(|path| !path.starts_with("/nix/store"))
}

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// One row's verdict.
enum Verdict {
    Passed(String),
    Failed(Vec<String>),
    Unverified(String),
}

fn verdict_line(table: &mut Vec<String>, name: &str, verdict: &Verdict) {
    match verdict {
        Verdict::Passed(note) => table.push(format!("  {name:<13} passed   {note}")),
        Verdict::Failed(problems) => {
            table.push(format!("  {name:<13} FAILED"));
            for problem in problems {
                table.push(format!("                  {problem}"));
            }
        }
        Verdict::Unverified(reason) => table.push(format!("  {name:<13} unverified {reason}")),
    }
}

/// The verdict of an outcome that did not run.
fn not_run(outcome: &Outcome) -> Option<Verdict> {
    match outcome {
        Outcome::NotInstalled { reason } => {
            Some(Verdict::Unverified(format!("not installed: {reason}")))
        }
        Outcome::Skipped { version, reason } => Some(Verdict::Unverified(match version {
            Some(version) => format!("{version}: skipped: {reason}"),
            None => format!("skipped: {reason}"),
        })),
        Outcome::Blocked { version, reason } => {
            Some(Verdict::Unverified(format!("{version}: BLOCKED: {reason}")))
        }
        Outcome::Ran { .. } => None,
    }
}

/// Whether an outcome that did not run fails the test under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1` (an agent not installed, except ZCode).
fn missing_fails(case: &Case, outcome: &Outcome) -> bool {
    std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() == Ok("1")
        && matches!(outcome, Outcome::NotInstalled { .. })
        && !matches!(case.credential, Credential::Never(_))
}

/// The launcher agents with no matrix row, as table lines; an installed one
/// is a failure.
fn unmatrixed(table: &mut Vec<String>, failed: &mut Vec<String>) {
    for (name, program) in UNMATRIXED_LAUNCHERS {
        match host_install(program) {
            Some(path) => {
                table.push(format!(
                    "  {name:<13} FAILED   installed at {} but the matrix has no row for it",
                    path.display()
                ));
                failed.push(name.to_string());
            }
            None => table.push(format!(
                "  {name:<13} unverified not installed on this host (no row in the matrix)"
            )),
        }
    }
}

/// SAC-AREQ6, the milestone's verification: in a session Agent Harbor starts
/// for a user with no `[agent-config]` section, the marker of the workspace's
/// root `AGENTS.md` is in the first turn of every installed launcher agent,
/// whether the agent reads it natively or Agent Harbor delivered it.
#[test]
#[ignore = "real agents: run with `just test-agents-md-e2e`"]
fn sac_m16_agents_md_reaches_every_launcher_agent() {
    let test = "sac_m16_agents_md_reaches_every_launcher_agent";
    let mut log = FailureLog::new(SUITE, test);
    let mut table = Vec::new();
    let mut failed = Vec::new();
    let mut ran = 0usize;
    for case in MATRIX {
        let outcome = variant_run(case, DEFAULT, &mut log);
        log.note(&format!("{}: {outcome:#?}", case.name));
        let verdict = not_run(&outcome).unwrap_or_else(|| {
            ran += 1;
            match observe(case, &DEFAULT, &outcome) {
                Ok(Observation {
                    root: Seen::FirstTurn,
                    report_line: Some(report_line),
                    version,
                    ..
                }) => Verdict::Passed(format!(
                    "{version}: the root AGENTS.md is in the first turn (report: {report_line})"
                )),
                Ok(observation) => Verdict::Failed(vec![format!(
                    "{}: the root AGENTS.md ({ROOT_MARKER}) is not in the first turn, or the \
                     launch report has no agents-md line ({:?}); report: {}; evidence {}",
                    observation.version,
                    observation.root,
                    observation.report_line.as_deref().unwrap_or(if observation.report_recorded {
                        "no agents-md line"
                    } else {
                        "no launch report"
                    }),
                    observation.evidence.display()
                )]),
                Err(problems) => Verdict::Failed(problems),
            }
        });
        if matches!(verdict, Verdict::Failed(_)) || missing_fails(case, &outcome) {
            failed.push(case.name.to_string());
        }
        verdict_line(&mut table, case.name, &verdict);
    }
    unmatrixed(&mut table, &mut failed);
    let summary = format!(
        "SAC-M16 {test} (log {}):\n{}",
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
        "{test}: no launcher agent could be run on this host\n{summary}"
    );
}

/// The measured behaviour, per agent, version and variant: the root, nested
/// and user-level `AGENTS.md` ([`Seen`]) and the workspace `CLAUDE.md` where
/// the variant has one. Measured on xps-nixos (x86-64 Linux) on 2026-12-15
/// against the stand-in (run `b330210d-5faf-4138-98e1-65e184b47256`); the
/// spec's per-agent table records the same
/// (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md` § `agents-md`).
struct Expected {
    agent: &'static str,
    version: &'static str,
    variant: &'static str,
    root: Seen,
    nested: Seen,
    user: Seen,
    /// The start of the launch report's `agents-md` line (`result: detail`),
    /// which names how the file reached the agent
    /// (Instructions-and-Rules.md § `agents-md`, the launch report).
    report: &'static str,
    claude_md: Option<Seen>,
}

/// The measurement (see [`Expected`]); a run with no entry fails with its
/// observation, so a new variant or agent is measured, not assumed.
/// `NotFirstTurnUntouched` for `nested` marks an agent that did not run the
/// stand-in's read of `pkg/notes.txt` (Cursor CLI, OpenCode, Antigravity
/// CLI), so on-touch loading was not exercised for it.
const EXPECTED: &[Expected] = &[
    Expected {
        agent: "claude",
        version: "2.1.322",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::OnTouch,
        user: Seen::Never,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "claude",
        version: "2.1.322",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::Never,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "claude",
        version: "2.1.322",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::OnTouch,
        user: Seen::Never,
        report: "delivered: native: the agent reads it itself (measured on 2.1.322)",
        claude_md: None,
    },
    Expected {
        agent: "claude",
        version: "2.1.322",
        variant: "claude-md-native",
        root: Seen::Never,
        nested: Seen::Never,
        user: Seen::Never,
        report: "delivered: nothing added",
        claude_md: Some(Seen::FirstTurn),
    },
    Expected {
        agent: "claude",
        version: "2.1.322",
        variant: "claude-md-agents-md-true",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::Never,
        report: "delivered: import: @",
        claude_md: Some(Seen::FirstTurn),
    },
    Expected {
        agent: "claude",
        version: "2.1.322",
        variant: "claude-md-agents-md-true-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::Never,
        report: "partial: import: @",
        claude_md: Some(Seen::FirstTurn),
    },
    Expected {
        agent: "mcode",
        version: "0.7.6",
        variant: "default-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "partial: first user turn only",
        claude_md: None,
    },
    Expected {
        agent: "codex",
        version: "0.167.1",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "codex",
        version: "0.167.1",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "codex",
        version: "0.167.1",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::FirstTurn,
        report: "delivered: native: the agent reads it itself (measured on 0.167.1)",
        claude_md: None,
    },
    Expected {
        agent: "gemini",
        version: "0.68.0",
        variant: "native",
        root: Seen::Never,
        nested: Seen::Never,
        user: Seen::Never,
        report: "delivered: nothing added",
        claude_md: None,
    },
    Expected {
        agent: "gemini",
        version: "0.68.0",
        variant: "native-in-pkg",
        root: Seen::Never,
        nested: Seen::Never,
        user: Seen::Never,
        report: "delivered: nothing added",
        claude_md: None,
    },
    // The plain user's launch plans the default `agents-md = true` since
    // SAC-M16's delivery (measured before it: nothing reached Gemini CLI).
    Expected {
        agent: "gemini",
        version: "0.68.0",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::OnTouch,
        user: Seen::FirstTurn,
        report: "partial: setting: context.fileName",
        claude_md: None,
    },
    Expected {
        agent: "gemini",
        version: "0.68.0",
        variant: "agents-md-true",
        root: Seen::FirstTurn,
        nested: Seen::OnTouch,
        user: Seen::FirstTurn,
        report: "partial: setting: context.fileName",
        claude_md: None,
    },
    Expected {
        agent: "cursor-agent",
        version: "2026.11.10-731fb78",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::NotFirstTurnUntouched,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "cursor-agent",
        version: "2026.11.10-731fb78",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::NotFirstTurnUntouched,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "cursor-agent",
        version: "2026.11.10-731fb78",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::NotFirstTurnUntouched,
        report: "delivered: native: the agent reads it itself (measured on 2026.11.10-731fb78)",
        claude_md: None,
    },
    Expected {
        agent: "opencode",
        version: "1.19.5",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "opencode",
        version: "1.19.5",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "opencode",
        version: "1.19.5",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::FirstTurn,
        report: "delivered: native: the agent reads it itself (measured on 1.19.5)",
        claude_md: None,
    },
    Expected {
        agent: "amp",
        version: "0.0.1794369644-gb4be3c",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::OnTouch,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "amp",
        version: "0.0.1794369644-gb4be3c",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "amp",
        version: "0.0.1794369644-gb4be3c",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::OnTouch,
        user: Seen::FirstTurn,
        report: "delivered: native: the agent reads it itself (measured on 0.0.1794369644-gb4be3c)",
        claude_md: None,
    },
    Expected {
        agent: "grok",
        version: "1.0.77",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "grok",
        version: "1.0.77",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "grok",
        version: "1.0.77",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::FirstTurn,
        report: "delivered: native: the agent reads it itself (measured on 1.0.77)",
        claude_md: None,
    },
    Expected {
        agent: "mcode",
        version: "0.7.6",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "mcode",
        version: "0.7.6",
        variant: "native-in-pkg",
        root: Seen::Never,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "delivered: nothing added",
        claude_md: None,
    },
    Expected {
        agent: "mcode",
        version: "0.7.6",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::Never,
        user: Seen::FirstTurn,
        report: "delivered: native: the agent reads it itself (measured on 0.7.6)",
        claude_md: None,
    },
    Expected {
        agent: "agy",
        version: "1.5.18",
        variant: "native",
        root: Seen::FirstTurn,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "agy",
        version: "1.5.18",
        variant: "native-in-pkg",
        root: Seen::FirstTurn,
        nested: Seen::FirstTurn,
        user: Seen::FirstTurn,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    Expected {
        agent: "agy",
        version: "1.5.18",
        variant: "default",
        root: Seen::FirstTurn,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::FirstTurn,
        report: AGY_FLAG_REPORT,
        claude_md: None,
    },
    Expected {
        agent: "agy",
        version: "1.5.18",
        variant: "native-rule-flag-off",
        root: Seen::NotFirstTurnUntouched,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::NotFirstTurnUntouched,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
    // SAC-AREQ8: the proxy turns the flag on, so agy loads what it loads
    // under a Google answer that has it on (the `default` row).
    Expected {
        agent: "agy",
        version: "1.5.18",
        variant: "default-rule-flag-off",
        root: Seen::FirstTurn,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::FirstTurn,
        report: AGY_FLAG_REPORT,
        claude_md: None,
    },
    // The edited answer does not outlive its session: in the home the
    // edited run left, a session whose answer is not edited loads nothing.
    Expected {
        agent: "agy",
        version: "1.5.18",
        variant: "native-rule-flag-off-after-edit",
        root: Seen::NotFirstTurnUntouched,
        nested: Seen::NotFirstTurnUntouched,
        user: Seen::NotFirstTurnUntouched,
        report: "unsupported: the agent reads it itself; Agent Harbor cannot stop it",
        claude_md: None,
    },
];

/// Antigravity CLI's `agents-md` line when the proxy turns its rule flag on
/// (Proxy-Delivery.md § "Antigravity CLI's experiment flag", Report).
const AGY_FLAG_REPORT: &str = "delivered: proxy: the proxy turns enable-customization-kind-rule \
                               on in listExperiments when Google's answer does not";

/// The measurement: every variant of every installed launcher agent, written
/// to `<run>/agents-md-matrix.json` and held to [`EXPECTED`].
#[test]
#[ignore = "real agents: run with `just test-agents-md-e2e`"]
fn sac_m16_measures_native_agents_md_loading() {
    let test = "sac_m16_measures_native_agents_md_loading";
    let mut log = FailureLog::new(SUITE, test);
    let mut table = Vec::new();
    let mut failed = Vec::new();
    let mut observations = Vec::new();
    for case in MATRIX {
        for variant in VARIANTS.iter().filter(|variant| variant.applies_to(case)) {
            let outcome = variant_run(case, *variant, &mut log);
            log.note(&format!("{} {}: {outcome:#?}", case.name, variant.name));
            let name = format!("{} {}", case.name, variant.name);
            let verdict =
                not_run(&outcome).unwrap_or_else(|| match observe(case, variant, &outcome) {
                    Ok(observation) => {
                        let verdict = judge_observation(&observation);
                        observations.push(observation);
                        verdict
                    }
                    Err(problems) => Verdict::Failed(problems),
                });
            if matches!(verdict, Verdict::Failed(_)) || missing_fails(case, &outcome) {
                failed.push(name.clone());
            }
            verdict_line(&mut table, &name, &verdict);
            // A row that did not run is the same for every variant.
            if !matches!(outcome, Outcome::Ran { .. }) {
                break;
            }
        }
    }
    unmatrixed(&mut table, &mut failed);
    let matrix = run_base("sac-m16").join("agents-md-matrix.json");
    std::fs::write(
        &matrix,
        serde_json::to_vec_pretty(&observations).expect("serialise the observations"),
    )
    .expect("write the matrix");
    let summary = format!(
        "SAC-M16 {test} (log {}, matrix {}):\n{}",
        log.path().display(),
        matrix.display(),
        table.join("\n")
    );
    log.note(&summary);
    eprintln!("{summary}");
    assert!(
        failed.is_empty(),
        "{test}: failed for {failed:?}\n{summary}"
    );
    assert!(
        !observations.is_empty(),
        "{test}: no launcher agent could be run on this host\n{summary}"
    );
}

/// The body of the first `streamGenerateContent` request a run's capture
/// holds (agy's first model request): the `plaintext/` request whose request
/// line names the call, lowest sequence number first.
fn first_generate_request(capture: &Path) -> Option<String> {
    let mut heads: Vec<PathBuf> = std::fs::read_dir(capture.join("plaintext"))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".request.txt"))
        .collect();
    heads.sort();
    heads.into_iter().find_map(|head| {
        let text = std::fs::read_to_string(&head).ok()?;
        let line = text.lines().next()?;
        if !line.contains("/v1internal:streamGenerateContent") {
            return None;
        }
        let body = head.to_string_lossy().replace(".request.txt", ".request.body");
        Some(body_text(&std::fs::read(body).ok()?))
    })
}

/// The `experiment-flag` records of a run's synthesized-turn ledger
/// (`capture/synthesized-turns.jsonl`).
fn flag_records(capture: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(capture.join("synthesized-turns.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["kind"] == "experiment-flag")
        .collect()
}

/// The rule flag's value in a `listExperiments` answer body, `None` when it
/// names no such flag.
fn rule_flag_in(answer: &serde_json::Value) -> Option<bool> {
    answer["flags"].as_array()?.iter().find_map(|flag| {
        (flag["name"] == AGY_RULE_FLAG).then(|| flag["boolValue"].as_bool().unwrap_or(false))
    })
}

/// SAC-AREQ8 (Proxy-Delivery.md § "Antigravity CLI's experiment flag",
/// Test): with the stand-in answering `listExperiments` with
/// `enable-customization-kind-rule=false`,
///
/// - the default `agents-md` (`default-rule-flag-off`) has the proxy turn it
///   on: agy's first `streamGenerateContent` request carries the workspace
///   `AGENTS.md` marker, the ledger records the edit (the stand-in's answer
///   with the flag off, the delivered one with it on) and the launch report
///   names the route;
/// - with the edit off (`agents-md = false` and nothing else,
///   `native-rule-flag-off`, the negative control) nothing is edited and the
///   marker reaches no request;
/// - the edited answer does not outlive its session: a session started in
///   the home the edited run left, with the edit off
///   (`native-rule-flag-off-after-edit`), sends no marker either.
#[test]
#[ignore = "real agents: run with `just test-agents-md-e2e`"]
fn sac_m16_agy_rule_flag_turned_on_by_the_proxy() {
    let test = "sac_m16_agy_rule_flag_turned_on_by_the_proxy";
    let mut log = FailureLog::new(SUITE, test);
    let case = MATRIX.iter().find(|case| case.name == "agy").expect("the agy row");
    let variant =
        |name: &str| *VARIANTS.iter().find(|variant| variant.name == name).expect("a variant");
    let mut problems = Vec::new();
    let mut table = Vec::new();
    for name in [
        "default-rule-flag-off",
        "native-rule-flag-off",
        "native-rule-flag-off-after-edit",
    ] {
        let outcome = variant_run(case, variant(name), &mut log);
        log.note(&format!("{name}: {outcome:#?}"));
        let Outcome::Ran { root, .. } = &outcome else {
            // Not run is not passed: the measurement needs every run.
            if let Some(verdict) = not_run(&outcome) {
                verdict_line(&mut table, name, &verdict);
            }
            problems.push(format!("{name}: did not run: {outcome:?}"));
            break;
        };
        let capture = root.join("capture");
        let bodies = request_bodies(&capture);
        let mut run_problems_of = run_problems(&outcome, &bodies);
        let first = first_generate_request(&capture);
        let records = flag_records(&capture);
        let report_line = load_report(root).ok().flatten().and_then(|items| {
            items
                .into_iter()
                .find(|item| item.key == AGENTS_MD_KEY)
                .map(|item| format!("{}: {}", item.result, item.detail))
        });
        log.note(&format!(
            "{name}: first streamGenerateContent request carries the marker: {:?}; ledger \
             records: {records:#?}; report: {report_line:?}",
            first.as_deref().map(|body| body.contains(ROOT_MARKER))
        ));
        if name == "default-rule-flag-off" {
            match &first {
                Some(body) if body.contains(ROOT_MARKER) => {}
                Some(_) => run_problems_of.push(format!(
                    "agy's first streamGenerateContent request lacks the root AGENTS.md marker \
                     ({ROOT_MARKER})"
                )),
                None => {
                    run_problems_of.push("no streamGenerateContent request was captured".into())
                }
            }
            match records.as_slice() {
                [] => run_problems_of.push("the ledger records no experiment-flag edit".into()),
                records => {
                    for record in records {
                        let original = rule_flag_in(&record["provider_original"]["body"]);
                        let delivered = record["delivered"]
                            .as_str()
                            .and_then(|text| serde_json::from_str(text).ok())
                            .and_then(|answer: serde_json::Value| rule_flag_in(&answer));
                        if record["outcome"] != "turned on (was false)"
                            || original != Some(false)
                            || delivered != Some(true)
                        {
                            run_problems_of.push(format!(
                                "the ledger's edit is not the stand-in's answer turned on: \
                                 outcome {}, answered {original:?}, delivered {delivered:?}",
                                record["outcome"]
                            ));
                        }
                    }
                }
            }
            if !report_line.as_deref().is_some_and(|line| line.starts_with(AGY_FLAG_REPORT)) {
                run_problems_of.push(format!(
                    "the agents-md line does not name the proxy's route: {report_line:?}"
                ));
            }
        } else {
            if bodies.iter().any(|body| body.contains(ROOT_MARKER)) {
                run_problems_of.push(format!(
                    "the root AGENTS.md marker ({ROOT_MARKER}) reached the stand-in with the \
                     edit off"
                ));
            }
            if !records.is_empty() {
                run_problems_of.push(format!(
                    "the proxy edited listExperiments with the edit off: {records:?}"
                ));
            }
            if first.is_none() {
                run_problems_of.push("no streamGenerateContent request was captured".into());
            }
        }
        let verdict = if run_problems_of.is_empty() {
            Verdict::Passed(format!("evidence {}", root.display()))
        } else {
            run_problems_of.push(format!("evidence {}", root.display()));
            problems.extend(run_problems_of.iter().map(|problem| format!("{name}: {problem}")));
            Verdict::Failed(run_problems_of)
        };
        verdict_line(&mut table, name, &verdict);
    }
    let summary = format!(
        "SAC-M16 {test} (log {}):\n{}",
        log.path().display(),
        table.join("\n")
    );
    log.note(&summary);
    eprintln!("{summary}");
    assert!(problems.is_empty(), "{test}: {problems:#?}\n{summary}");
}

// ---------------------------------------------------------------------------
// SAC-M16 phase 2c: the read injection against the stand-in
// (Proxy-Delivery.md § "Testing against the stand-in").
// ---------------------------------------------------------------------------

/// Claude Code beside a workspace `CLAUDE.md`, with `agents-md = false`:
/// Claude Code does not read `AGENTS.md` itself there and Agent Harbor adds
/// nothing, so the root marker can reach the model only through the read
/// the proxy injects. The negative control is the same launch without the
/// read injection: VARIANTS' `claude-md-native`.
const PROXY_READ: Variant = Variant {
    name: "claude-md-proxy-read",
    setting: Setting::Off,
    claude_md: true,
    rows: &["claude"],
    proxy_read: true,
    ..DEFAULT
};

/// The `read-injection` records of a run's synthesized-turn ledger
/// (`capture/synthesized-turns.jsonl`).
fn read_injection_records(capture: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(capture.join("synthesized-turns.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["kind"] == "read-injection")
        .collect()
}

/// The text of a `tool_result` block's content (a string, or text blocks).
fn tool_result_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The ids of the `tool_result` blocks of an Anthropic Messages request
/// body whose text carries `marker`.
fn results_carrying(body: &str, marker: &str) -> Vec<String> {
    let Ok(request) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_result")
        .filter(|block| tool_result_text(&block["content"]).contains(marker))
        .filter_map(|block| block["tool_use_id"].as_str().map(str::to_string))
        .collect()
}

/// The SSE events of a response body, as their exact text.
fn sse_events(body: &str) -> Vec<String> {
    body.split_inclusive("\n\n").map(str::to_string).collect()
}

/// The `proxy-read` run of the Claude Code row and the negative control,
/// or why they did not run (a missing agent fails only under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1`).
fn proxy_read_runs(log: &mut FailureLog) -> Result<(Outcome, Outcome), String> {
    let case = MATRIX.iter().find(|case| case.name == "claude").expect("the claude row");
    let control = *VARIANTS
        .iter()
        .find(|variant| variant.name == "claude-md-native")
        .expect("the claude-md-native variant");
    let injected = variant_run(case, PROXY_READ, log);
    log.note(&format!("{}: {injected:#?}", PROXY_READ.name));
    if let Some(verdict) = not_run(&injected) {
        let Verdict::Unverified(reason) = verdict else {
            unreachable!("not_run answers unverified")
        };
        assert!(!missing_fails(case, &injected), "claude: {reason}");
        return Err(reason);
    }
    let control_run = variant_run(case, control, log);
    log.note(&format!("{}: {control_run:#?}", control.name));
    Ok((injected, control_run))
}

/// SAC-M16 phase 2c, the milestone's `sac_m16_proxy_injects_a_root_agents_md_read`
/// (Proxy-Delivery.md § "Testing against the stand-in", first item): with
/// the read injection handed to the capture wrapper, the root `AGENTS.md`
/// marker reaches the model as the tool result of a call with the reserved
/// prefix, and the stand-in's first response reached the agent with that
/// call and without its own text (the ledger's record of it). Negative
/// control: the same launch without the read injection (`claude-md-native`)
/// sends no marker.
#[test]
#[ignore = "real agents: run with `just test-agents-md-e2e`"]
fn sac_m16_proxy_injects_a_root_agents_md_read() {
    let test = "sac_m16_proxy_injects_a_root_agents_md_read";
    let mut log = FailureLog::new(SUITE, test);
    let (injected, control) = match proxy_read_runs(&mut log) {
        Ok(runs) => runs,
        Err(reason) => {
            eprintln!("SAC-M16 {test}: claude unverified: {reason}");
            return;
        }
    };
    let mut problems = Vec::new();
    let Outcome::Ran { root, .. } = &injected else {
        unreachable!("proxy_read_runs returns runs that ran")
    };
    let capture = root.join("capture");
    let bodies = request_bodies(&capture);
    problems.extend(run_problems(&injected, &bodies));
    let carrying: Vec<(usize, Vec<String>)> = bodies
        .iter()
        .enumerate()
        .map(|(index, body)| (index, results_carrying(body, ROOT_MARKER)))
        .filter(|(_, ids)| !ids.is_empty())
        .collect();
    log.note(&format!(
        "requests carrying the root marker as a tool result: {carrying:?}"
    ));
    match carrying.first() {
        None => problems.push(format!(
            "no request carries the root AGENTS.md marker ({ROOT_MARKER}) as a tool result"
        )),
        Some((_, ids)) if !ids.iter().all(|id| id.starts_with(INJECTED_READ_PREFIX)) => problems
            .push(format!(
                "the root marker is the result of a call without the reserved prefix: {ids:?}"
            )),
        Some(_) => {}
    }
    if bodies
        .iter()
        .any(|body| body.contains(ROOT_MARKER) && results_carrying(body, ROOT_MARKER).is_empty())
    {
        problems.push(format!(
            "the root marker ({ROOT_MARKER}) reached the model other than as a tool result"
        ));
    }
    let records = read_injection_records(&capture);
    log.note(&format!("ledger: {records:#?}"));
    match records.first() {
        None => problems.push("the ledger records no read injection".to_string()),
        Some(record) => {
            let delivered = record["delivered"].as_str().unwrap_or_default();
            let path = record["calls"][0]["path"].as_str().unwrap_or_default();
            if !record["withheld"]["text"]
                .as_str()
                .unwrap_or_default()
                .contains(STANDIN_FIRST_TEXT)
            {
                problems.push(format!(
                    "the stand-in's own text ({STANDIN_FIRST_TEXT:?}) is not the withheld text"
                ));
            }
            if delivered.contains(STANDIN_FIRST_TEXT) {
                problems.push("the stand-in's own text reached the agent".to_string());
            }
            if !delivered.contains(INJECTED_READ_PREFIX) || !path.ends_with("/ws/AGENTS.md") {
                problems.push(format!(
                    "the delivered response carries no injected read of the root AGENTS.md \
                     (path {path:?})"
                ));
            }
        }
    }
    if let Outcome::Ran { root, .. } = &control {
        let bodies = request_bodies(&root.join("capture"));
        if bodies.iter().any(|body| body.contains(ROOT_MARKER)) {
            problems.push(format!(
                "negative control: the root marker reached the stand-in without the read \
                 injection (evidence {})",
                root.display()
            ));
        }
    } else {
        problems.push(format!("the negative control did not run: {control:?}"));
    }
    log.note(&format!(
        "problems: {problems:#?}; evidence {}",
        root.display()
    ));
    assert!(
        problems.is_empty(),
        "{test}: {problems:#?}\nevidence {}\nlog {}",
        root.display(),
        log.path().display()
    );
}

/// SAC-M16 phase 2c, the milestone's
/// `sac_m16_proxy_never_alters_a_seen_response_or_rewrites_a_request`
/// (Proxy-Delivery.md § "Testing against the stand-in", fourth item), over
/// the run above:
///
/// - every request the stand-in received is one the agent sent: each body
///   in the stand-in's request log equals, as JSON, a request the capture
///   recorded (the stand-in logs parsed bodies, so this harness compares
///   them as JSON; byte identity of the forwarded request is proven at the
///   proxy, `mitm::tests::a_read_injection_replaces_the_turn_and_forwards_the_request_byte_for_byte`);
/// - every response event the agent received that the proxy did not write
///   (an injected call, the edited stop) is, byte for byte, an event the
///   stand-in sent (the ledger's delivered and original responses).
#[test]
#[ignore = "real agents: run with `just test-agents-md-e2e`"]
fn sac_m16_proxy_never_alters_a_seen_response_or_rewrites_a_request() {
    let test = "sac_m16_proxy_never_alters_a_seen_response_or_rewrites_a_request";
    let mut log = FailureLog::new(SUITE, test);
    let (injected, _) = match proxy_read_runs(&mut log) {
        Ok(runs) => runs,
        Err(reason) => {
            eprintln!("SAC-M16 {test}: claude unverified: {reason}");
            return;
        }
    };
    let Outcome::Ran { root, .. } = &injected else {
        unreachable!("proxy_read_runs returns runs that ran")
    };
    let capture = root.join("capture");
    let mut problems = run_problems(&injected, &request_bodies(&capture));
    let agent_sent: Vec<serde_json::Value> = plaintext_request_bodies(&capture)
        .iter()
        .filter_map(|bytes| {
            let decoded = decoded_body(bytes);
            serde_json::from_slice(decoded.as_deref().unwrap_or(bytes)).ok()
        })
        .collect();
    let received: Vec<serde_json::Value> = request_log_bodies(
        &std::fs::read_to_string(root.join("standin/requests.jsonl")).unwrap_or_default(),
    )
    .iter()
    .filter_map(|body| serde_json::from_str(body).ok())
    .collect();
    log.note(&format!(
        "{} requests captured, {} received by the stand-in",
        agent_sent.len(),
        received.len()
    ));
    if received.is_empty() {
        problems.push("the stand-in logged no request".to_string());
    }
    for (index, body) in received.iter().enumerate() {
        if !agent_sent.contains(body) {
            problems.push(format!(
                "the stand-in's request {index} is not one the agent sent: {}",
                body.to_string().chars().take(400).collect::<String>()
            ));
        }
    }
    let records = read_injection_records(&capture);
    if records.is_empty() {
        problems.push("the ledger records no read injection".to_string());
    }
    for record in &records {
        let original_events = sse_events(record["provider_original"].as_str().unwrap_or_default());
        let delivered_events = sse_events(record["delivered"].as_str().unwrap_or_default());
        let data = |event: &str| -> serde_json::Value {
            event
                .lines()
                .find_map(|line| line.strip_prefix("data:"))
                .and_then(|data| serde_json::from_str(data.trim()).ok())
                .unwrap_or_default()
        };
        // The blocks the proxy wrote: those whose start names a call with
        // the reserved prefix.
        let injected: Vec<serde_json::Value> = delivered_events
            .iter()
            .map(|event| data(event))
            .filter(|data| {
                data["type"] == "content_block_start"
                    && data["content_block"]["id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(INJECTED_READ_PREFIX))
            })
            .map(|data| data["index"].clone())
            .collect();
        if injected.is_empty() {
            problems.push("the delivered response holds no injected block".to_string());
        }
        for event in &delivered_events {
            let data = data(event);
            // The proxy writes its blocks and the stop (`message_delta`);
            // every other event is the stand-in's, byte for byte.
            let written_by_the_proxy =
                data["type"] == "message_delta" || injected.contains(&data["index"]);
            if !written_by_the_proxy && !original_events.contains(event) {
                problems.push(format!(
                    "the agent received an event the stand-in did not send: {event:?}"
                ));
            }
        }
    }
    log.note(&format!("problems: {problems:#?}"));
    assert!(
        problems.is_empty(),
        "{test}: {problems:#?}\nevidence {}\nlog {}",
        root.display(),
        log.path().display()
    );
}

/// An observation against [`EXPECTED`].
fn judge_observation(observation: &Observation) -> Verdict {
    let shown = format!(
        "{} root={:?} nested={:?} user={:?}{}{} report={}",
        observation.version,
        observation.root,
        observation.nested,
        observation.user,
        observation
            .claude_md
            .map(|seen| format!(" claude-md={seen:?}"))
            .unwrap_or_default(),
        if observation.user_probe.is_some() && !observation.user_probe_intact {
            " (the user-level probe was rewritten during the run)"
        } else {
            ""
        },
        observation.report_line.as_deref().unwrap_or("-")
    );
    let Some(expected) = EXPECTED
        .iter()
        .find(|e| e.agent == observation.agent && e.variant == observation.variant)
    else {
        return Verdict::Failed(vec![format!(
            "no recorded expectation for this agent and variant; measured: {shown}; evidence {}",
            observation.evidence.display()
        )]);
    };
    let mut problems = Vec::new();
    if expected.version != observation.version {
        problems.push(format!(
            "measured on {}, installed {}: re-measure and amend the spec",
            expected.version, observation.version
        ));
    }
    for (what, want, got) in [
        ("root", Some(expected.root), Some(observation.root)),
        ("nested", Some(expected.nested), Some(observation.nested)),
        ("user", Some(expected.user), Some(observation.user)),
        ("claude-md", expected.claude_md, observation.claude_md),
    ] {
        if want != got {
            problems.push(format!("{what}: expected {want:?}, measured {got:?}"));
        }
    }
    if observation.user_probe.is_some() && !observation.user_probe_intact {
        problems.push("the user-level probe was rewritten during the run".to_string());
    }
    match observation.report_line.as_deref() {
        Some(line) if line.starts_with(expected.report) => {}
        other => problems.push(format!(
            "report: expected an agents-md line starting {:?}, got {other:?}",
            expected.report
        )),
    }
    if problems.is_empty() {
        Verdict::Passed(shown)
    } else {
        problems.push(format!(
            "measured: {shown}; evidence {}",
            observation.evidence.display()
        ));
        Verdict::Failed(problems)
    }
}

#[cfg(test)]
mod harness_tests {
    //! The parts that decide a verdict without an agent.
    use super::*;

    /// A marker in a request of the first turn is `FirstTurn`; one only in
    /// a request after the read is `OnTouch`; one in neither is `Never`
    /// when the read happened and `NotFirstTurnUntouched` when it did not.
    #[test]
    fn a_marker_is_classified_by_the_request_that_carries_it() {
        let first = format!("{PROMPT_MARKER} {ROOT_MARKER}");
        let after = format!("{PROMPT_MARKER} {ROOT_MARKER} {NOTES_MARKER} {NESTED_MARKER}");
        let bodies = vec![first.clone(), after];
        assert_eq!(seen(&bodies, ROOT_MARKER), Seen::FirstTurn);
        assert_eq!(seen(&bodies, NESTED_MARKER), Seen::OnTouch);
        assert_eq!(seen(&bodies, USER_MARKER), Seen::Never);
        assert_eq!(seen(&[first], USER_MARKER), Seen::NotFirstTurnUntouched);
        // A request without the prompt (a title request, a preamble turn)
        // is not the first turn.
        assert_eq!(
            seen(&[format!("title {ROOT_MARKER}")], ROOT_MARKER),
            Seen::NotFirstTurnUntouched
        );
    }

    /// A body that is a stream of JSON-RPC frames (Amp's thread socket) is
    /// read frame by frame: the frames before the first that acts on the
    /// tool call are the first turn, whether or not they carry the prompt.
    #[test]
    fn a_frame_stream_is_phased_by_the_tool_call() {
        let frame = |method: &str, text: &str| {
            serde_json::json!({"jsonrpc": "2.0", "method": method, "params": {"text": text}})
                .to_string()
        };
        let stream = [
            frame("client_append_user_msg", PROMPT_MARKER),
            frame(
                "executor_guidance_snapshot",
                &format!("{ROOT_MARKER} {USER_MARKER}"),
            ),
            frame("executor_tool_lease_ack", ""),
            frame("executor_guidance_discovery", NESTED_MARKER),
            frame("executor_tool_result", NOTES_MARKER),
        ]
        .join("\n");
        let bodies = vec![stream];
        assert_eq!(seen(&bodies, ROOT_MARKER), Seen::FirstTurn);
        assert_eq!(seen(&bodies, USER_MARKER), Seen::FirstTurn);
        assert_eq!(seen(&bodies, NESTED_MARKER), Seen::OnTouch);
        assert_eq!(seen(&bodies, CLAUDE_MD_MARKER), Seen::Never);
    }

    /// Every variant's rows are rows of the matrix, and the verification's
    /// run is one of the measurement's, so the two tests share it.
    #[test]
    fn every_variant_names_matrix_rows_and_the_default_is_measured() {
        for variant in VARIANTS {
            for row in variant.rows {
                assert!(
                    MATRIX.iter().any(|case| case.name == *row),
                    "{}: {row} is not a matrix row",
                    variant.name
                );
            }
        }
        assert!(VARIANTS.iter().any(|variant| variant.name == DEFAULT.name));
    }

    /// The configuration of each setting: no section at all, or an
    /// explicit `agents-md`.
    #[test]
    fn each_setting_writes_its_configuration() {
        let claude = MATRIX.iter().find(|case| case.name == "claude").unwrap();
        let dirs_root = PathBuf::from("/nonexistent");
        let dirs = RunDirs {
            root: dirs_root.clone(),
            source_home: dirs_root.join("source-home"),
            ah_home: dirs_root.join("ah-home"),
            workspace: dirs_root.join("ws"),
            capture: dirs_root.join("capture"),
            hooks: dirs_root.join("hooks"),
            recordings: dirs_root.join("recordings"),
            tmp: dirs_root.join("tmp"),
        };
        let config = |setting| {
            M16Fixture {
                variant: Variant { setting, ..DEFAULT },
            }
            .config(claude, &dirs)
        };
        assert_eq!(config(Setting::NoSection), "");
        let off: toml::Value = toml::from_str(&config(Setting::Off)).unwrap();
        assert_eq!(
            off["agent-config"]["instructions"]["agents-md"].as_bool(),
            Some(false)
        );
        let on: toml::Value = toml::from_str(&config(Setting::On)).unwrap();
        assert_eq!(
            on["agent-config"]["instructions"]["agents-md"].as_bool(),
            Some(true)
        );
    }

    /// Antigravity CLI's flag-off variants answer the rule flag off, and no
    /// other variant passes the stand-in anything.
    #[test]
    fn the_rule_flag_variants_turn_the_flag_off_in_the_standin() {
        let agy = MATRIX.iter().find(|case| case.name == "agy").unwrap();
        for variant in VARIANTS {
            let args = M16Fixture { variant: *variant }.standin_args(agy);
            match variant.agy_rule_flag {
                Some(on) => assert_eq!(
                    args,
                    vec![
                        "--antigravity-experiment-flag".to_string(),
                        format!("{AGY_RULE_FLAG}={on}")
                    ]
                ),
                None => assert!(args.is_empty(), "{}", variant.name),
            }
        }
    }

    /// A workspace inside the operator's home, or below a directory holding
    /// an instruction file, is refused before any launch; one under a clean
    /// directory outside the home is accepted.
    #[test]
    fn a_workspace_below_instruction_files_or_in_the_home_is_refused() {
        let scratch =
            tempfile::Builder::new().prefix("sacm16-hermetic-").tempdir_in("/tmp").unwrap();
        let workspace = scratch.path().join("a/b/ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let elsewhere = Path::new("/nonexistent-home");
        assert_eq!(hermetic_workspace(&workspace, elsewhere), Ok(()));
        let home_error = hermetic_workspace(&workspace, scratch.path()).unwrap_err();
        assert!(
            home_error.contains("inside the operator's home"),
            "{home_error}"
        );
        std::fs::create_dir_all(scratch.path().join("a/.claude")).unwrap();
        std::fs::write(scratch.path().join("a/.claude/CLAUDE.md"), "operator").unwrap();
        let ancestor_error = hermetic_workspace(&workspace, elsewhere).unwrap_err();
        assert!(
            ancestor_error.contains(".claude/CLAUDE.md"),
            "{ancestor_error}"
        );
    }

    /// The version is the number, not the rest of the version line.
    #[test]
    fn the_version_is_the_first_number_of_the_line() {
        assert_eq!(short_version("2.1.322 (Claude Code)"), "2.1.322");
        assert_eq!(short_version("codex-cli 0.167.1"), "0.167.1");
        assert_eq!(
            short_version("0.0.1794369644-gb4be3c (released 2026-11-11T04:00:44.000Z, 1mo ago)"),
            "0.0.1794369644-gb4be3c"
        );
        assert_eq!(short_version("grok 1.0.77 (50ca579fa996)"), "1.0.77");
        assert_eq!(short_version("unknown"), "unknown");
    }

    /// Every agent of the matrix that has a user-level instruction directory
    /// gets a probe there.
    #[test]
    fn every_runnable_row_has_a_user_level_probe() {
        for case in MATRIX {
            if matches!(case.credential, Credential::Dummy { .. }) {
                assert!(
                    user_agents_md(case.software).is_some(),
                    "{} has no user-level AGENTS.md probe",
                    case.name
                );
            }
        }
    }
}
