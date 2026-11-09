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
//! Every endpoint is loopback and every credential a dummy: the agent cannot
//! reach a provider from here.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::declaration::LiveUpgradeDeclaration;
use crate::probe::{ProbeCheck, ProbeUnavailable};
use crate::probe_screen::{LabSession, QuitSteps};

/// The one-turn scenario every agent runs: its first answer is the reply the
/// checks look for on the screen.
pub const LAB_REPLY: &str = "Lab reply.";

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

    let (mock_agent_type, quit, resume_id_after, leftover_marker) = match declaration.agent {
        "claude-code" => {
            // Onboarding, the API key and the project trust are pre-answered, so
            // the first screen is the prompt.
            let config = root.join("claude");
            write(
                config.join(".claude.json"),
                format!(
                    r#"{{"hasCompletedOnboarding":true,"theme":"dark","customApiKeyResponses":{{"approved":["dummy-key-0000000000"],"rejected":[]}},"projects":{{"{work}":{{"hasTrustDialogAccepted":true,"allowedTools":[]}}}}}}"#,
                    work = json_escape(&work)
                ),
            )?;
            add("CLAUDE_CONFIG_DIR", config.display().to_string());
            add("ANTHROPIC_BASE_URL", url);
            add(
                "ANTHROPIC_API_KEY",
                "sk-ant-lab-dummy-key-0000000000".into(),
            );
            add("DISABLE_AUTOUPDATER", "1".into());
            add("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".into());
            ("claude", QuitSteps::Text("/exit".into()), "--resume ", None)
        }
        "codex" => {
            let codex = root.join("codex");
            write(
                codex.join("config.toml"),
                format!(
                    "model = \"mock-model\"\nmodel_provider = \"mock\"\napproval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n[model_providers.mock]\nname = \"mock\"\nbase_url = \"{url}/v1\"\nwire_api = \"responses\"\nenv_key = \"MOCK_API_KEY\"\n[projects.{work:?}]\ntrust_level = \"trusted\"\n",
                    work = work.display().to_string()
                ),
            )?;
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
            let grok = root.join("grok");
            write(
                grok.join("config.toml"),
                format!(
                    "[ui]\npermission_mode = \"always-approve\"\nyolo = true\n[hints]\nproject_picker_disabled = true\n[endpoints]\nmodels_base_url = \"{url}/v1\"\n[model.\"grok-4.7\"]\nmodel = \"grok-4.7\"\nbase_url = \"{url}/v1\"\napi_backend = \"responses\"\nenv_key = \"XAI_API_KEY\"\n"
                ),
            )?;
            add("GROK_HOME", grok.display().to_string());
            add("XAI_API_KEY", "dummy".into());
            ("grok", QuitSteps::Text("/exit".into()), "--resume ", None)
        }
        "opencode" => {
            let xdg = root.join("xdg");
            for sub in ["config", "data", "state", "cache"] {
                std::fs::create_dir_all(xdg.join(sub)).map_err(setup)?;
            }
            write(
                work.join("opencode.json"),
                format!(
                    r#"{{"$schema":"https://opencode.ai/config.json","provider":{{"mock":{{"npm":"@ai-sdk/openai-compatible","name":"mock","options":{{"baseURL":"{url}/v1","apiKey":"dummy"}},"models":{{"mock-model":{{"name":"mock-model"}}}}}}}},"model":"mock/mock-model"}}"#
                ),
            )?;
            for (name, sub) in [
                ("XDG_CONFIG_HOME", "config"),
                ("XDG_DATA_HOME", "data"),
                ("XDG_STATE_HOME", "state"),
                ("XDG_CACHE_HOME", "cache"),
            ] {
                add(name, xdg.join(sub).display().to_string());
            }
            ("opencode", QuitSteps::Text("/exit".into()), "-s ", None)
        }
        "agy" => {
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
            "name: probe_{agent}\ntimeline:\n  - llmResponse:\n      - assistant:\n          - [300, '{LAB_REPLY}']\n",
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
    Ok(PreparedLab {
        session: LabSession {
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
            ready_timeout: READY_TIMEOUT,
        },
        mock_agent_type,
        scenario_file,
        leftover_marker,
    })
}

/// A path as the inside of a JSON string.
fn json_escape(path: &Path) -> String {
    let quoted = serde_json::Value::String(path.display().to_string()).to_string();
    quoted[1..quoted.len() - 1].to_string()
}

/// Ends every process of the caller's own that carries `marker` (`NAME=value`)
/// in its environment: what an agent left behind that the terminal's end did not
/// take with it. Only exact pids found this way are signalled. Linux only; no
/// other platform lists another process's environment.
pub fn end_leftovers(marker: &str) {
    #[cfg(target_os = "linux")]
    {
        let own = std::process::id();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(environ) = std::fs::read(entry.path().join("environ")) else {
                continue;
            };
            if pid != own && environ.split(|b| *b == 0).any(|entry| entry == marker.as_bytes()) {
                if let Ok(pid) = i32::try_from(pid) {
                    // SAFETY: SIGTERM to a pid just found carrying this lab's
                    // marker, which only processes the lab started have.
                    unsafe {
                        libc::kill(pid, libc::SIGTERM);
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = marker;
}
