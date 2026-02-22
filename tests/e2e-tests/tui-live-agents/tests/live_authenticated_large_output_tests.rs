// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live authenticated scenarios for real Claude + Codex sessions.
//!
//! Coverage:
//! - Numeric vertical output (1..1000 and 1..5000)
//! - Structured payloads (code block, JSON, multiline symbols)
//! - Scroll interaction in each agent pane
//! - Full scrollback copy and payload verification
//! - Paste-back liveness in dashboard draft input

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::time::sleep;
use tui_live_agents::authenticated::{
    AgentSelection, OutputSentinel, artifact_path_with_size, assert_scroll_changes_viewport,
    contains_vertical_sequence, copy_full_scrollback, copy_partial_selection_with_drag_semantics,
    create_artifact_dir, launch_agents_with_prompt, paste_back_liveness_check, persist_harness_log,
    spawn_authenticated_dashboard, spawn_authenticated_dashboard_with_tui_args,
    wait_for_output_sentinel, write_artifact_text,
};

const AGENT_SELECTIONS_DUAL: [AgentSelection; 2] = [
    AgentSelection::new("claude", 1),
    AgentSelection::new("codex", 1),
];
const AGENT_SELECTIONS_CODEX_ONLY: [AgentSelection; 2] = [
    AgentSelection::new("claude", 0),
    AgentSelection::new("codex", 1),
];
const DASHBOARD_METADATA_TIMEOUT: Duration = Duration::from_secs(120);
const DASHBOARD_POLL_INTERVAL: Duration = Duration::from_millis(300);
const STAGE_SENTINEL_OCCURRENCES: usize = 2;
const SECTION_B_TIMEOUT: Duration = Duration::from_secs(180);
const SECTION_P_TIMEOUT: Duration = Duration::from_secs(240);

#[derive(Clone, Copy)]
struct AuthScenario {
    test_name: &'static str,
    prompt: &'static str,
    output_sentinel: &'static str,
    output_sentinel_occurrences: usize,
    output_timeout: Duration,
    selection_probe: Option<SelectionProbe>,
    expectation: ScenarioExpectation,
}

#[derive(Clone, Copy)]
struct SelectionProbe {
    select_down_lines: usize,
}

#[derive(Clone, Copy)]
enum ScenarioExpectation {
    VerticalRange { start: u32, end: u32 },
    ContainsAll(&'static [&'static str]),
    ContainsAllCompact(&'static [&'static str]),
}

impl ScenarioExpectation {
    fn requires_strict_scroll_check(self) -> bool {
        matches!(self, ScenarioExpectation::VerticalRange { .. })
    }
}

const SCENARIO_NUMBERS_1000: AuthScenario = AuthScenario {
    test_name: "live_authenticated_numbers_1000_copy_scroll_paste",
    prompt: "print 1 - 1000 vertically\nDo not use shell commands or tools.\nOutput every number as plain text, one per line, in order.\nDo not summarize.\nDo not include any extra text.",
    output_sentinel: "\n1000\n",
    output_sentinel_occurrences: 1,
    output_timeout: Duration::from_secs(600),
    selection_probe: None,
    expectation: ScenarioExpectation::VerticalRange {
        start: 1,
        end: 1000,
    },
};

const SCENARIO_NUMBERS_5000: AuthScenario = AuthScenario {
    test_name: "live_authenticated_numbers_5000_copy_scroll_paste",
    prompt: "print 1 - 5000 vertically\nDo not use shell commands or tools.\nOutput every number as plain text, one per line, in order.\nDo not summarize.\nDo not include any extra text.",
    output_sentinel: "\n5000\n",
    output_sentinel_occurrences: 1,
    output_timeout: Duration::from_secs(900),
    selection_probe: None,
    expectation: ScenarioExpectation::VerticalRange {
        start: 1,
        end: 5000,
    },
};

const SCENARIO_CODE_BLOCK: AuthScenario = AuthScenario {
    test_name: "live_authenticated_code_block_copy_scroll_paste",
    prompt: r#"Print exactly this and nothing else:
AUTH-CODE-BLOCK-START
```text
line-one
line-two
line-three
```
AUTH-CODE-BLOCK-END"#,
    output_sentinel: "AUTH-CODE-BLOCK-END",
    output_sentinel_occurrences: 2,
    output_timeout: Duration::from_secs(420),
    selection_probe: None,
    expectation: ScenarioExpectation::ContainsAll(&[
        "AUTH-CODE-BLOCK-START",
        "```text",
        "line-two",
        "AUTH-CODE-BLOCK-END",
    ]),
};

const SCENARIO_JSON: AuthScenario = AuthScenario {
    test_name: "live_authenticated_json_blob_copy_scroll_paste",
    prompt: r#"Print exactly this JSON object and nothing else:
{"suite":"auth-live","kind":"json","data":[1,2,3,4],"sentinel":"AUTH-JSON-SENTINEL"}"#,
    output_sentinel: "AUTH-JSON-SENTINEL",
    output_sentinel_occurrences: 2,
    output_timeout: Duration::from_secs(420),
    selection_probe: None,
    expectation: ScenarioExpectation::ContainsAllCompact(&[
        "AUTH-JSON-SENTINEL",
        "\"suite\":\"auth-live\"",
        "\"kind\":\"json\"",
        "\"data\":[1,2,3,4]",
    ]),
};

const SCENARIO_SYMBOLS: AuthScenario = AuthScenario {
    test_name: "live_authenticated_multiline_symbols_copy_scroll_paste",
    prompt: r#"Print exactly these lines and nothing else:
AUTH-SYMBOLS-START
[]{}()<>+-=*/\|~!@#$%^&*_:
SYMBOL-LINE-TWO: ?.,;:'"`
AUTH-SYMBOLS-END"#,
    output_sentinel: "AUTH-SYMBOLS-END",
    output_sentinel_occurrences: 2,
    output_timeout: Duration::from_secs(420),
    selection_probe: None,
    expectation: ScenarioExpectation::ContainsAll(&[
        "AUTH-SYMBOLS-START",
        "[]{}()<>+-=*/\\|~!@#$%^&*_:",
        "AUTH-SYMBOLS-END",
    ]),
};

const SCENARIO_SELECTION_PARITY_1000: AuthScenario = AuthScenario {
    test_name: "live_authenticated_selection_semantics_numbers_1000_copy_scroll_paste",
    prompt: "print 1 - 1000 vertically\nDo not use shell commands or tools.\nOutput every number as plain text, one per line, in order.\nDo not summarize.\nDo not include any extra text.",
    output_sentinel: "\n1000\n",
    output_sentinel_occurrences: 1,
    output_timeout: Duration::from_secs(600),
    selection_probe: Some(SelectionProbe {
        select_down_lines: 120,
    }),
    expectation: ScenarioExpectation::VerticalRange {
        start: 1,
        end: 1000,
    },
};

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_numbers_1000_copy_scroll_paste() {
    run_scenario(SCENARIO_NUMBERS_1000).await;
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_numbers_5000_copy_scroll_paste() {
    run_scenario(SCENARIO_NUMBERS_5000).await;
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_code_block_copy_scroll_paste() {
    run_scenario(SCENARIO_CODE_BLOCK).await;
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_json_blob_copy_scroll_paste() {
    run_scenario(SCENARIO_JSON).await;
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_multiline_symbols_copy_scroll_paste() {
    run_scenario(SCENARIO_SYMBOLS).await;
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_selection_semantics_numbers_1000_copy_scroll_paste() {
    run_scenario(SCENARIO_SELECTION_PARITY_1000).await;
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_dashboard_reflects_repo_branch_roundtrip() {
    if let Err(err) = run_repo_branch_roundtrip_inner().await {
        panic!("{err:#}");
    }
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_section_b_task_card_ux_manual() {
    if let Err(err) = run_section_b_task_card_ux_inner().await {
        panic!("{err:#}");
    }
}

#[tokio::test]
#[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
async fn live_authenticated_section_p_arena_lifecycle_manual() {
    if let Err(err) = run_section_p_arena_lifecycle_inner().await {
        panic!("{err:#}");
    }
}

async fn run_scenario(scenario: AuthScenario) {
    if let Err(err) = run_scenario_inner(scenario).await {
        panic!("{err:#}");
    }
}

async fn run_scenario_inner(scenario: AuthScenario) -> Result<()> {
    let artifact_dir = create_artifact_dir(scenario.test_name)?;
    let Some(harness) = spawn_authenticated_dashboard(scenario.test_name, &artifact_dir).await?
    else {
        return Ok(());
    };

    let test_result = run_scenario_with_harness(&harness, scenario, &artifact_dir).await;
    persist_harness_log(&harness, &artifact_dir);
    let _ = harness.teardown();
    let _ = cleanup_external_agent_tmux_server(&artifact_dir);

    test_result.with_context(|| format!("artifacts: {}", artifact_dir.display()))
}

async fn run_scenario_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    scenario: AuthScenario,
    artifact_dir: &std::path::Path,
) -> Result<()> {
    let agent_selections = configured_agent_selections();
    let launch =
        launch_agents_with_prompt(harness, agent_selections, scenario.prompt, artifact_dir)
            .await
            .with_context(|| format!("launch agents for scenario {}", scenario.test_name))?;

    let mut copied_payloads = Vec::new();
    for (index, target) in launch.agent_targets.iter().enumerate() {
        let history = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            *target,
            OutputSentinel::new(
                scenario.output_sentinel,
                scenario.output_sentinel_occurrences,
            ),
            scenario.output_timeout,
            artifact_dir,
            &format!(
                "window-{}-{}-pane-{}",
                index + 1,
                target.window,
                target.pane
            ),
        )
        .await
        .with_context(|| {
            format!(
                "wait output sentinel in agent pane {}.{}",
                target.window, target.pane
            )
        })?;
        let _ = write_artifact_text(
            artifact_dir,
            &format!(
                "window-{}-{}-pane-{}-sentinel-history.txt",
                index + 1,
                target.window,
                target.pane
            ),
            &history,
        );

        if scenario.expectation.requires_strict_scroll_check() {
            assert_scroll_changes_viewport(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                *target,
                artifact_dir,
                &format!(
                    "window-{}-{}-pane-{}",
                    index + 1,
                    target.window,
                    target.pane
                ),
            )
            .await
            .with_context(|| {
                format!(
                    "scroll assertion for agent pane {}.{}",
                    target.window, target.pane
                )
            })?;
        }

        if let Some(selection_probe) = scenario.selection_probe {
            let drag_semantic_copy = copy_partial_selection_with_drag_semantics(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                *target,
                selection_probe.select_down_lines,
                artifact_dir,
                &format!(
                    "window-{}-{}-pane-{}",
                    index + 1,
                    target.window,
                    target.pane
                ),
            )
            .with_context(|| {
                format!(
                    "drag-semantic partial copy for agent pane {}.{}",
                    target.window, target.pane
                )
            })?;

            assert_partial_selection_matches_expectation(
                &drag_semantic_copy,
                scenario.expectation,
                &format!("window-{}-pane-{}", target.window, target.pane),
                artifact_dir,
            )?;
        }

        let copied = copy_full_scrollback(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            *target,
            artifact_dir,
            &format!(
                "window-{}-{}-pane-{}",
                index + 1,
                target.window,
                target.pane
            ),
        )
        .with_context(|| {
            format!(
                "copy full scrollback for agent pane {}.{}",
                target.window, target.pane
            )
        })?;

        assert_payload_matches_expectation(
            &copied,
            scenario.expectation,
            &format!("window-{}-pane-{}", target.window, target.pane),
            artifact_dir,
        )?;

        copied_payloads.push(copied);
    }

    let Some(primary_payload) = copied_payloads.first() else {
        bail!(
            "no copied payloads collected for scenario {}",
            scenario.test_name
        );
    };

    let paste_sentinel = format!("PASTE-SENTINEL-{}", scenario.test_name);
    paste_back_liveness_check(
        harness,
        launch.dashboard_target,
        primary_payload,
        &paste_sentinel,
        artifact_dir,
    )
    .await
    .with_context(|| format!("paste-back liveness check for {}", scenario.test_name))?;

    let summary = format!(
        "scenario={} dashboard_target={:?} agent_tmux_socket={} agent_tmux_session={} agent_targets={:?}",
        scenario.test_name,
        launch.dashboard_target,
        launch.agent_tmux_socket,
        launch.agent_tmux_session,
        launch.agent_targets
    );
    let _ = write_artifact_text(artifact_dir, "summary.txt", &summary);
    Ok(())
}

fn configured_agent_selections() -> &'static [AgentSelection] {
    let mode = std::env::var("AH_LIVE_AUTH_PROVIDER_MODE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mode.as_str() {
        "codex-only" => &AGENT_SELECTIONS_CODEX_ONLY,
        _ => &AGENT_SELECTIONS_DUAL,
    }
}

fn assert_partial_selection_matches_expectation(
    payload: &str,
    expectation: ScenarioExpectation,
    label: &str,
    artifact_dir: &std::path::Path,
) -> Result<()> {
    if payload.trim().is_empty() {
        let failure_path = write_artifact_text(
            artifact_dir,
            &format!("{label}-partial-selection-empty.txt"),
            payload,
        )?;
        bail!(
            "{label} drag-semantic partial copy was empty; payload: {}",
            artifact_path_with_size(&failure_path)
        );
    }

    let non_empty_lines = payload.lines().filter(|line| !line.trim().is_empty()).count();
    if non_empty_lines < 8 {
        let failure_path = write_artifact_text(
            artifact_dir,
            &format!("{label}-partial-selection-too-small.txt"),
            payload,
        )?;
        bail!(
            "{label} drag-semantic partial copy had too few lines ({non_empty_lines}); payload: {}",
            artifact_path_with_size(&failure_path)
        );
    }

    if let ScenarioExpectation::VerticalRange { start, end } = expectation {
        let sample_end = start.saturating_add(40).min(end);
        if !contains_vertical_sequence(payload, start, sample_end) {
            let failure_path = write_artifact_text(
                artifact_dir,
                &format!("{label}-partial-selection-sequence-failure.txt"),
                payload,
            )?;
            bail!(
                "{label} drag-semantic partial copy missing vertical sequence {start}..{sample_end}; payload: {}",
                artifact_path_with_size(&failure_path)
            );
        }
    }

    Ok(())
}

fn assert_payload_matches_expectation(
    payload: &str,
    expectation: ScenarioExpectation,
    label: &str,
    artifact_dir: &std::path::Path,
) -> Result<()> {
    match expectation {
        ScenarioExpectation::VerticalRange { start, end } => {
            if !contains_vertical_sequence(payload, start, end) {
                let failure_path = write_artifact_text(
                    artifact_dir,
                    &format!("{label}-vertical-sequence-failure.txt"),
                    payload,
                )?;
                bail!(
                    "{label} missing contiguous vertical sequence {start}..{end}; payload: {}",
                    artifact_path_with_size(&failure_path)
                );
            }
        }
        ScenarioExpectation::ContainsAll(tokens) => {
            for token in tokens {
                if !payload.contains(token) {
                    let failure_path = write_artifact_text(
                        artifact_dir,
                        &format!("{label}-token-failure.txt"),
                        payload,
                    )?;
                    bail!(
                        "{label} missing token '{token}'; payload: {}",
                        artifact_path_with_size(&failure_path)
                    );
                }
            }
        }
        ScenarioExpectation::ContainsAllCompact(tokens) => {
            let compact_payload: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
            for token in tokens {
                if !compact_payload.contains(token) {
                    let failure_path = write_artifact_text(
                        artifact_dir,
                        &format!("{label}-token-failure.txt"),
                        payload,
                    )?;
                    bail!(
                        "{label} missing token '{token}' in whitespace-compact payload; payload: {}",
                        artifact_path_with_size(&failure_path)
                    );
                }
            }
        }
    }
    Ok(())
}

async fn run_repo_branch_roundtrip_inner() -> Result<()> {
    let test_name = "live_authenticated_dashboard_reflects_repo_branch_roundtrip";
    let artifact_dir = create_artifact_dir(test_name)?;
    let Some(harness) = spawn_authenticated_dashboard(test_name, &artifact_dir).await? else {
        return Ok(());
    };

    let test_result = run_repo_branch_roundtrip_with_harness(&harness, &artifact_dir).await;
    persist_harness_log(&harness, &artifact_dir);
    let _ = harness.teardown();
    let _ = cleanup_external_agent_tmux_server(&artifact_dir);

    test_result.with_context(|| format!("artifacts: {}", artifact_dir.display()))
}

async fn run_section_b_task_card_ux_inner() -> Result<()> {
    let test_name = "live_authenticated_section_b_task_card_ux_manual";
    let artifact_dir = create_artifact_dir(test_name)?;
    let Some(harness) = spawn_authenticated_dashboard_with_tui_args(
        test_name,
        &artifact_dir,
        &["--non-interactive"],
    )
    .await?
    else {
        return Ok(());
    };

    let test_result = run_section_b_task_card_ux_with_harness(&harness, &artifact_dir).await;
    persist_harness_log(&harness, &artifact_dir);
    let _ = harness.teardown();
    let _ = cleanup_external_agent_tmux_server(&artifact_dir);

    test_result.with_context(|| format!("artifacts: {}", artifact_dir.display()))
}

async fn run_section_p_arena_lifecycle_inner() -> Result<()> {
    let test_name = "live_authenticated_section_p_arena_lifecycle_manual";
    let artifact_dir = create_artifact_dir(test_name)?;
    let Some(harness) = spawn_authenticated_dashboard(test_name, &artifact_dir).await? else {
        return Ok(());
    };

    let test_result = run_section_p_arena_lifecycle_with_harness(&harness, &artifact_dir).await;
    persist_harness_log(&harness, &artifact_dir);
    let _ = harness.teardown();
    let _ = cleanup_external_agent_tmux_server(&artifact_dir);

    test_result.with_context(|| format!("artifacts: {}", artifact_dir.display()))
}

async fn run_section_b_task_card_ux_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    // DS-018: running action is visible on active task card.
    let ds018_prompt = [
        "Verify running-to-completed dashboard action transition.",
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 8",
        "echo DSB018_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch_ds018 = launch_agents_with_prompt(
        harness,
        &AGENT_SELECTIONS_CODEX_ONLY,
        &ds018_prompt,
        artifact_dir,
    )
    .await
    .context("launch DS-018 running/completed transition scenario")?;
    let running_capture = wait_dashboard_for_any_text(
        harness,
        launch_ds018.dashboard_target,
        &["Interrupt", "Stop"],
        "section-b-ds018-running-action",
        artifact_dir,
        SECTION_B_TIMEOUT,
    )
    .await
    .context("wait dashboard for running action label (Interrupt/Stop)")?;
    let _ = write_artifact_text(
        artifact_dir,
        "section-b-ds018-running-capture.txt",
        &running_capture,
    );

    // DS-019: one-line meaningful summary.
    let ds019_expected = "List all rust files in the src directory";
    let ds019_prompt = ds019_expected.to_string();
    run_single_card_title_probe(
        harness,
        artifact_dir,
        "section-b-ds019",
        ds019_prompt.as_str(),
        ds019_expected,
    )
    .await
    .context("verify DS-019 one-line title summary")?;

    // DS-020/080/081: skip generic opener and request phrase; prefer actionable sentence.
    let ds020_expected = "List all rust files in the src directory";
    let ds020_prompt = ["Please help me with the following task:", ds020_expected].join("\n");
    let ds020_capture = run_single_card_title_probe(
        harness,
        artifact_dir,
        "section-b-ds020-ds080-ds081",
        &ds020_prompt,
        ds020_expected,
    )
    .await
    .context("verify DS-020/080/081 actionable summary selection")?;
    if ds020_capture.contains("Please help me with the following task") {
        bail!("dashboard still surfaces generic opener text as a title in DS-020/080/081 capture");
    }

    // DS-021: markdown/list prefix stripped.
    let ds021_expected = "find all TODO comments";
    let ds021_prompt = " - find all TODO comments".to_string();
    let ds021_capture = run_single_card_title_probe(
        harness,
        artifact_dir,
        "section-b-ds021",
        ds021_prompt.as_str(),
        ds021_expected,
    )
    .await
    .context("verify DS-021 markdown/list prefix stripping")?;
    if ds021_capture.contains("- find all TODO comments") {
        bail!("dashboard title still includes markdown list prefix for DS-021");
    }

    // DS-243: title trims near 60 chars with a word-boundary ellipsis.
    let ds243_full = "Investigate dashboard card rendering issues when multiple agents are active";
    let ds243_probe = "Investigate dashboard card rendering issues when multi";
    let ds243_prompt = ds243_full.to_string();
    let ds243_capture = run_single_card_title_probe(
        harness,
        artifact_dir,
        "section-b-ds243",
        ds243_prompt.as_str(),
        ds243_probe,
    )
    .await
    .context("verify DS-243 title truncation and word-boundary behavior")?;
    let Some(ds243_line) = ds243_capture
        .lines()
        .find(|line| line.contains("Investigate dashboard card rendering issues"))
    else {
        bail!("DS-243 title line missing from dashboard capture");
    };
    if ds243_line.contains(ds243_full) {
        bail!("DS-243 full long title still visible without truncation");
    }
    if !(ds243_line.contains('…') || ds243_line.contains("...")) {
        bail!("DS-243 title line is missing ellipsis truncation marker: {ds243_line}");
    }

    // DS-244: diagnostic probe for arena-style title prefix in this live environment.
    let ds244_prompt_summary = "Compare repo metadata refresh strategies for live dashboards";
    let ds244_probe = "Compare repo metadata refresh strategies for live dash";
    let ds244_prompt = ds244_prompt_summary.to_string();
    let launch_ds244 = launch_agents_with_prompt(
        harness,
        &[
            AgentSelection::new("codex", 1),
            AgentSelection::new("gpt", 1),
        ],
        ds244_prompt.as_str(),
        artifact_dir,
    )
    .await
    .context("launch DS-244 two-agent arena-title probe (codex+gpt)")?;
    let ds244_capture = wait_dashboard_for_all_text(
        harness,
        launch_ds244.dashboard_target,
        &[ds244_probe],
        "section-b-ds244-title",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await
    .context("wait dashboard for DS-244 title probe")?;
    let _ = write_artifact_text(artifact_dir, "section-b-ds244-capture.txt", &ds244_capture);
    let ds244_arena_prefix_observed = ds244_capture
        .lines()
        .any(|line| line.contains("⚔") && line.contains(ds244_probe));
    let ds244_diag = format!("arena_prefix_observed={ds244_arena_prefix_observed}");
    let _ = write_artifact_text(artifact_dir, "section-b-ds244-diagnostics.txt", &ds244_diag);

    let summary = [
        "Section B live probe verified via real dashboard + tmux send-keys/capture.",
        "Scenarios covered: DS-018 DS-019 DS-020 DS-021 DS-080 DS-081 DS-243.",
        "DS-244 is captured as diagnostic-only in this codex-only flow (see section-b-ds244-diagnostics.txt).",
    ]
    .join("\n");
    let _ = write_artifact_text(artifact_dir, "section-b-live-summary.txt", &summary);

    Ok(())
}

async fn run_section_p_arena_lifecycle_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let dashboard_target = tui_live_agents::authenticated::PaneTarget { window: 0, pane: 0 };
    let provider_mode = std::env::var("AH_LIVE_AUTH_PROVIDER_MODE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let use_codex_only = provider_mode == "codex-only";
    if !use_codex_only {
        enable_arena_mode_for_manual_probe(harness, dashboard_target, artifact_dir)
            .await
            .context("enable arena mode on draft card for Section P live probe")?;
    }

    // DS-117/118: launch arena with one primary selection; arena auto-picks opponent.
    // In codex-only authenticated mode we cannot rely on a second authenticated
    // provider, so we run the same lifecycle semantics with two Codex sessions.
    // We run three full cycles to cover lifecycle + cleanup stability (DS-131).
    let cycles = if use_codex_only {
        vec![
            (
                "section-p-cycle1-codex-dual",
                [
                    AgentSelection::new("codex", 2),
                    AgentSelection::new("claude", 0),
                ],
                "DSP117",
            ),
            (
                "section-p-cycle2-codex-dual",
                [
                    AgentSelection::new("codex", 2),
                    AgentSelection::new("claude", 0),
                ],
                "DSP118",
            ),
            (
                "section-p-cycle3-codex-dual",
                [
                    AgentSelection::new("codex", 2),
                    AgentSelection::new("claude", 0),
                ],
                "DSP131",
            ),
        ]
    } else {
        vec![
            (
                "section-p-cycle1-claude-primary",
                [
                    AgentSelection::new("claude", 1),
                    AgentSelection::new("codex", 0),
                ],
                "DSP117",
            ),
            (
                "section-p-cycle2-codex-primary",
                [
                    AgentSelection::new("claude", 0),
                    AgentSelection::new("codex", 1),
                ],
                "DSP118",
            ),
            (
                "section-p-cycle3-claude-primary",
                [
                    AgentSelection::new("claude", 1),
                    AgentSelection::new("codex", 0),
                ],
                "DSP131",
            ),
        ]
    };

    let mut cycle_summaries = Vec::new();

    for (cycle_label, selections, marker_prefix) in cycles {
        wait_for_dashboard_task_card_count(
            harness,
            dashboard_target,
            0,
            &format!("{cycle_label}-prelaunch-no-residual-cards"),
            artifact_dir,
            Duration::from_secs(20),
        )
        .await
        .with_context(|| format!("{cycle_label}: verify no residual cards before launch"))?;

        let launch_prompt = [
            format!("{marker_prefix} arena lifecycle launch probe"),
            "Use shell/tool commands only.".to_string(),
            "Run exactly these commands and output marker lines:".to_string(),
            format!("echo {marker_prefix}_LAUNCH_READY"),
            "sleep 2".to_string(),
            format!("echo {marker_prefix}_LAUNCH_DONE"),
            "Do not summarize.".to_string(),
        ]
        .join("\n");

        let launch = launch_agents_with_prompt(harness, &selections, &launch_prompt, artifact_dir)
            .await
            .with_context(|| format!("launch arena probe for {cycle_label}"))?;

        if launch.agent_targets.len() != 2 {
            bail!(
                "{cycle_label}: expected 2 agent targets for arena launch, got {}",
                launch.agent_targets.len()
            );
        }
        let left = launch.agent_targets[0];
        let right = launch.agent_targets[1];
        let launch_done_marker = format!("{marker_prefix}_LAUNCH_DONE");

        for (side_label, target) in [("left", left), ("right", right)] {
            let history = wait_for_output_sentinel(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                target,
                OutputSentinel::new(&launch_done_marker, 1),
                Duration::from_secs(180),
                artifact_dir,
                &format!("{cycle_label}-{side_label}-launch"),
            )
            .await
            .with_context(|| format!("{cycle_label}: wait launch marker on {side_label} side"))?;
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{cycle_label}-{side_label}-launch-history.txt"),
                &history,
            );
        }

        let launch_capture = wait_dashboard_for_any_text(
            harness,
            launch.dashboard_target,
            &[marker_prefix, "Interrupt", "Running"],
            &format!("{cycle_label}-dashboard-launch"),
            artifact_dir,
            SECTION_P_TIMEOUT,
        )
        .await
        .with_context(|| format!("{cycle_label}: wait dashboard running launch state"))?;
        let _ = write_artifact_text(
            artifact_dir,
            &format!("{cycle_label}-dashboard-launch-capture.txt"),
            &launch_capture,
        );

        // DS-119/120/121/122: side-specific reprompts and alternating cycles.
        let right_before = capture_agent_history(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            right,
            Some(-2_000),
        )
        .with_context(|| format!("{cycle_label}: capture right history before left reprompt"))?;

        let left_only_marker = format!("{marker_prefix}_LEFT_ONLY");
        let left_prompt = [
            "Use shell/tool commands only.",
            "Run exactly these commands and output marker lines:",
            &format!("echo {left_only_marker}"),
            "Do not summarize.",
        ]
        .join("\n");
        send_prompt_to_agent(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            left,
            &left_prompt,
        )
        .with_context(|| format!("{cycle_label}: send left-only reprompt"))?;
        let left_history = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            left,
            OutputSentinel::new(&left_only_marker, 1),
            Duration::from_secs(120),
            artifact_dir,
            &format!("{cycle_label}-left-only"),
        )
        .await
        .with_context(|| format!("{cycle_label}: wait left-only marker"))?;
        let _ = write_artifact_text(
            artifact_dir,
            &format!("{cycle_label}-left-only-history.txt"),
            &left_history,
        );
        let right_after = capture_agent_history(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            right,
            Some(-2_000),
        )
        .with_context(|| format!("{cycle_label}: capture right history after left reprompt"))?;
        if right_after.contains(&left_only_marker) && !right_before.contains(&left_only_marker) {
            bail!("{cycle_label}: right pane unexpectedly contained left-only marker");
        }

        let left_before = capture_agent_history(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            left,
            Some(-2_000),
        )
        .with_context(|| format!("{cycle_label}: capture left history before right reprompt"))?;

        let right_only_marker = format!("{marker_prefix}_RIGHT_ONLY");
        let right_prompt = [
            "Use shell/tool commands only.",
            "Run exactly these commands and output marker lines:",
            &format!("echo {right_only_marker}"),
            "Do not summarize.",
        ]
        .join("\n");
        send_prompt_to_agent(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            right,
            &right_prompt,
        )
        .with_context(|| format!("{cycle_label}: send right-only reprompt"))?;
        let right_history = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            right,
            OutputSentinel::new(&right_only_marker, 1),
            Duration::from_secs(120),
            artifact_dir,
            &format!("{cycle_label}-right-only"),
        )
        .await
        .with_context(|| format!("{cycle_label}: wait right-only marker"))?;
        let _ = write_artifact_text(
            artifact_dir,
            &format!("{cycle_label}-right-only-history.txt"),
            &right_history,
        );
        let left_after = capture_agent_history(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            left,
            Some(-2_000),
        )
        .with_context(|| format!("{cycle_label}: capture left history after right reprompt"))?;
        if left_after.contains(&right_only_marker) && !left_before.contains(&right_only_marker) {
            bail!("{cycle_label}: left pane unexpectedly contained right-only marker");
        }

        for idx in 1..=3 {
            let marker = format!("{marker_prefix}_L_CYCLE_{idx}");
            let prompt = [
                "Use shell/tool commands only.",
                "Run exactly these commands and output marker lines:",
                &format!("echo {marker}"),
                "Do not summarize.",
            ]
            .join("\n");
            send_prompt_to_agent(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                left,
                &prompt,
            )
            .with_context(|| format!("{cycle_label}: send left cycle prompt {idx}"))?;
            let _ = wait_for_output_sentinel(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                left,
                OutputSentinel::new(&marker, 1),
                Duration::from_secs(120),
                artifact_dir,
                &format!("{cycle_label}-left-cycle-{idx}"),
            )
            .await
            .with_context(|| format!("{cycle_label}: wait left cycle marker {idx}"))?;

            let marker = format!("{marker_prefix}_R_CYCLE_{idx}");
            let prompt = [
                "Use shell/tool commands only.",
                "Run exactly these commands and output marker lines:",
                &format!("echo {marker}"),
                "Do not summarize.",
            ]
            .join("\n");
            send_prompt_to_agent(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                right,
                &prompt,
            )
            .with_context(|| format!("{cycle_label}: send right cycle prompt {idx}"))?;
            let _ = wait_for_output_sentinel(
                &launch.agent_tmux_socket,
                &launch.agent_tmux_session,
                right,
                OutputSentinel::new(&marker, 1),
                Duration::from_secs(120),
                artifact_dir,
                &format!("{cycle_label}-right-cycle-{idx}"),
            )
            .await
            .with_context(|| format!("{cycle_label}: wait right cycle marker {idx}"))?;
        }

        let post_reprompt_capture = wait_dashboard_for_any_text(
            harness,
            launch.dashboard_target,
            &["Interrupt", "Running", "Idle", "Battle Complete"],
            &format!("{cycle_label}-dashboard-post-reprompt"),
            artifact_dir,
            SECTION_P_TIMEOUT,
        )
        .await
        .with_context(|| format!("{cycle_label}: wait dashboard post-reprompt state"))?;
        let _ = write_artifact_text(
            artifact_dir,
            &format!("{cycle_label}-dashboard-post-reprompt-capture.txt"),
            &post_reprompt_capture,
        );

        // DS-125: stop arena via dashboard action.
        click_dashboard_token(
            harness,
            launch.dashboard_target,
            "Interrupt",
            &format!("{cycle_label}-click-interrupt"),
            artifact_dir,
        )
        .await
        .with_context(|| format!("{cycle_label}: click Interrupt action"))?;

        let stopped_capture = wait_dashboard_for_any_text(
            harness,
            launch.dashboard_target,
            &["Clear", "Kill", "Battle Complete", "Completed", "Idle"],
            &format!("{cycle_label}-dashboard-after-interrupt"),
            artifact_dir,
            SECTION_P_TIMEOUT,
        )
        .await
        .with_context(|| format!("{cycle_label}: wait dashboard after Interrupt"))?;
        let _ = write_artifact_text(
            artifact_dir,
            &format!("{cycle_label}-dashboard-after-interrupt-capture.txt"),
            &stopped_capture,
        );

        // DS-126: clear/kill arena card and verify cleanup.
        clear_all_visible_task_cards(
            harness,
            launch.dashboard_target,
            &format!("{cycle_label}-clear-all-task-cards"),
            artifact_dir,
            Duration::from_secs(45),
        )
        .await
        .with_context(|| format!("{cycle_label}: clear all visible task cards"))?;
        wait_for_dashboard_task_card_count(
            harness,
            launch.dashboard_target,
            0,
            &format!("{cycle_label}-post-clear-no-cards"),
            artifact_dir,
            Duration::from_secs(20),
        )
        .await
        .with_context(|| format!("{cycle_label}: confirm no cards after clear/kill"))?;

        wait_for_task_windows_cleanup(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            Duration::from_secs(45),
        )
        .await
        .with_context(|| format!("{cycle_label}: wait task windows cleanup after clear"))?;

        cycle_summaries.push(format!(
            "{cycle_label}: left={:?} right={:?} socket={} session={}",
            left, right, launch.agent_tmux_socket, launch.agent_tmux_session
        ));
    }

    let summary = [
        "Section P live probe verified via real dashboard + tmux send-keys/capture.",
        "Covered DS-117 DS-118 DS-119 DS-120 DS-121 DS-122 DS-125 DS-126 DS-131.",
        "Verification is based on live pane output markers, dashboard action labels, strict zero-card cleanup checks, and task-window cleanup across three full cycles.",
        if use_codex_only {
            "codex-only mode: exercised lifecycle with two Codex sessions (no Claude-opponent dependency)."
        } else {
            "dual mode: exercised arena lifecycle with mixed-provider pairs."
        },
        &format!("provider_mode={}", if provider_mode.is_empty() { "dual" } else { &provider_mode }),
        "",
        &cycle_summaries.join("\n"),
    ]
    .join("\n");
    let _ = write_artifact_text(artifact_dir, "section-p-live-summary.txt", &summary);

    Ok(())
}

async fn enable_arena_mode_for_manual_probe(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    artifact_dir: &Path,
) -> Result<()> {
    harness
        .select_pane(dashboard_target.window, dashboard_target.pane)
        .context("select dashboard pane before enabling arena mode")?;
    for (col, row) in [(6_u16, 4_u16), (10_u16, 4_u16), (6_u16, 5_u16)] {
        harness
            .send_keys_literal(&sgr_left_click_sequence(col, row))
            .with_context(|| format!("focus draft textarea at {col},{row}"))?;
        sleep(Duration::from_millis(70)).await;
    }
    harness.send_key_sequence("Tab").context("tab to arena toggle")?;
    harness.send_key_sequence("Enter").context("enable arena mode from toggle")?;
    sleep(Duration::from_millis(250)).await;

    let capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("capture dashboard after enabling arena mode")?;
    let _ = write_artifact_text(artifact_dir, "section-p-arena-toggle-capture.txt", &capture);
    Ok(())
}

async fn click_dashboard_token(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    token: &str,
    stage_label: &str,
    artifact_dir: &Path,
) -> Result<String> {
    harness
        .select_pane(dashboard_target.window, dashboard_target.pane)
        .context("select dashboard pane before token click")?;
    let capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("capture dashboard before token click")?;
    let Some((col, row)) = find_token_coordinates(&capture, token) else {
        let path = write_artifact_text(
            artifact_dir,
            &format!("{stage_label}-token-not-found-capture.txt"),
            &capture,
        )?;
        bail!(
            "dashboard token '{token}' not found for {stage_label}; capture: {}",
            artifact_path_with_size(&path)
        );
    };

    harness
        .send_keys_literal(&sgr_left_click_sequence(col, row))
        .with_context(|| format!("click token '{token}' at {col},{row}"))?;
    sleep(Duration::from_millis(250)).await;

    let after = capture_dashboard_pane(harness, dashboard_target, None)
        .context("capture dashboard after token click")?;
    let _ = write_artifact_text(
        artifact_dir,
        &format!("{stage_label}-after-click-capture.txt"),
        &after,
    );
    Ok(after)
}

fn visible_task_card_count(capture: &str) -> usize {
    capture.match_indices("Info Logs Open").count()
}

async fn wait_for_dashboard_task_card_count(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    expected_count: usize,
    stage_label: &str,
    artifact_dir: &Path,
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    let mut last_capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("initial dashboard capture while waiting for task-card count")?;

    loop {
        let observed = visible_task_card_count(&last_capture);
        if observed == expected_count {
            return Ok(last_capture);
        }

        if start.elapsed() > timeout {
            let current_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-count-timeout-current.txt"),
                &last_capture,
            )?;
            let history = capture_dashboard_pane(harness, dashboard_target, Some(-2_000))
                .unwrap_or_else(|_| "<dashboard history unavailable>".to_string());
            let history_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-count-timeout-history.txt"),
                &history,
            )?;
            bail!(
                "dashboard task-card count mismatch for {stage_label}: expected={expected_count} observed={observed}; current={} history={}",
                artifact_path_with_size(&current_path),
                artifact_path_with_size(&history_path)
            );
        }

        sleep(DASHBOARD_POLL_INTERVAL).await;
        last_capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("poll dashboard capture while waiting for task-card count")?;
    }
}

async fn clear_all_visible_task_cards(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    stage_label: &str,
    artifact_dir: &Path,
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    let mut attempt = 0_usize;

    loop {
        let capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("capture dashboard while clearing visible task cards")?;
        let visible_count = visible_task_card_count(&capture);
        if visible_count == 0 {
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-no-cards.txt"),
                &capture,
            );
            return Ok(capture);
        }

        if start.elapsed() > timeout {
            let current_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-clear-timeout-current.txt"),
                &capture,
            )?;
            let history = capture_dashboard_pane(harness, dashboard_target, Some(-2_000))
                .unwrap_or_else(|_| "<dashboard history unavailable>".to_string());
            let history_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-clear-timeout-history.txt"),
                &history,
            )?;
            bail!(
                "timed out clearing visible task cards for {stage_label}; visible_count={visible_count}; current={} history={}",
                artifact_path_with_size(&current_path),
                artifact_path_with_size(&history_path)
            );
        }

        let token = if find_token_coordinates(&capture, "Clear").is_some() {
            "Clear"
        } else if find_token_coordinates(&capture, "Kill").is_some() {
            "Kill"
        } else if find_token_coordinates(&capture, "Interrupt").is_some() {
            "Interrupt"
        } else if find_token_coordinates(&capture, "Stop").is_some() {
            "Stop"
        } else {
            let capture_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-no-clear-action-capture.txt"),
                &capture,
            )?;
            bail!(
                "{stage_label}: {visible_count} task cards visible but no Clear/Kill/Interrupt/Stop action token found; capture={}",
                artifact_path_with_size(&capture_path)
            );
        };

        attempt += 1;
        let attempt_label = format!(
            "{stage_label}-attempt-{attempt}-{}",
            token.to_ascii_lowercase()
        );
        let _ = click_dashboard_token(
            harness,
            dashboard_target,
            token,
            &attempt_label,
            artifact_dir,
        )
        .await
        .with_context(|| format!("{stage_label}: click {token} while clearing cards"))?;
        sleep(Duration::from_millis(150)).await;
    }
}

fn find_token_coordinates(capture: &str, token: &str) -> Option<(u16, u16)> {
    for (row_idx, line) in capture.lines().enumerate() {
        let Some(byte_idx) = line.find(token) else {
            continue;
        };
        let col_start = line[..byte_idx].chars().count() + 1;
        let token_width = token.chars().count();
        let col = col_start + token_width / 2;
        let col = u16::try_from(col).ok()?;
        let row = u16::try_from(row_idx + 1).ok()?;
        return Some((col, row));
    }
    None
}

async fn wait_for_task_windows_cleanup(
    socket: &str,
    session: &str,
    timeout: Duration,
) -> Result<()> {
    let start = Instant::now();
    loop {
        let output = Command::new("tmux")
            .arg("-L")
            .arg(socket)
            .args(["list-windows", "-t", session])
            .output()
            .with_context(|| {
                format!("list tmux windows for cleanup check on {socket}:{session}")
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).to_string();
            if stderr.contains("can't find session") {
                return Ok(());
            }
            bail!(
                "tmux list-windows cleanup check failed on {socket}:{session}: {}",
                stderr.trim()
            );
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let has_task_windows = stdout.lines().any(|line| line.contains("ah-task-"));
        if !has_task_windows {
            return Ok(());
        }

        if start.elapsed() > timeout {
            bail!(
                "timed out waiting for task window cleanup on {socket}:{session}; windows:\n{stdout}"
            );
        }
        sleep(Duration::from_millis(300)).await;
    }
}

fn cleanup_external_agent_tmux_server(artifact_dir: &Path) -> Result<()> {
    let socket_file = artifact_dir.join("agent-tmux-socket.txt");
    let Ok(socket_contents) = std::fs::read_to_string(&socket_file) else {
        return Ok(());
    };
    let socket = socket_contents.trim();
    if socket.is_empty() {
        return Ok(());
    }

    let output = Command::new("tmux")
        .arg("-L")
        .arg(socket)
        .arg("kill-server")
        .output()
        .with_context(|| format!("kill external tmux server on socket {socket}"))?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stderr_lower = stderr.to_ascii_lowercase();
    if stderr_lower.contains("no server running")
        || stderr_lower.contains("can't find server")
        || stderr_lower.contains("failed to connect")
        || stderr_lower.contains("connection refused")
    {
        return Ok(());
    }

    bail!("tmux -L {socket} kill-server failed: {stderr}");
}

fn sgr_left_click_sequence(col: u16, row: u16) -> String {
    format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m")
}

async fn run_single_card_title_probe(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
    artifact_prefix: &str,
    prompt: &str,
    expected_title: &str,
) -> Result<String> {
    let launch =
        launch_agents_with_prompt(harness, &AGENT_SELECTIONS_CODEX_ONLY, prompt, artifact_dir)
            .await
            .with_context(|| format!("launch title probe for {artifact_prefix}"))?;
    let capture = wait_dashboard_for_all_text(
        harness,
        launch.dashboard_target,
        &[expected_title],
        artifact_prefix,
        artifact_dir,
        Duration::from_secs(30),
    )
    .await
    .with_context(|| format!("wait expected title '{expected_title}' for {artifact_prefix}"))?;
    let _ = write_artifact_text(
        artifact_dir,
        &format!("{artifact_prefix}-dashboard-capture.txt"),
        &capture,
    );

    Ok(capture)
}

async fn wait_dashboard_for_any_text(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    needles: &[&str],
    stage_label: &str,
    artifact_dir: &Path,
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    let mut last_capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("initial dashboard capture for any-text wait")?;

    loop {
        if contains_any(&last_capture, needles) {
            return Ok(last_capture);
        }

        if start.elapsed() > timeout {
            let current_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-timeout-current.txt"),
                &last_capture,
            )?;
            let history = capture_dashboard_pane(harness, dashboard_target, Some(-2_000))
                .unwrap_or_else(|_| "<dashboard history unavailable>".to_string());
            let history_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-timeout-history.txt"),
                &history,
            )?;
            bail!(
                "dashboard did not include any expected text {:?} for {} within {:?}; current={} history={}",
                needles,
                stage_label,
                timeout,
                artifact_path_with_size(&current_path),
                artifact_path_with_size(&history_path)
            );
        }

        sleep(DASHBOARD_POLL_INTERVAL).await;
        last_capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("poll dashboard capture while waiting for any expected text")?;
    }
}

async fn wait_dashboard_for_all_text(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    needles: &[&str],
    stage_label: &str,
    artifact_dir: &Path,
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    let mut last_capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("initial dashboard capture for all-text wait")?;

    loop {
        if needles.iter().all(|needle| last_capture.contains(needle)) {
            return Ok(last_capture);
        }

        if start.elapsed() > timeout {
            let current_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-timeout-current.txt"),
                &last_capture,
            )?;
            let history = capture_dashboard_pane(harness, dashboard_target, Some(-2_000))
                .unwrap_or_else(|_| "<dashboard history unavailable>".to_string());
            let history_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-timeout-history.txt"),
                &history,
            )?;
            bail!(
                "dashboard did not include all expected text {:?} for {} within {:?}; current={} history={}",
                needles,
                stage_label,
                timeout,
                artifact_path_with_size(&current_path),
                artifact_path_with_size(&history_path)
            );
        }

        sleep(DASHBOARD_POLL_INTERVAL).await;
        last_capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("poll dashboard capture while waiting for all expected text")?;
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

async fn run_repo_branch_roundtrip_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let baseline_prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "echo ORIG_REPO=$(pwd)",
        "echo ORIG_BRANCH=$(git rev-parse --abbrev-ref HEAD)",
        "echo STAGE0_DONE",
        "Do not summarize.",
    ]
    .join("\n");

    let launch = launch_agents_with_prompt(
        harness,
        &AGENT_SELECTIONS_CODEX_ONLY,
        &baseline_prompt,
        artifact_dir,
    )
    .await
    .context("launch codex-only authenticated agent for repo/branch roundtrip")?;

    let Some(agent_target) = launch.agent_targets.first().copied() else {
        bail!("expected one agent target for codex-only launch");
    };

    let stage0_history = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        OutputSentinel::new("STAGE0_DONE", STAGE_SENTINEL_OCCURRENCES),
        Duration::from_secs(420),
        artifact_dir,
        "repo-branch-roundtrip-stage0",
    )
    .await
    .context("wait for stage0 marker from agent")?;
    let _ = write_artifact_text(
        artifact_dir,
        "repo-branch-roundtrip-stage0-history.txt",
        &stage0_history,
    );

    let orig_repo_raw = extract_marker_value(&stage0_history, "ORIG_REPO=")
        .or_else(|| extract_last_absolute_path(&stage0_history))
        .or_else(|| std::env::current_dir().ok().map(|cwd| cwd.to_string_lossy().to_string()))
        .context("derive stage0 repo path from output")?;
    let orig_repo = std::fs::canonicalize(&orig_repo_raw)
        .unwrap_or_else(|_| PathBuf::from(&orig_repo_raw))
        .to_string_lossy()
        .to_string();
    let orig_branch = git_current_branch(Path::new(&orig_repo))
        .with_context(|| format!("resolve current branch for baseline repo {}", orig_repo))?;
    let orig_repo_label = repo_label_from_path(&orig_repo);

    wait_dashboard_for_metadata_pair(
        harness,
        launch.dashboard_target,
        &orig_repo_label,
        &orig_branch,
        "stage0-orig-metadata-pair",
        artifact_dir,
    )
    .await
    .context("dashboard should show original repo+branch metadata after launch")?;

    let (target_repo, target_branch_current, target_branch_alt) =
        select_target_repo_with_alt_branch(&orig_repo)
            .context("select target repository with alternate branch for roundtrip test")?;

    let stage1_prompt = format!(
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ncd '{}'\necho TARGET_REPO=$(pwd)\necho TARGET_BRANCH_CURRENT=$(git rev-parse --abbrev-ref HEAD)\necho STAGE1_DONE\nDo not summarize.",
        shell_single_quote(&target_repo)
    );
    send_prompt_to_agent(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        &stage1_prompt,
    )
    .context("send stage1 repo-change prompt to agent")?;

    let stage1_history = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        OutputSentinel::new("STAGE1_DONE", STAGE_SENTINEL_OCCURRENCES),
        Duration::from_secs(420),
        artifact_dir,
        "repo-branch-roundtrip-stage1",
    )
    .await
    .context("wait for stage1 marker from agent")?;
    let _ = write_artifact_text(
        artifact_dir,
        "repo-branch-roundtrip-stage1-history.txt",
        &stage1_history,
    );

    let target_repo_label = repo_label_from_path(&target_repo);
    let observed_target_branch_current =
        extract_marker_value(&stage1_history, "TARGET_BRANCH_CURRENT=")
            .unwrap_or_else(|| target_branch_current.clone());
    wait_dashboard_for_metadata_pair(
        harness,
        launch.dashboard_target,
        &target_repo_label,
        &observed_target_branch_current,
        "stage1-target-metadata-pair",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect target repo+branch after repo change")?;

    let stage2_prompt = format!(
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ngit switch '{}'\necho TARGET_BRANCH_ALT=$(git rev-parse --abbrev-ref HEAD)\necho STAGE2_DONE\nDo not summarize.",
        shell_single_quote(&target_branch_alt)
    );
    send_prompt_to_agent(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        &stage2_prompt,
    )
    .context("send stage2 branch-change prompt to agent")?;

    let stage2_history = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        OutputSentinel::new("STAGE2_DONE", STAGE_SENTINEL_OCCURRENCES),
        Duration::from_secs(420),
        artifact_dir,
        "repo-branch-roundtrip-stage2",
    )
    .await
    .context("wait for stage2 marker from agent")?;
    let _ = write_artifact_text(
        artifact_dir,
        "repo-branch-roundtrip-stage2-history.txt",
        &stage2_history,
    );

    let observed_target_branch = extract_marker_value(&stage2_history, "TARGET_BRANCH_ALT=")
        .unwrap_or_else(|| target_branch_alt.clone());
    if observed_target_branch == observed_target_branch_current {
        bail!(
            "stage2 did not produce a branch change (observed branch remained '{observed_target_branch}')"
        );
    }

    wait_dashboard_for_metadata_pair(
        harness,
        launch.dashboard_target,
        &target_repo_label,
        &observed_target_branch,
        "stage2-target-metadata-pair",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect target repo+branch after branch change")?;

    let stage3_prompt = format!(
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ncd '{}'\necho RETURN_REPO=$(pwd)\necho RETURN_BRANCH=$(git rev-parse --abbrev-ref HEAD)\necho STAGE3_DONE\nDo not summarize.",
        shell_single_quote(&orig_repo)
    );
    send_prompt_to_agent(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        &stage3_prompt,
    )
    .context("send stage3 return prompt to agent")?;

    let stage3_history = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        agent_target,
        OutputSentinel::new("STAGE3_DONE", STAGE_SENTINEL_OCCURRENCES),
        Duration::from_secs(420),
        artifact_dir,
        "repo-branch-roundtrip-stage3",
    )
    .await
    .context("wait for stage3 marker from agent")?;
    let _ = write_artifact_text(
        artifact_dir,
        "repo-branch-roundtrip-stage3-history.txt",
        &stage3_history,
    );

    let returned_repo = orig_repo.clone();
    let returned_branch = orig_branch.clone();
    let returned_repo_label = repo_label_from_path(&returned_repo);
    wait_dashboard_for_metadata_pair(
        harness,
        launch.dashboard_target,
        &returned_repo_label,
        &returned_branch,
        "stage3-return-metadata-pair",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect returned repo+branch")?;

    let summary = format!(
        "orig_repo={orig_repo}\norig_branch={orig_branch}\ntarget_repo={target_repo}\ntarget_branch_current={target_branch_current}\nobserved_target_branch_current={observed_target_branch_current}\ntarget_branch_alt={target_branch_alt}\nobserved_target_branch={observed_target_branch}\nreturned_repo={returned_repo}\nreturned_branch={returned_branch}\ndashboard_target={:?}\nagent_target={:?}\nagent_tmux_socket={}\nagent_tmux_session={}",
        launch.dashboard_target, agent_target, launch.agent_tmux_socket, launch.agent_tmux_session
    );
    let _ = write_artifact_text(artifact_dir, "repo-branch-roundtrip-summary.txt", &summary);

    Ok(())
}

fn select_target_repo_with_alt_branch(orig_repo: &str) -> Result<(String, String, String)> {
    let orig_repo_path = std::fs::canonicalize(orig_repo)
        .with_context(|| format!("canonicalize original repo path '{orig_repo}'"))?;
    let Some(repos_root) = orig_repo_path.parent() else {
        bail!(
            "original repo has no parent directory: {}",
            orig_repo_path.display()
        );
    };

    let entries = std::fs::read_dir(repos_root)
        .with_context(|| format!("read repositories root {}", repos_root.display()))?;
    for entry in entries {
        let entry = entry.context("read directory entry while selecting target repo")?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let canonical = match std::fs::canonicalize(&path) {
            Ok(canonical) => canonical,
            Err(_) => continue,
        };
        if canonical == orig_repo_path {
            continue;
        }
        if !canonical.join(".git").exists() {
            continue;
        }

        let current_branch = git_current_branch(&canonical).unwrap_or_default();
        if current_branch.is_empty() || current_branch == "HEAD" {
            continue;
        }
        if !git_worktree_is_clean(&canonical).unwrap_or(false) {
            continue;
        }
        if let Some(alt_branch) = git_alt_branch(&canonical, &current_branch) {
            return Ok((
                canonical.to_string_lossy().to_string(),
                current_branch,
                alt_branch,
            ));
        }
    }

    bail!(
        "could not find target repo with alternate branch under {} (orig {})",
        repos_root.display(),
        orig_repo_path.display()
    )
}

fn git_current_branch(repo: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() {
        None
    } else {
        Some(branch)
    }
}

fn git_alt_branch(repo: &Path, current_branch: &str) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["for-each-ref", "--format=%(refname:short)", "refs/heads"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && *line != current_branch)
        .map(ToString::to_string)
        .next()
}

fn git_worktree_is_clean(repo: &Path) -> Option<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["status", "--porcelain"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Some(stdout.trim().is_empty())
}

fn send_prompt_to_agent(
    socket: &str,
    session: &str,
    target: tui_live_agents::authenticated::PaneTarget,
    prompt: &str,
) -> Result<()> {
    let tmux_target = format!("{session}:{}.{}", target.window, target.pane);
    let send_literal = Command::new("tmux")
        .arg("-L")
        .arg(socket)
        .args(["send-keys", "-t", &tmux_target, "-l", prompt])
        .output()
        .with_context(|| format!("send prompt literal to agent target {tmux_target}"))?;
    if !send_literal.status.success() {
        let stderr = String::from_utf8_lossy(&send_literal.stderr);
        bail!("tmux send-keys -l failed for {tmux_target}: {stderr}");
    }

    // Some codex sessions require additional Enter presses before the prompt
    // is accepted, so submit Enter a few times defensively.
    for _ in 0..3 {
        let send_enter = Command::new("tmux")
            .arg("-L")
            .arg(socket)
            .args(["send-keys", "-t", &tmux_target, "Enter"])
            .output()
            .with_context(|| format!("send Enter to agent target {tmux_target}"))?;
        if !send_enter.status.success() {
            let stderr = String::from_utf8_lossy(&send_enter.stderr);
            bail!("tmux send-keys Enter failed for {tmux_target}: {stderr}");
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    Ok(())
}

fn capture_agent_history(
    socket: &str,
    session: &str,
    target: tui_live_agents::authenticated::PaneTarget,
    history_start: Option<i32>,
) -> Result<String> {
    let tmux_target = format!("{session}:{}.{}", target.window, target.pane);
    let mut cmd = Command::new("tmux");
    cmd.arg("-L")
        .arg(socket)
        .arg("capture-pane")
        .arg("-t")
        .arg(&tmux_target)
        .arg("-p");
    if let Some(start) = history_start {
        cmd.arg("-S").arg(start.to_string());
    }

    let output = cmd.output().with_context(|| {
        format!("capture agent pane history for {tmux_target} on socket {socket}")
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "tmux capture-pane failed for {} on {}: {}",
            tmux_target,
            socket,
            if stderr.is_empty() {
                "unknown error"
            } else {
                &stderr
            }
        );
    }

    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn capture_dashboard_pane(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    target: tui_live_agents::authenticated::PaneTarget,
    start_line: Option<i32>,
) -> Result<String> {
    harness
        .select_pane(target.window, target.pane)
        .context("select dashboard pane target before capture")?;
    if let Some(start_line) = start_line {
        harness
            .capture_pane_history(start_line)
            .context("capture dashboard pane history")
    } else {
        harness.capture_pane().context("capture dashboard pane")
    }
}

async fn wait_dashboard_for_metadata_pair(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    repo_label: &str,
    branch: &str,
    stage_label: &str,
    artifact_dir: &Path,
) -> Result<String> {
    let start = Instant::now();
    let branch_probes = branch_visibility_probes(branch);
    let mut last_capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("initial dashboard capture for metadata pair wait")?;

    loop {
        if find_repo_branch_line(&last_capture, repo_label, &branch_probes).is_some() {
            return Ok(last_capture);
        }

        if start.elapsed() > DASHBOARD_METADATA_TIMEOUT {
            let current_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-current.txt"),
                &last_capture,
            )?;
            let history = capture_dashboard_pane(harness, dashboard_target, Some(-2_000))
                .unwrap_or_else(|_| "<dashboard history unavailable>".to_string());
            let history_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-history.txt"),
                &history,
            )?;
            let diagnostics = find_repo_branch_line(&history, repo_label, &branch_probes)
                .map(|(line_no, line)| {
                    format!("closest_match_line={line_no}\nclosest_match={line}")
                })
                .unwrap_or_else(|| "closest_match_line=none".to_string());
            let diagnostics_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-metadata-diagnostics.txt"),
                &diagnostics,
            )?;
            bail!(
                "dashboard did not show repo+branch pair ({repo_label}, {branch}) for {stage_label}; current={} history={} diagnostics={}",
                artifact_path_with_size(&current_path),
                artifact_path_with_size(&history_path),
                artifact_path_with_size(&diagnostics_path)
            );
        }

        sleep(DASHBOARD_POLL_INTERVAL).await;
        last_capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("poll dashboard capture while waiting for repo+branch pair")?;
    }
}

fn find_repo_branch_line(
    capture: &str,
    repo_label: &str,
    branch_probes: &[String],
) -> Option<(usize, String)> {
    capture.lines().enumerate().find_map(|(idx, line)| {
        if !line.contains(repo_label) {
            return None;
        }
        let has_branch = branch_probes
            .iter()
            .filter(|probe| !probe.is_empty())
            .any(|probe| line.contains(probe));
        if has_branch {
            Some((idx + 1, line.trim().to_string()))
        } else {
            None
        }
    })
}

fn extract_marker_value(history: &str, prefix: &str) -> Option<String> {
    let lines: Vec<&str> = history.lines().collect();
    for (idx, line) in lines.iter().enumerate().rev() {
        let Some(pos) = line.find(prefix) else {
            continue;
        };

        let mut value = line[pos + prefix.len()..].trim().to_string();
        if value.is_empty() {
            continue;
        }

        // Codex output often wraps long values onto indented continuation lines.
        let mut continuation_index = idx + 1;
        while continuation_index < lines.len() {
            let continuation = lines[continuation_index].trim();
            if !is_wrapped_marker_continuation(continuation) {
                break;
            }
            value.push_str(continuation);
            continuation_index += 1;
        }

        if !value.is_empty() && !contains_unexpanded_shell_expression(&value) {
            return Some(value);
        }
    }
    None
}

fn contains_unexpanded_shell_expression(value: &str) -> bool {
    value.contains("$(") || value.contains("${") || value.contains('`')
}

fn extract_last_absolute_path(history: &str) -> Option<String> {
    for line in history.lines().rev() {
        for token in line.split_whitespace().rev() {
            let cleaned = token.trim_matches(|ch: char| {
                matches!(
                    ch,
                    '\'' | '"' | '|' | '└' | '│' | '•' | ':' | ';' | ',' | '(' | ')' | '[' | ']'
                )
            });
            if cleaned.starts_with('/') && cleaned.contains('/') && cleaned.len() > 1 {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn is_wrapped_marker_continuation(line: &str) -> bool {
    if line.is_empty()
        || line.contains('=')
        || line.starts_with("STAGE")
        || line.starts_with('›')
        || line.starts_with('•')
        || line.starts_with('◦')
        || line.starts_with('└')
        || line.starts_with('│')
    {
        return false;
    }

    line.chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '/' | '.' | ':'))
}

fn repo_label_from_path(path: &str) -> String {
    let path = PathBuf::from(path);
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

fn branch_visibility_probes(branch: &str) -> Vec<String> {
    let mut probes = Vec::new();
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        return probes;
    }
    probes.push(trimmed.to_string());

    for max_chars in [28_usize, 20, 14, 10] {
        let probe: String = trimmed.chars().take(max_chars).collect();
        if probe.len() >= 6 && !probes.iter().any(|existing| existing == &probe) {
            probes.push(probe);
        }
    }

    probes
}

fn shell_single_quote(value: &str) -> String {
    value.replace('\'', "'\"'\"'")
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn extract_marker_value_ignores_unexpanded_shell_expression() {
        let history = "RETURN_REPO=/home/user/repos/original\n echo RETURN_REPO=$(pwd)\n";
        assert_eq!(
            extract_marker_value(history, "RETURN_REPO="),
            Some("/home/user/repos/original".to_string())
        );
    }

    #[test]
    fn extract_last_absolute_path_finds_path_with_tmux_prefix_glyphs() {
        let history =
            "• Ran cd /home/user/repos/\n│ test-repo && pwd\n└ /home/user/repos/test-repo";
        assert_eq!(
            extract_last_absolute_path(history),
            Some("/home/user/repos/test-repo".to_string())
        );
    }
}
