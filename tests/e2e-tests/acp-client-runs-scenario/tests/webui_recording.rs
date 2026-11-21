// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A recorder driven by scripts/record-webui-fixtures.sh, not a CI test: its
// progress lines on stderr are what the script's log shows.
#![allow(clippy::disallowed_methods)]

//! The WebUI's recordings of an INTERACTIVE agent session
//! (specs/WebUI-Testing-Architecture.md WTA-AREQ13;
//! scripts/record-webui-fixtures.sh runs this once per scenario).
//!
//! The native-TUI runner (`NativeTuiHarness`, the same one
//! `dual_ui_fixture_gen` and the native-TUI matrix use) starts the real `codex`
//! or `claude` TUI in a PTY under `ah agent record`, with a scratch HOME whose
//! first-run prompts are pre-accepted. The scenario's `userInputs` are typed
//! into its composer at their `relativeTime`, each turn waits for the agent to
//! finish, and after the last one the agent is quit with its own command, so
//! the `.ahr` holds the whole interactive session: the welcome screen, the
//! typed prompts, the streaming, and the scrollback.
//!
//! The LLM is the scenario's mock behind the script's forwarding proxy
//! (`--record-llm-traffic-in-ahr`): the harness points the agent at it
//! (`with_external_proxy`) and the recorder keeps its traffic
//! (`recorder_llm_traffic`), so the GUI, TUI and RAW LLM exports all come from
//! this one run. No credentials: the key is a placeholder the proxy maps.
//!
//! Inputs (environment): `WEBUI_REC_SCENARIO` (the scenario file),
//! `WEBUI_REC_AGENT` (`codex` | `claude`), `WEBUI_REC_WORKDIR` (the prepared
//! workspace, also the agent's HOME), `WEBUI_REC_AHR` (the output),
//! `WEBUI_REC_PROXY_PORT`, `WEBUI_REC_NOTIFICATION_SOCKET`,
//! `WEBUI_REC_SESSION_ID`, optional `WEBUI_REC_MODEL` (the model the agent
//! asks for: the one the scenario's mock serves) and `WEBUI_REC_COLS` /
//! `WEBUI_REC_ROWS`.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::NativeTuiHarnessBuilder;
use acp_client_runs_scenario::test_harness::TestHarness;
use ah_scenario_format::{Scenario, TimelineEvent, extract_prompt_from_input_content};
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is not set (see the module docs)"))
}

/// The scenario's typed inputs for a terminal, in timeline order:
/// `(relativeTime ms, text)`. Inputs addressed to a role (a sub-agent) or to
/// another surface (`target: webui|cli`) are not typed here.
fn user_inputs(scenario_path: &std::path::Path) -> Result<Vec<(u64, String)>> {
    let scenario = Scenario::from_file(scenario_path)
        .with_context(|| format!("load {}", scenario_path.display()))?;
    let mut inputs = Vec::new();
    for tagged in scenario.timeline.iter().filter(|tagged| tagged.role.is_none()) {
        if let TimelineEvent::UserInputs { user_inputs } = &tagged.event {
            for entry in user_inputs {
                if entry.target.as_deref().is_some_and(|target| target != "tui") {
                    continue;
                }
                if let Some(text) = extract_prompt_from_input_content(&entry.input) {
                    inputs.push((entry.relative_time, text));
                }
            }
        }
    }
    anyhow::ensure!(!inputs.is_empty(), "the scenario has no userInputs");
    Ok(inputs)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by scripts/record-webui-fixtures.sh with WEBUI_REC_* set"]
async fn record_interactive_session_for_the_webui() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let scenario_path = PathBuf::from(env("WEBUI_REC_SCENARIO")?);
    let agent_type = match env("WEBUI_REC_AGENT")?.as_str() {
        "codex" => AgentType::Codex,
        "claude" => AgentType::ClaudeCode,
        other => anyhow::bail!("WEBUI_REC_AGENT: no interactive recording for {other}"),
    };
    let working_dir = PathBuf::from(env("WEBUI_REC_WORKDIR")?);
    let ahr = PathBuf::from(env("WEBUI_REC_AHR")?);
    let proxy_port: u16 = env("WEBUI_REC_PROXY_PORT")?.parse().context("WEBUI_REC_PROXY_PORT")?;
    let socket = PathBuf::from(env("WEBUI_REC_NOTIFICATION_SOCKET")?);
    let session_id = env("WEBUI_REC_SESSION_ID")?;
    let cols = std::env::var("WEBUI_REC_COLS").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let rows = std::env::var("WEBUI_REC_ROWS").ok().and_then(|v| v.parse().ok()).unwrap_or(36);
    let inputs = user_inputs(&scenario_path)?;

    let mut builder = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(agent_type)
        .working_dir(working_dir)
        .with_external_proxy(proxy_port)
        .timeout(Duration::from_secs(240))
        .idle_timeout(Duration::from_secs(30))
        .capture_terminal_output(true)
        .use_recorder(true)
        .recorder_size(cols, rows)
        .recorder_llm_traffic(socket, session_id)
        .ahr_output_file(&ahr);
    // Codex's interactive TUI is the runner's question-flow launch (otherwise
    // it starts Codex's ACP server). Claude Code's TUI is its plain launch: its
    // question pipe would take the welcome screen and the slash-command popup
    // for questions and answer them.
    if matches!(agent_type, AgentType::Codex) {
        builder = builder.native_tui_auto_answer(true);
    }
    if let Ok(model) = std::env::var("WEBUI_REC_MODEL") {
        builder = builder.native_model(model);
    }
    let mut harness = builder.build().await?;

    // Each input at its relativeTime (from the start of the session), and
    // never before the previous turn has finished.
    let started = Instant::now();
    let mut outcome = Ok(());
    for (at_ms, text) in &inputs {
        let due = started + Duration::from_millis(*at_ms);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            tokio::time::sleep(wait).await;
        }
        eprintln!(
            "webui-recording: typing input at {at_ms} ms ({} chars)",
            text.len()
        );
        if let Err(error) = harness.send_prompt(text).await {
            outcome = Err(error.context(format!("the turn of the input at {at_ms} ms")));
            break;
        }
    }
    if outcome.is_ok() {
        // Let the last turn's output settle on screen, then quit like a person.
        tokio::time::sleep(Duration::from_secs(2)).await;
        if let Err(error) = harness.quit_native_tui(Duration::from_secs(30)).await {
            eprintln!("webui-recording: WARN the agent did not quit by itself: {error:#}");
        }
    }
    harness.cleanup().await.ok();
    outcome?;

    anyhow::ensure!(ahr.exists(), "the recorder wrote no {}", ahr.display());
    eprintln!("webui-recording: wrote {}", ahr.display());
    Ok(())
}
