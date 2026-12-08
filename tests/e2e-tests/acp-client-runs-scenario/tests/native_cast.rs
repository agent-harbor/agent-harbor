// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A recorder driven by scripts/record-native-casts.sh, not a CI test: its
// progress lines on stderr are what the script's log shows.
#![allow(clippy::disallowed_methods)]

//! Native-TUI casts: one real agent TUI, recorded in real time
//! (specs/WebUI-Testing-Architecture.md, "Native casts").
//!
//! The native-TUI runner (`NativeTuiHarness`, the one the native-TUI matrix
//! and `webui_recording` use) starts the agent's own TUI in a PTY under
//! `ah agent record`, with a scratch HOME and the scenario's mock LLM behind
//! the deterministic proxy. No credentials: every key is a placeholder.
//! The recorder keeps every PTY chunk with its timestamp; the script turns
//! the `.ahr` into an asciicast v2 without moving any of them.
//!
//! Two kinds of run (`NATIVE_CAST_KIND`):
//!
//! - `session`: the scenario's `userInputs` are typed into the composer at
//!   their `relativeTime`, each turn runs to its end, then the agent quits.
//! - `idle`: the TUI starts and sits idle, then the first input is typed one
//!   key at a time (never submitted), then the agent quits.
//!
//! Inputs (environment): `NATIVE_CAST_AGENT` (the `AgentType` name the
//! matrix uses: `claude`, `codex`, `copilot`, `gemini`, `goose`, `grok`,
//! `amp`, `cursor`, `opencode`, `qwen`, `minimax`, `agy`),
//! `NATIVE_CAST_SCENARIO`, `NATIVE_CAST_WORKDIR` (the prepared workspace, also
//! the agent's HOME), `NATIVE_CAST_AHR` (the output), `NATIVE_CAST_KIND`, and
//! optional `NATIVE_CAST_COLS` / `NATIVE_CAST_ROWS` (default 120x40),
//! `NATIVE_CAST_IDLE_SECS` (default 8), `NATIVE_CAST_PROXY_PORT` (an external
//! proxy instead of the runner's own) and `NATIVE_CAST_MODEL` (the model the
//! agent asks for).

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

fn agent_type(name: &str) -> Result<AgentType> {
    Ok(match name {
        "claude" => AgentType::ClaudeCode,
        "codex" => AgentType::Codex,
        "copilot" => AgentType::Copilot,
        "gemini" => AgentType::Gemini,
        "goose" => AgentType::Goose,
        "grok" => AgentType::Grok,
        "amp" => AgentType::Amp,
        "cursor" => AgentType::Cursor,
        "opencode" => AgentType::OpenCode,
        "qwen" => AgentType::Qwen,
        "minimax" => AgentType::MinimaxCode,
        "agy" => AgentType::AntiGravity,
        other => anyhow::bail!("NATIVE_CAST_AGENT: no native cast for {other}"),
    })
}

/// The scenario's typed inputs for a terminal, in timeline order:
/// `(relativeTime ms, text)`, as `webui_recording` reads them.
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
                // One line, as a person types it: a folded YAML scalar ends
                // in a newline, which an Ink composer refuses as a control
                // character (and would submit early elsewhere).
                if let Some(text) = extract_prompt_from_input_content(&entry.input) {
                    inputs.push((
                        entry.relative_time,
                        text.split_whitespace().collect::<Vec<_>>().join(" "),
                    ));
                }
            }
        }
    }
    anyhow::ensure!(!inputs.is_empty(), "the scenario has no userInputs");
    Ok(inputs)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by scripts/record-native-casts.sh with NATIVE_CAST_* set"]
async fn record_native_cast() -> Result<()> {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let scenario_path = PathBuf::from(env("NATIVE_CAST_SCENARIO")?);
    let agent = agent_type(&env("NATIVE_CAST_AGENT")?)?;
    let working_dir = PathBuf::from(env("NATIVE_CAST_WORKDIR")?);
    let ahr = PathBuf::from(env("NATIVE_CAST_AHR")?);
    let idle = match env("NATIVE_CAST_KIND")?.as_str() {
        "session" => false,
        "idle" => true,
        other => anyhow::bail!("NATIVE_CAST_KIND: {other} is neither session nor idle"),
    };
    let number = |name: &str, default: u64| {
        std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    };
    let cols = number("NATIVE_CAST_COLS", 120) as u16;
    let rows = number("NATIVE_CAST_ROWS", 40) as u16;
    let idle_secs = number("NATIVE_CAST_IDLE_SECS", 8);
    let inputs = user_inputs(&scenario_path)?;

    let mut builder = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(agent)
        .working_dir(working_dir)
        .timeout(Duration::from_secs(300))
        .idle_timeout(Duration::from_secs(60))
        .capture_terminal_output(true)
        .use_recorder(true)
        .recorder_size(cols, rows)
        .ahr_output_file(&ahr);
    // Claude Code's TUI is its plain launch: the question pipe would take its
    // welcome screen and slash popup for questions (webui_recording). Every
    // other agent runs with the pipe answering its approval prompts, the way
    // the native-TUI matrix drives it (for Codex that is also what launches
    // its TUI rather than its ACP server). Goose's piped launch bakes the
    // first prompt into its command line, so its idle run is the plain TUI.
    let plain = matches!(agent, AgentType::ClaudeCode) || (idle && agent == AgentType::Goose);
    if !plain {
        builder = builder.native_tui_auto_answer(true);
    }
    // A scenario that routes its roles on the API key (Codex's and Claude
    // Code's all_events) is served by the script's forwarding proxy, which
    // maps the runner's placeholder key to the main agent's, as
    // record-webui-fixtures.sh does; the agent asks for the model it serves.
    if let Some(port) = std::env::var("NATIVE_CAST_PROXY_PORT").ok().and_then(|v| v.parse().ok()) {
        builder = builder.with_external_proxy(port);
    }
    if let Ok(model) = std::env::var("NATIVE_CAST_MODEL") {
        builder = builder.native_model(model);
    }
    let mut harness = builder.build().await?;

    let started = Instant::now();
    let outcome: Result<()> = async {
        if idle {
            harness.start_native_tui().await?;
            tokio::time::sleep(Duration::from_secs(idle_secs)).await;
            let text = &inputs[0].1;
            eprintln!(
                "native-cast: typing {} chars (not submitted)",
                text.chars().count()
            );
            harness.type_into_native_tui(text, Duration::from_millis(45)).await?;
            tokio::time::sleep(Duration::from_secs(3)).await;
            return Ok(());
        }
        // Start the TUI and let it reach its composer before the first input:
        // an agent busy with first-run work (OpenCode migrates its database)
        // drops keys typed meanwhile. Goose's launch carries the first input.
        if agent != AgentType::Goose {
            harness.start_native_tui().await?;
            let deadline = Instant::now() + Duration::from_secs(90);
            while Instant::now() < deadline {
                let screen = harness.native_tui_screen().unwrap_or_default();
                if harness.is_composer_ready_on_screen(&screen) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        // Each input at its relativeTime (from the start of the session), and
        // never before the previous turn has finished.
        for (at_ms, text) in &inputs {
            let due = started + Duration::from_millis(*at_ms);
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                tokio::time::sleep(wait).await;
            }
            eprintln!(
                "native-cast: typing input at {at_ms} ms ({} chars)",
                text.len()
            );
            harness
                .send_prompt(text)
                .await
                .with_context(|| format!("the turn of the input at {at_ms} ms"))?;
        }
        // The turn can outlast the runner's own wait (an approval the pipe
        // answers after it, a sub-agent finishing): quit only once the screen
        // has been still for a while.
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut last = harness.native_tui_screen();
        let mut still_since = Instant::now();
        while Instant::now() < deadline && still_since.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = harness.native_tui_screen();
            if now != last {
                last = now;
                still_since = Instant::now();
            }
        }
        Ok(())
    }
    .await;

    // Quit like a person: the agent's own command where the runner knows it,
    // its interrupt key otherwise.
    if let Err(error) = harness.quit_native_tui(Duration::from_secs(20)).await {
        eprintln!("native-cast: no quit command ({error:#}); interrupting");
        let _ = harness.type_into_native_tui("\u{3}", Duration::from_millis(500)).await;
        let _ = harness.type_into_native_tui("\u{3}", Duration::from_millis(500)).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while harness.native_tui_is_running() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    harness.cleanup().await.ok();
    outcome?;

    anyhow::ensure!(ahr.exists(), "the recorder wrote no {}", ahr.display());
    eprintln!(
        "native-cast: wrote {} after {:.1}s",
        ahr.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
