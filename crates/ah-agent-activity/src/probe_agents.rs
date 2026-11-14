// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What each agent needs to run the version probe's scenario against the
//! scenario mock in a scratch home: its configuration files, the environment
//! that points it at the mock, how it quits and how it names a conversation
//! when it does. Measured in the lab
//! (`specs/evidence/live-upgrades-lu-m5/lab/idle-prompt-lab.sh`,
//! `resume-behavior.md`), for the versions the declarations name; the mock keys
//! its tables on the version, so a release outside them may need more.
//!
//! Every model endpoint is loopback and every credential a dummy, so no real
//! provider can answer or be billed. The agents' own side requests (opencode's
//! model catalogue, update checks) are not blocked.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_agents::notification_capability::{TurnHookFormat, TurnHookLaunch, install_turn_hooks};

use crate::declaration::LiveUpgradeDeclaration;
use crate::probe::{ProbeCheck, ProbeUnavailable};
use crate::probe_mock::RequestLog;
use crate::probe_screen::{LabSession, QuitSteps, TurnEndMarker};

/// The scenario every agent runs: its first answer is the reply the checks look
/// for on the screen, and the turn typed after the resume gets the second.
pub const LAB_REPLY: &str = "Lab reply.";
pub const LAB_REPLY_TWO: &str = "Lab reply two.";

/// The sub-agent check (Claude Code): what is typed, what the turn that
/// launches the background sub-agent answers once it has, and the marker the
/// sub-agent's own prompt carries, by which the mock tells its requests from
/// the main agent's (both send the same key).
pub const LAB_SUB_AGENT_PROMPT: &str = "probe sub-agent turn";
pub const LAB_SUB_AGENT_LAUNCHED: &str = "Lab sub-agent launched.";
const LAB_SUB_AGENT_MARKER: &str = "PROBE-SUB-AGENT-MARKER";

/// The key the mock routes the main agent's requests by
/// (`llm-api-proxy`'s `test-key-<role>`); a sub-agent sends it too and is
/// routed by its prompt's marker instead.
const LAB_ROUTED_KEY: &str = "test-key-main_agent";

/// How long the slowest agent's first draw takes (opencode, about 15 s) with
/// room for a loaded host.
const READY_TIMEOUT: Duration = Duration::from_secs(90);

/// An agent set up in `root` and ready to be started against a mock.
#[derive(Debug)]
pub struct PreparedLab {
    pub session: LabSession,
    /// The `--agent-type` the mock plays.
    pub mock_agent_type: &'static str,
    pub scenario_file: PathBuf,
    /// An environment entry (`NAME=value`) that every process the agent
    /// leaves behind carries (codex's app-server daemon outlives its TUI), so
    /// they can be ended by pid.
    pub leftover_marker: Option<String>,
    /// The sub-agent check, for an agent whose sub-agent report the lab can
    /// exercise; `None` leaves that check unavailable.
    pub sub_agent: Option<SubAgentLab>,
}

/// The sub-agent check of an agent set up by [`prepare_agent_lab`]: the
/// session runs [`LAB_SUB_AGENT_PROMPT`] against `scenario_file`, in which
/// the main agent starts a background sub-agent, answers
/// [`LAB_SUB_AGENT_LAUNCHED`], and the sub-agent then answers and ends.
#[derive(Debug)]
pub struct SubAgentLab {
    pub session: LabSession,
    pub scenario_file: PathBuf,
    /// Where the agent writes its transcripts (Claude Code's `projects`
    /// directory), which the check reads back through the agent's ledger.
    pub transcripts: PathBuf,
}

/// Sets `declaration`'s agent up under `root` (a directory the caller owns and
/// removes) to talk to the mock on `port`.
pub fn prepare_agent_lab(
    declaration: &LiveUpgradeDeclaration,
    executable: &Path,
    root: &Path,
    port: u16,
) -> Result<PreparedLab, ProbeUnavailable> {
    let unavailable = |reason: String| ProbeUnavailable {
        check: ProbeCheck::ScenarioRun,
        reason,
    };
    if declaration.idle_prompt.is_empty() {
        return Err(unavailable(format!(
            "{} has no measured idle prompt to wait for",
            declaration.agent
        )));
    }
    let home = root.join("home");
    let work = root.join("work");
    let setup = |error: io::Error| unavailable(format!("could not set the lab up: {error}"));
    std::fs::create_dir_all(&home).map_err(setup)?;
    std::fs::create_dir_all(&work).map_err(setup)?;
    let work = std::fs::canonicalize(&work).map_err(setup)?;
    let url = format!("http://127.0.0.1:{port}");
    let mut env = vec![
        ("HOME".to_string(), home.display().to_string()),
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
        ("TERM".to_string(), "xterm-256color".to_string()),
        ("LANG".to_string(), "C.UTF-8".to_string()),
    ];
    let mut add = |name: &str, value: String| env.push((name.to_string(), value));
    let write = |path: PathBuf, text: String| -> Result<(), ProbeUnavailable> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(setup)?;
        }
        std::fs::write(path, text).map_err(setup)
    };

    // The turn-end hooks all run one script that appends what it was called with
    // to a marker file (see `TurnEndMarker`).
    let hook = write_hook_script(root).map_err(unavailable)?;
    let mut turn_end: Option<TurnEndMarker> = None;

    // Claude Code's `projects` directory, for the sub-agent check.
    let mut transcripts: Option<PathBuf> = None;
    let (mock_agent_type, quit, resume_id_after, leftover_marker) = match declaration.agent {
        "claude-code" => {
            // Onboarding, the API key and the project trust are pre-answered, so
            // the first screen is the prompt.
            let config = root.join("claude");
            write(
                config.join(".claude.json"),
                format!(
                    // Claude Code approves a key by its last 20 characters:
                    // the screen checks' key and the sub-agent check's.
                    r#"{{"hasCompletedOnboarding":true,"theme":"dark","customApiKeyResponses":{{"approved":["dummy-key-0000000000","{LAB_ROUTED_KEY}"],"rejected":[]}},"projects":{{"{work}":{{"hasTrustDialogAccepted":true,"allowedTools":[]}}}}}}"#,
                    work = json_escape(&work)
                ),
            )?;
            // The hooks a launch installs, with the marker script as the command.
            let settings = ah_agents::claude::snapshot_hook_settings(Some(&hook.quoted), None);
            write(config.join("settings.json"), settings.to_string())?;
            turn_end = Some(hook.marker("awaiting-input"));
            add("CLAUDE_CONFIG_DIR", config.display().to_string());
            add("ANTHROPIC_BASE_URL", url);
            add(
                "ANTHROPIC_API_KEY",
                "sk-ant-lab-dummy-key-0000000000".into(),
            );
            add("DISABLE_AUTOUPDATER", "1".into());
            add("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".into());
            transcripts = Some(config.join("projects"));
            ("claude", QuitSteps::Text("/exit".into()), "--resume ", None)
        }
        "codex" => {
            let codex = root.join("codex");
            write(
                codex.join("config.toml"),
                format!(
                    "model = \"mock-model\"\nmodel_provider = \"mock\"\napproval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\nnotify = [{script:?}, \"codex-notify\"]\n[model_providers.mock]\nname = \"mock\"\nbase_url = \"{url}/v1\"\nwire_api = \"responses\"\nenv_key = \"MOCK_API_KEY\"\n[projects.{work:?}]\ntrust_level = \"trusted\"\n",
                    work = work.display().to_string(),
                    script = hook.script.display().to_string()
                ),
            )?;
            // codex also notifies for its own title request: only the turn
            // whose answer is the scenario's reply is the one that counts.
            turn_end = Some(hook.marker(format!(r#""last-assistant-message":"{LAB_REPLY}""#)));
            add("CODEX_HOME", codex.display().to_string());
            add("MOCK_API_KEY", "dummy".into());
            add("OPENAI_API_KEY", "dummy".into());
            let marker = format!("CODEX_HOME={}", codex.display());
            (
                "codex",
                QuitSteps::Text("/exit".into()),
                "codex resume ",
                Some(marker),
            )
        }
        "grok" => {
            // grok reads its hooks from `~/.grok/hooks` and, with `GROK_HOME` set,
            // looks elsewhere, so its config lives in the home too. Hooks make it
            // ask whether to trust the workspace, so the lab trusts its own.
            let grok = home.join(".grok");
            write(
                grok.join("config.toml"),
                format!(
                    "[ui]\npermission_mode = \"always-approve\"\nyolo = true\n[hints]\nproject_picker_disabled = true\n[endpoints]\nmodels_base_url = \"{url}/v1\"\n[model.\"grok-4.7\"]\nmodel = \"grok-4.7\"\nbase_url = \"{url}/v1\"\napi_backend = \"responses\"\nenv_key = \"XAI_API_KEY\"\n"
                ),
            )?;
            write(
                grok.join("trusted_folders.toml"),
                format!(
                    "[folders.{work:?}]\ntrusted = true\ndecided_at = 1\n",
                    work = work.display().to_string()
                ),
            )?;
            install_hooks(&hook, TurnHookFormat::Grok, &home).map_err(unavailable)?;
            turn_end = Some(hook.marker("turn-boundary ended"));
            add("XAI_API_KEY", "dummy".into());
            ("grok", QuitSteps::Text("/exit".into()), "--resume ", None)
        }
        "opencode" => {
            // The config home is `~/.config`, where the plugin installer writes.
            let xdg = root.join("xdg");
            for sub in ["data", "state", "cache"] {
                std::fs::create_dir_all(xdg.join(sub)).map_err(setup)?;
            }
            let config_home = home.join(".config");
            std::fs::create_dir_all(&config_home).map_err(setup)?;
            install_hooks(&hook, TurnHookFormat::OpenCode, &home).map_err(unavailable)?;
            turn_end = Some(hook.marker("turn-boundary ended"));
            write(
                work.join("opencode.json"),
                format!(
                    r#"{{"$schema":"https://opencode.ai/config.json","provider":{{"mock":{{"npm":"@ai-sdk/openai-compatible","name":"mock","options":{{"baseURL":"{url}/v1","apiKey":"dummy"}},"models":{{"mock-model":{{"name":"mock-model"}}}}}}}},"model":"mock/mock-model"}}"#
                ),
            )?;
            add("XDG_CONFIG_HOME", config_home.display().to_string());
            for (name, sub) in [
                ("XDG_DATA_HOME", "data"),
                ("XDG_STATE_HOME", "state"),
                ("XDG_CACHE_HOME", "cache"),
            ] {
                add(name, xdg.join(sub).display().to_string());
            }
            ("opencode", QuitSteps::Text("/exit".into()), "-s ", None)
        }
        "agy" => {
            // agy loads a `hooks.json` and runs none of its hooks against the
            // mock gateway (measured 2026-11-09: SessionStart, PreInvocation and
            // Stop all silent), so it has no turn-end marker and that check is
            // not made for it.
            // Without the placeholder login files agy stops at "not logged in";
            // the onboarding and trust answers skip its first-run dialogs.
            let gemini = home.join(".gemini");
            let login = r#"{"access_token":"placeholder","refresh_token":"placeholder"}"#;
            write(
                gemini.join("antigravity-cli/antigravity-oauth-token"),
                login.into(),
            )?;
            write(gemini.join("jetski-standalone-oauth-token"), login.into())?;
            write(
                gemini.join("antigravity-cli/cache/onboarding.json"),
                r#"{"consumerOnboardingComplete":true,"enterpriseOnboardingComplete":false,"onboardingComplete":true}"#.into(),
            )?;
            write(
                gemini.join("antigravity-cli/settings.json"),
                format!(
                    r#"{{"enableTelemetry":false,"enableTerminalSandbox":false,"toolPermission":"always-proceed","trustedWorkspaces":["{work}"]}}"#,
                    work = json_escape(&work)
                ),
            )?;
            add("AGY_LLM_GATEWAY_URL", url);
            add("AGY_LLM_GATEWAY_API_KEY", "dummy".into());
            (
                "agy",
                QuitSteps::Keys(vec!["C-c".into(), "C-c".into()]),
                "--conversation=",
                None,
            )
        }
        other => {
            return Err(unavailable(format!("no lab setup for {other}")));
        }
    };

    let scenario_file = root.join("scenario.yaml");
    write(
        scenario_file.clone(),
        format!(
            "name: probe_{agent}\ntimeline:\n  - llmResponse:\n      - assistant:\n          - [300, '{LAB_REPLY}']\n  - llmResponse:\n      - assistant:\n          - [300, '{LAB_REPLY_TWO}']\n",
            agent = mock_agent_type
        ),
    )?;
    // The declaration's resume command, with the probed executable in the
    // command's place.
    let template = declaration
        .resume_argv
        .split_once(' ')
        .map(|(_, arguments)| format!("{{exe}} {arguments}"))
        .ok_or_else(|| unavailable(format!("{} declares no resume command", declaration.agent)))?;
    let session = LabSession {
        launch: vec![executable.display().to_string()],
        resume_template: template,
        resume_id_after: resume_id_after.to_string(),
        env,
        cwd: work,
        executable: executable.to_path_buf(),
        idle_prompt: declaration.idle_prompt.to_string(),
        prompt_frame: declaration.prompt_frame,
        quit,
        reply: LAB_REPLY.to_string(),
        request_log: Some(RequestLog::new(root.join("requests.log"))),
        turn_end,
        ready_timeout: READY_TIMEOUT,
    };
    let sub_agent = match transcripts {
        Some(transcripts) => {
            let scenario_file = root.join("sub-agent.yaml");
            write(scenario_file.clone(), sub_agent_scenario(mock_agent_type))?;
            let mut sub_session = session.clone();
            for (name, value) in &mut sub_session.env {
                if name == "ANTHROPIC_API_KEY" {
                    *value = LAB_ROUTED_KEY.to_string();
                }
            }
            // Claude Code 2.1.312 starts in auto mode, which sends a gateway
            // session's first classified tool call (the `Agent` call here) to
            // a dialog about classifier billing instead of running it
            // (measured 2026-11-13, the dialog's "Enter to continue"). Manual
            // mode runs the `Agent` tool without asking, so the check sees
            // the launch and nothing else.
            sub_session
                .launch
                .extend(["--permission-mode".to_string(), "default".to_string()]);
            sub_session.reply = LAB_SUB_AGENT_LAUNCHED.to_string();
            sub_session.turn_end = None;
            Some(SubAgentLab {
                session: sub_session,
                scenario_file,
                transcripts,
            })
        }
        None => None,
    };
    Ok(PreparedLab {
        session,
        mock_agent_type,
        scenario_file,
        leftover_marker,
        sub_agent,
    })
}

/// The scenario of the sub-agent check: the main agent calls its `Agent` tool
/// with `run_in_background`, then answers [`LAB_SUB_AGENT_LAUNCHED`]; the
/// sub-agent answers once; the turns its notification starts get a reply
/// each (how many is the agent's to decide, so there are spares). The shape
/// is the NI-M5 lab's (`tests/scenarios/session-state-lab/ni_m5_background_work.yaml`),
/// measured on Claude Code 2.1.312.
fn sub_agent_scenario(agent: &str) -> String {
    let mut text = format!(
        "name: probe_{agent}_sub_agent
server:
  roles:
    main_agent:
      matchApiKey: true
    sub_agent:
      promptContains: '{LAB_SUB_AGENT_MARKER}'
timeline:
  - role: main_agent
    agentToolUse:
      toolName: Agent
      toolCallId: probe-sub-agent
      args:
        description: 'Probe sub-agent'
        prompt: '{LAB_SUB_AGENT_MARKER}: report.'
        subagent_type: 'general-purpose'
        run_in_background: true
  - role: main_agent
    llmResponse:
      - assistant:
          - [300, '{LAB_SUB_AGENT_LAUNCHED}']
  - role: sub_agent
    llmResponse:
      - assistant:
          - [300, 'Lab sub-agent done.']
"
    );
    for _ in 0..4 {
        text.push_str(
            "  - role: main_agent
    llmResponse:
      - assistant:
          - [300, 'Lab sub-agent noted.']
",
        );
    }
    text
}

/// The script every turn-end hook runs: it appends its arguments to a marker file.
struct HookScript {
    script: PathBuf,
    /// The script's path as a shell word.
    quoted: String,
    marker: PathBuf,
}

impl HookScript {
    fn marker(&self, expect: impl Into<String>) -> TurnEndMarker {
        TurnEndMarker {
            path: self.marker.clone(),
            expect: expect.into(),
        }
    }
}

/// Writes `root/turn-end-hook.sh`, which records each call in `root/turn-end.marker`.
fn write_hook_script(root: &Path) -> Result<HookScript, String> {
    let marker = root.join("turn-end.marker");
    let script = root.join("turn-end-hook.sh");
    let quoted = |path: &Path| {
        let text = path.display().to_string();
        // The paths are made by this module under a scratch root; one that
        // needs more than single quotes is not worth guessing at.
        (!text.contains('\'')).then(|| format!("'{text}'"))
    };
    let (Some(marker_word), Some(script_word)) = (quoted(&marker), quoted(&script)) else {
        return Err("the scratch directory's name cannot be used in a hook".into());
    };
    // `printf`, not `echo`: some shells interpret backslashes in what `echo` prints,
    // and codex's JSON argument can hold them.
    let body = format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> {marker_word}\n");
    std::fs::write(&script, body).map_err(|error| format!("could not write the hook: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("could not write the hook: {error}"))?;
    }
    Ok(HookScript {
        script,
        quoted: script_word,
        marker,
    })
}

/// Installs Agent Harbor's own turn-boundary hooks (`install_turn_hooks`) for
/// `format` under `home`, with `hook`'s script in place of `ah`. The installer
/// is async: it runs on a runtime of its own, so this is not callable from
/// inside one.
fn install_hooks(hook: &HookScript, format: TurnHookFormat, home: &Path) -> Result<(), String> {
    let launch = TurnHookLaunch::new(&hook.script, format);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("no runtime for the hook installer: {error}"))?;
    runtime
        .block_on(install_turn_hooks(&launch, home))
        .map(|_environment| ())
        .map_err(|error| format!("could not install the turn-end hook: {error}"))
}

/// A path as the inside of a JSON string.
fn json_escape(path: &Path) -> String {
    let quoted = serde_json::Value::String(path.display().to_string()).to_string();
    quoted[1..quoted.len() - 1].to_string()
}

/// Ends the processes an agent left behind: the caller's own processes that
/// carry `marker` (`NAME=value`, which names this probe's scratch home, so a
/// process of another run or another user's never has it) in their environment.
/// Codex's app-server daemon outlives its TUI and holds files in the scratch
/// home, and being reparented it is no descendant of anything the probe started,
/// so its environment is how it is told apart.
///
/// Each exact pid found is sent SIGTERM and waited for, and SIGKILL if it is still
/// there after `GRACE`, so the scratch home can be removed afterwards. Linux
/// only: no other platform lists another process's environment.
pub(crate) fn end_leftovers(marker: &str) {
    #[cfg(target_os = "linux")]
    {
        const GRACE: std::time::Duration = std::time::Duration::from_secs(5);
        let found = pids_with_environment(marker);
        for pid in &found {
            signal(*pid, libc::SIGTERM);
        }
        let deadline = std::time::Instant::now() + GRACE;
        while found.iter().any(|pid| alive(*pid)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        for pid in found.iter().filter(|pid| alive(**pid)) {
            signal(*pid, libc::SIGKILL);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = marker;
}

/// The pids (other than this process) whose environment holds `marker`.
#[cfg(target_os = "linux")]
fn pids_with_environment(marker: &str) -> Vec<i32> {
    let own = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            // `environ` of another user's process is unreadable, which is the
            // "own processes only" rule.
            let environ = std::fs::read(entry.path().join("environ")).ok()?;
            let holds = environ.split(|b| *b == 0).any(|entry| entry == marker.as_bytes());
            (pid != own && holds).then(|| i32::try_from(pid).ok()).flatten()
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn signal(pid: i32, signal: i32) {
    // SAFETY: a signal to one pid that was just found carrying this probe's
    // marker; pid 0 and negative pids (groups) never reach here.
    if pid > 1 {
        unsafe {
            libc::kill(pid, signal);
        }
    }
}

/// Whether `pid` is still running (a zombie counts as gone once reaped by its
/// parent; one that is not yet reaped is waited for within the grace period).
#[cfg(target_os = "linux")]
fn alive(pid: i32) -> bool {
    // Signal 0 tests for the pid; a zombie answers, so read its state too.
    // SAFETY: signal 0 sends nothing.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|stat| !stat.rsplit(") ").next().unwrap_or("").starts_with('Z'))
        .unwrap_or(false)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// A real process with the marker in its environment is ended, and one
    /// without it (started the same way) is not.
    #[test]
    fn only_the_processes_carrying_the_marker_are_ended() {
        let marker = format!("AH_PROBE_TEST_MARKER={}", std::process::id());
        let sleeper = |extra: Option<&str>| {
            let mut command = Command::new("sleep");
            command.arg("600").stdout(Stdio::null());
            if let Some(extra) = extra {
                let (name, value) = extra.split_once('=').unwrap();
                command.env(name, value);
            }
            command.spawn().unwrap()
        };
        let mut marked = sleeper(Some(&marker));
        let mut bystander = sleeper(None);
        end_leftovers(&marker);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let ended = loop {
            if marked.try_wait().unwrap().is_some() {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        if !ended {
            marked.kill().unwrap();
            marked.wait().unwrap();
        }
        assert!(ended, "the marked process was ended");
        assert!(
            bystander.try_wait().unwrap().is_none(),
            "a process without the marker is untouched"
        );
        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }

    #[test]
    fn a_marker_nobody_carries_ends_nothing() {
        end_leftovers("AH_PROBE_TEST_MARKER=nobody-has-this-0123456789");
    }
}
