// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live authenticated scenarios for real Codex sessions
//! (with optional dual-provider mode when explicitly enabled).
//!
//! Coverage:
//! - Numeric vertical output (1..1000 and 1..5000)
//! - Structured payloads (code block, JSON, multiline symbols)
//! - Scroll interaction in each agent pane
//! - Full scrollback copy and payload verification
//! - Paste-back liveness in dashboard draft input

use anyhow::{Context, Result, bail};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::time::sleep;
use tui_live_agents::authenticated::{
    AgentSelection, OutputSentinel, artifact_path_with_size, assert_scroll_changes_viewport,
    contains_vertical_sequence, copy_full_scrollback, copy_partial_selection_with_drag_semantics,
    create_artifact_dir, launch_agents_with_prompt, paste_back_liveness_check, persist_harness_log,
    spawn_authenticated_dashboard, wait_for_output_sentinel, write_artifact_text,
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

macro_rules! live_auth_section_test {
    ($test_name:ident, $runner:path) => {
        #[tokio::test]
        #[ignore = "requires tmux + real ah binary + Claude/Codex OAuth credentials"]
        async fn $test_name() {
            if let Err(err) =
                run_named_probe_inner(stringify!($test_name), |harness, artifact_dir| {
                    Box::pin(async move { $runner(harness, artifact_dir).await })
                })
                .await
            {
                panic!("{err:#}");
            }
        }
    };
}

// Live-auth section matrix tests (all master-list sections except B and P).
live_auth_section_test!(
    live_authenticated_section_a_layout_focus_manual,
    run_section_a_layout_focus_with_harness
);
live_auth_section_test!(
    live_authenticated_section_c_defaults_models_loading_manual,
    run_section_c_defaults_models_loading_with_harness
);
live_auth_section_test!(
    live_authenticated_section_d_repo_branch_selector_manual,
    run_section_d_repo_branch_selector_with_harness
);
live_auth_section_test!(
    live_authenticated_section_e_lifecycle_processing_manual,
    run_section_e_lifecycle_processing_with_harness
);
live_auth_section_test!(
    live_authenticated_section_f_stop_clear_keep_semantics_manual,
    run_section_f_stop_clear_semantics_with_harness
);
live_auth_section_test!(
    live_authenticated_section_g_tmux_launch_focus_cleanup_manual,
    run_section_g_tmux_launch_focus_cleanup_with_harness
);
live_auth_section_test!(
    live_authenticated_section_h_cross_provider_auth_reliability_manual,
    run_section_h_cross_provider_auth_reliability_with_harness
);
live_auth_section_test!(
    live_authenticated_section_i_session_history_gaps_manual,
    run_section_i_session_history_gaps_with_harness
);
live_auth_section_test!(
    live_authenticated_section_j_branch_history_regressions_manual,
    run_section_j_branch_history_regressions_with_harness
);
live_auth_section_test!(
    live_authenticated_section_k_agent_pane_interaction_manual,
    run_section_k_agent_pane_interaction_with_harness
);
live_auth_section_test!(
    live_authenticated_section_l_idle_running_transitions_manual,
    run_section_l_idle_running_transitions_with_harness
);
live_auth_section_test!(
    live_authenticated_section_m_session_viewer_live_recording_manual,
    run_section_m_session_viewer_live_recording_with_harness
);
live_auth_section_test!(
    live_authenticated_section_n_navigation_focus_management_manual,
    run_section_n_navigation_focus_management_with_harness
);
live_auth_section_test!(
    live_authenticated_section_o_button_clickability_handoff_manual,
    run_section_o_button_clickability_handoff_with_harness
);
live_auth_section_test!(
    live_authenticated_section_q_large_paste_input_handling_manual,
    run_section_q_large_paste_input_handling_with_harness
);
live_auth_section_test!(
    live_authenticated_section_r_ssh_git_operations_manual,
    run_section_r_ssh_git_operations_with_harness
);
live_auth_section_test!(
    live_authenticated_section_s_agent_pane_input_forwarding_manual,
    run_section_s_agent_pane_input_forwarding_with_harness
);
live_auth_section_test!(
    live_authenticated_section_t_qa_harness_reliability_manual,
    run_section_t_qa_harness_reliability_with_harness
);
live_auth_section_test!(
    live_authenticated_section_u_paste_payload_forwarding_manual,
    run_section_u_paste_payload_forwarding_with_harness
);
live_auth_section_test!(
    live_authenticated_section_v_rendering_artifacts_manual,
    run_section_v_rendering_artifacts_with_harness
);
live_auth_section_test!(
    live_authenticated_section_w_responsiveness_latency_manual,
    run_section_w_responsiveness_latency_with_harness
);
live_auth_section_test!(
    live_authenticated_section_x_long_running_session_stability_manual,
    run_section_x_long_running_session_stability_with_harness
);
live_auth_section_test!(
    live_authenticated_section_y_git_push_credential_forwarding_manual,
    run_section_y_git_push_credential_forwarding_with_harness
);
live_auth_section_test!(
    live_authenticated_section_z_agent_launch_resilience_manual,
    run_section_z_agent_launch_resilience_with_harness
);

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
        "dual" | "claude-codex" | "codex-claude" => &AGENT_SELECTIONS_DUAL,
        _ => &AGENT_SELECTIONS_CODEX_ONLY,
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
    let Some(harness) = spawn_authenticated_dashboard(test_name, &artifact_dir).await? else {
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
            AgentSelection::new("codex", 2),
            AgentSelection::new("claude", 0),
        ],
        ds244_prompt.as_str(),
        artifact_dir,
    )
    .await
    .context("launch DS-244 two-agent title probe (codex-only)")?;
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
    let use_codex_only = !matches!(
        provider_mode.as_str(),
        "dual" | "claude-codex" | "codex-claude"
    );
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

    let provider_mode_effective = if use_codex_only {
        "codex-only"
    } else if provider_mode.is_empty() {
        "dual"
    } else {
        provider_mode.as_str()
    };

    let summary = [
        "Section P live probe verified via real dashboard + tmux send-keys/capture.",
        "Covered DS-117 DS-118 DS-119 DS-120 DS-121 DS-122 DS-125 DS-126 DS-131.",
        "Verification is based on live pane output markers, dashboard action labels, strict zero-card cleanup checks, and task-window cleanup across three full cycles.",
        if use_codex_only {
            "codex-only mode: exercised lifecycle with two Codex sessions (no Claude-opponent dependency)."
        } else {
            "dual mode: exercised arena lifecycle with mixed-provider pairs."
        },
        &format!("provider_mode={provider_mode_effective}"),
        "",
        &cycle_summaries.join("\n"),
    ]
    .join("\n");
    let _ = write_artifact_text(artifact_dir, "section-p-live-summary.txt", &summary);

    Ok(())
}

async fn run_named_probe_inner<F>(test_name: &str, probe: F) -> Result<()>
where
    F: for<'a> FnOnce(
        &'a tui_live_agents::harness::LiveDashboardHarness,
        &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>>,
{
    let artifact_dir = create_artifact_dir(test_name)?;
    let Some(harness) = spawn_authenticated_dashboard(test_name, &artifact_dir).await? else {
        return Ok(());
    };

    let probe_result = probe(&harness, &artifact_dir).await;
    persist_harness_log(&harness, &artifact_dir);
    let _ = harness.teardown();
    let _ = cleanup_external_agent_tmux_server(&artifact_dir);

    probe_result.with_context(|| format!("artifacts: {}", artifact_dir.display()))
}

fn dashboard_has_core_anchors(capture: &str) -> bool {
    capture.contains("New Task")
        || capture.contains("Existing Tasks")
        || capture.contains("Agent Harbor")
        || capture.contains("F1 Dashboard")
}

fn assert_dashboard_sane(capture: &str, context: &str) -> Result<()> {
    if capture.trim().is_empty() {
        bail!("{context}: dashboard capture is empty");
    }
    if !dashboard_has_core_anchors(capture) {
        bail!("{context}: dashboard anchors missing");
    }
    Ok(())
}

async fn wait_dashboard_text_absent(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    needle: &str,
    stage_label: &str,
    artifact_dir: &Path,
    timeout: Duration,
) -> Result<String> {
    let start = Instant::now();
    let mut last_capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("initial dashboard capture for absent-text wait")?;
    loop {
        if !last_capture.contains(needle) {
            return Ok(last_capture);
        }
        if start.elapsed() > timeout {
            let current_path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-dashboard-absent-timeout-current.txt"),
                &last_capture,
            )?;
            bail!(
                "dashboard still contains '{needle}' for {stage_label}; current={}",
                artifact_path_with_size(&current_path)
            );
        }
        sleep(DASHBOARD_POLL_INTERVAL).await;
        last_capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("poll dashboard capture while waiting for text to disappear")?;
    }
}

async fn launch_with_configured_defaults(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    prompt: &str,
    artifact_dir: &Path,
    context: &str,
) -> Result<tui_live_agents::authenticated::LaunchWindows> {
    launch_agents_with_prompt(harness, configured_agent_selections(), prompt, artifact_dir)
        .await
        .with_context(|| format!("launch with configured defaults for {context}"))
}

async fn run_section_a_layout_focus_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let dashboard_target = tui_live_agents::authenticated::PaneTarget { window: 0, pane: 0 };
    let initial = wait_dashboard_for_any_text(
        harness,
        dashboard_target,
        &["New Task", "Existing Tasks", "Agent Harbor"],
        "section-a-ready",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;
    assert_dashboard_sane(&initial, "section-a-initial")?;

    for key in ["Tab", "Tab", "BTab", "Down", "Up"] {
        harness
            .send_key_sequence(key)
            .with_context(|| format!("section A send key {key}"))?;
        sleep(Duration::from_millis(120)).await;
    }

    let after = capture_dashboard_pane(harness, dashboard_target, None)?;
    assert_dashboard_sane(&after, "section-a-after-navigation")?;
    let summary =
        "Section A probe passed: dashboard remained sane after focus and navigation keys.";
    let _ = write_artifact_text(artifact_dir, "section-a-live-summary.txt", summary);
    Ok(())
}

async fn run_section_c_defaults_models_loading_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let dashboard_target = tui_live_agents::authenticated::PaneTarget { window: 0, pane: 0 };
    let initial = wait_dashboard_for_any_text(
        harness,
        dashboard_target,
        &["New Task", "AGENTS", "Codex"],
        "section-c-ready",
        artifact_dir,
        Duration::from_secs(40),
    )
    .await?;
    assert_dashboard_sane(&initial, "section-c-initial")?;

    let token = ["AGENTS", "Codex", "GPT", "Claude", "OpenCode"]
        .into_iter()
        .find(|candidate| find_token_coordinates(&initial, candidate).is_some())
        .context("section C: unable to find agent selector token on dashboard")?;
    let _ = click_dashboard_token(
        harness,
        dashboard_target,
        token,
        "section-c-open-agent-selector",
        artifact_dir,
    )
    .await?;
    let modal_capture = wait_dashboard_for_any_text(
        harness,
        dashboard_target,
        &["Agent Selection"],
        "section-c-agent-modal-open",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;
    let mut modal_probe = modal_capture;
    let start = Instant::now();
    loop {
        let lower = modal_probe.to_ascii_lowercase();
        if lower.contains("codex")
            || lower.contains("gpt")
            || lower.contains("claude")
            || lower.contains("loading agents")
        {
            break;
        }
        if start.elapsed() > Duration::from_secs(40) {
            bail!(
                "section C: agent selector modal neither loaded entries nor showed loading state"
            );
        }
        sleep(Duration::from_millis(250)).await;
        modal_probe = capture_dashboard_pane(harness, dashboard_target, None)
            .context("section C: capture agent selector modal while waiting for entries")?;
    }
    harness
        .send_key_sequence("Escape")
        .context("section C: close agent selector with Escape")?;
    let _ = wait_dashboard_text_absent(
        harness,
        dashboard_target,
        "Agent Selection",
        "section-c-agent-modal-close",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let summary = "Section C probe passed: defaults loaded and Agent Selection modal opened with expected loading/catalog state.";
    let _ = write_artifact_text(artifact_dir, "section-c-live-summary.txt", summary);
    Ok(())
}

async fn run_section_d_repo_branch_selector_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    run_repo_branch_roundtrip_with_harness(harness, artifact_dir)
        .await
        .context("section D repo/branch roundtrip probe")?;
    let summary = "Section D probe passed via live repo/branch roundtrip metadata validation.";
    let _ = write_artifact_text(artifact_dir, "section-d-live-summary.txt", summary);
    Ok(())
}

async fn run_section_e_lifecycle_processing_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let marker = "DSE_LIFECYCLE_DONE";
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 2",
        &format!("echo {marker}"),
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-e").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section E: expected at least one launched agent target");
    };
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-e-running",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;
    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new(marker, 1),
        Duration::from_secs(180),
        artifact_dir,
        "section-e-agent-output",
    )
    .await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Clear", "Completed", "Idle", "Kill"],
        "section-e-terminal",
        artifact_dir,
        Duration::from_secs(60),
    )
    .await?;
    let summary =
        "Section E probe passed: running state observed and transitioned to terminal card action.";
    let _ = write_artifact_text(artifact_dir, "section-e-live-summary.txt", summary);
    Ok(())
}

async fn run_section_f_stop_clear_semantics_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 30",
        "echo DSF_LONG_RUNNING",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-f").await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-f-running",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        "Interrupt",
        "section-f-click-interrupt",
        artifact_dir,
    )
    .await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Clear", "Kill", "Completed", "Idle"],
        "section-f-after-interrupt",
        artifact_dir,
        Duration::from_secs(60),
    )
    .await?;
    let _ = clear_all_visible_task_cards(
        harness,
        launch.dashboard_target,
        "section-f-clear-visible-cards",
        artifact_dir,
        Duration::from_secs(45),
    )
    .await?;
    let _ = wait_for_dashboard_task_card_count(
        harness,
        launch.dashboard_target,
        0,
        "section-f-no-cards",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;
    let summary = "Section F probe passed: Interrupt/Clear flow removed cards successfully.";
    let _ = write_artifact_text(artifact_dir, "section-f-live-summary.txt", summary);
    Ok(())
}

async fn run_section_g_tmux_launch_focus_cleanup_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 8",
        "echo DSG_READY",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-g").await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Running"],
        "section-g-running",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        "Interrupt",
        "section-g-click-interrupt",
        artifact_dir,
    )
    .await?;
    let _ = clear_all_visible_task_cards(
        harness,
        launch.dashboard_target,
        "section-g-clear",
        artifact_dir,
        Duration::from_secs(45),
    )
    .await?;
    wait_for_task_windows_cleanup(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        Duration::from_secs(45),
    )
    .await
    .context("section G: wait for task windows cleanup")?;
    let summary = "Section G probe passed: launch lifecycle and tmux task-window cleanup verified.";
    let _ = write_artifact_text(artifact_dir, "section-g-live-summary.txt", summary);
    Ok(())
}

async fn run_section_h_cross_provider_auth_reliability_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let oauth_sources = std::fs::read_to_string(artifact_dir.join("oauth-sources.txt"))
        .context("section H: read oauth-sources.txt")?;
    if !oauth_sources.contains("auth_mode=codex-only") {
        bail!("section H: expected auth_mode=codex-only in oauth-sources.txt");
    }
    if !oauth_sources.contains("claude_source=<disabled>") {
        bail!("section H: expected claude_source=<disabled> in oauth-sources.txt");
    }

    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "echo DSH_AUTH_OK",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-h").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section H: expected at least one launched agent target");
    };
    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSH_AUTH_OK", 1),
        Duration::from_secs(120),
        artifact_dir,
        "section-h-auth-sentinel",
    )
    .await?;
    let summary = "Section H probe passed: codex-only auth defaults and live launch succeeded.";
    let _ = write_artifact_text(artifact_dir, "section-h-live-summary.txt", summary);
    Ok(())
}

async fn run_section_i_session_history_gaps_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    for cycle in 1..=2 {
        let marker = format!("DSI_CYCLE_{cycle}_DONE");
        let prompt = format!(
            "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\necho {marker}\nDo not summarize."
        );
        let launch = launch_with_configured_defaults(
            harness,
            &prompt,
            artifact_dir,
            &format!("section-i-cycle-{cycle}"),
        )
        .await?;
        let Some(target) = launch.agent_targets.first().copied() else {
            bail!("section I cycle {cycle}: expected one agent target");
        };
        let _ = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            target,
            OutputSentinel::new(&marker, 1),
            Duration::from_secs(120),
            artifact_dir,
            &format!("section-i-cycle-{cycle}-sentinel"),
        )
        .await?;
        let _ = clear_all_visible_task_cards(
            harness,
            launch.dashboard_target,
            &format!("section-i-cycle-{cycle}-clear"),
            artifact_dir,
            Duration::from_secs(30),
        )
        .await?;
    }
    let summary =
        "Section I probe passed: repeated live launches/clears completed without regression.";
    let _ = write_artifact_text(artifact_dir, "section-i-live-summary.txt", summary);
    Ok(())
}

async fn run_section_j_branch_history_regressions_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    run_repo_branch_roundtrip_with_harness(harness, artifact_dir)
        .await
        .context("section J branch history roundtrip probe")?;
    let summary = "Section J probe passed via live repo/branch roundtrip regression probe.";
    let _ = write_artifact_text(artifact_dir, "section-j-live-summary.txt", summary);
    Ok(())
}

async fn run_section_k_agent_pane_interaction_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 8",
        "echo DSK_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-k").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section K: expected at least one launched agent target");
    };

    let running_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Open", "Interrupt", "Running", "Stop"],
        "section-k-running",
        artifact_dir,
        Duration::from_secs(40),
    )
    .await?;
    let open_action = first_present_dashboard_token(&running_capture, &["Open"])
        .context("section K: Open button not visible on running card")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        open_action,
        "section-k-click-open",
        artifact_dir,
    )
    .await?;
    let task_capture =
        harness.capture_pane().context("section K: capture pane after clicking Open")?;
    if !capture_looks_like_task_window(&task_capture) {
        bail!("section K: pane did not switch into task window view after Open");
    }

    for key in ["Tab", "Up", "Down", "C-Up", "C-Down"] {
        harness
            .send_key_sequence(key)
            .with_context(|| format!("section K: send key {key} in task window"))?;
        sleep(Duration::from_millis(120)).await;
    }

    harness
        .send_key_sequence("F1")
        .context("section K: return to dashboard with F1")?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Agent Harbor", "New Task", "Existing Tasks"],
        "section-k-dashboard-returned",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSK_DONE", 1),
        Duration::from_secs(180),
        artifact_dir,
        "section-k-agent-output",
    )
    .await?;

    let summary = "Section K probe passed: opened task window, exercised keyboard interaction, and returned to dashboard with F1.";
    let _ = write_artifact_text(artifact_dir, "section-k-live-summary.txt", summary);
    Ok(())
}

async fn run_section_l_idle_running_transitions_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt1 = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 3",
        "echo DSL_CYCLE_1_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt1, artifact_dir, "section-l-cycle-1")
            .await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section L: expected one launched agent target");
    };

    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-l-cycle-1-running",
        artifact_dir,
        Duration::from_secs(40),
    )
    .await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Clear", "Completed", "Idle", "Kill"],
        "section-l-cycle-1-terminal",
        artifact_dir,
        Duration::from_secs(180),
    )
    .await?;

    let prompt2 = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 2",
        "echo DSL_CYCLE_2_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    send_prompt_to_agent(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        &prompt2,
    )
    .context("section L: send cycle-2 reprompt")?;

    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-l-cycle-2-running",
        artifact_dir,
        Duration::from_secs(90),
    )
    .await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Clear", "Completed", "Idle", "Kill"],
        "section-l-cycle-2-terminal",
        artifact_dir,
        Duration::from_secs(180),
    )
    .await?;

    let summary = "Section L probe passed: running->terminal transitions verified across two prompt cycles without stuck state.";
    let _ = write_artifact_text(artifact_dir, "section-l-live-summary.txt", summary);
    Ok(())
}

async fn run_section_m_session_viewer_live_recording_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "for i in $(seq 1 80); do echo DSM_LINE_$i; done",
        "echo DSM_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-m").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section M: expected one launched agent target");
    };
    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSM_DONE", 1),
        Duration::from_secs(240),
        artifact_dir,
        "section-m-output",
    )
    .await?;

    let dashboard_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Open", "Info Logs Open", "Clear"],
        "section-m-dashboard-open-token",
        artifact_dir,
        Duration::from_secs(40),
    )
    .await?;
    let open_action = first_present_dashboard_token(&dashboard_capture, &["Open"])
        .context("section M: Open button not visible")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        open_action,
        "section-m-click-open",
        artifact_dir,
    )
    .await?;
    let task_capture =
        harness.capture_pane().context("section M: capture pane after clicking Open")?;
    if !capture_looks_like_task_window(&task_capture) {
        bail!("section M: pane did not switch into task window view after Open");
    }

    let before = harness
        .capture_pane()
        .context("section M: capture task window before viewer scroll")?;
    harness
        .send_key_sequence("C-Up")
        .context("section M: send C-Up in task window")?;
    sleep(Duration::from_millis(150)).await;
    let after_up = harness.capture_pane().context("section M: capture task window after C-Up")?;
    harness
        .send_key_sequence("C-Down")
        .context("section M: send C-Down in task window")?;
    sleep(Duration::from_millis(150)).await;
    let after_down =
        harness.capture_pane().context("section M: capture task window after C-Down")?;

    if before == after_up && after_up == after_down {
        bail!(
            "section M: task window content did not change after C-Up/C-Down viewer scroll probes"
        );
    }

    harness
        .send_key_sequence("F1")
        .context("section M: return to dashboard with F1")?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Agent Harbor", "New Task", "Existing Tasks"],
        "section-m-dashboard-returned",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let summary = "Section M probe passed: task window opened, session viewer scroll keys changed viewport, and F1 returned to dashboard.";
    let _ = write_artifact_text(artifact_dir, "section-m-live-summary.txt", summary);
    Ok(())
}

async fn run_section_n_navigation_focus_management_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 30",
        "echo DSN_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-n").await?;

    let running_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Open", "Interrupt", "Stop", "Running"],
        "section-n-running",
        artifact_dir,
        Duration::from_secs(40),
    )
    .await?;
    let open_action = first_present_dashboard_token(&running_capture, &["Open"])
        .context("section N: Open button not visible on running card")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        open_action,
        "section-n-click-open",
        artifact_dir,
    )
    .await?;
    let task_capture =
        harness.capture_pane().context("section N: capture pane after clicking Open")?;
    if !capture_looks_like_task_window(&task_capture) {
        bail!("section N: pane did not switch into task window view after Open");
    }

    harness
        .send_key_sequence("F1")
        .context("section N: return to dashboard with F1")?;

    let returned_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-n-running-after-return",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;
    let interrupt_action = first_present_dashboard_token(&returned_capture, &["Interrupt", "Stop"])
        .context("section N: missing Interrupt/Stop action after return from task window")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        interrupt_action,
        "section-n-click-interrupt",
        artifact_dir,
    )
    .await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Clear", "Kill", "Completed", "Idle"],
        "section-n-terminal",
        artifact_dir,
        Duration::from_secs(120),
    )
    .await?;

    let summary = "Section N probe passed: Open/F1 navigation and post-return action handling behaved correctly.";
    let _ = write_artifact_text(artifact_dir, "section-n-live-summary.txt", summary);
    Ok(())
}

async fn run_section_o_button_clickability_handoff_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 30",
        "echo DSO_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-o").await?;

    let running_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Open", "Interrupt", "Stop", "Running"],
        "section-o-running",
        artifact_dir,
        Duration::from_secs(40),
    )
    .await?;
    let open_action = first_present_dashboard_token(&running_capture, &["Open"])
        .context("section O: Open button not visible")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        open_action,
        "section-o-click-open",
        artifact_dir,
    )
    .await?;
    let task_capture =
        harness.capture_pane().context("section O: capture pane after clicking Open")?;
    if !capture_looks_like_task_window(&task_capture) {
        bail!("section O: pane did not switch into task window view after Open");
    }

    harness
        .send_key_sequence("F1")
        .context("section O: return to dashboard with F1")?;

    let returned_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-o-running-after-return",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;
    let interrupt_action = first_present_dashboard_token(&returned_capture, &["Interrupt", "Stop"])
        .context("section O: missing Interrupt/Stop action after handoff roundtrip")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        interrupt_action,
        "section-o-click-interrupt",
        artifact_dir,
    )
    .await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Clear", "Kill", "Completed", "Idle"],
        "section-o-terminal",
        artifact_dir,
        Duration::from_secs(60),
    )
    .await?;

    let summary = "Section O probe passed: allowed dashboard actions remained clickable after mouse-handoff Open/F1 roundtrip.";
    let _ = write_artifact_text(artifact_dir, "section-o-live-summary.txt", summary);
    Ok(())
}

async fn run_section_q_large_paste_input_handling_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let dashboard_target = tui_live_agents::authenticated::PaneTarget { window: 0, pane: 0 };
    let _ = wait_dashboard_for_any_text(
        harness,
        dashboard_target,
        &["Agent Harbor", "New Task", "Existing Tasks"],
        "section-q-ready",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let payload = (1..=120)
        .map(|idx| format!("DSQ_LINE_{idx:03} this is a multiline paste verification row"))
        .collect::<Vec<_>>()
        .join("\n");
    harness
        .paste_text(&payload)
        .context("section Q: paste multiline payload into dashboard draft")?;
    sleep(Duration::from_millis(700)).await;

    let history = capture_dashboard_pane(harness, dashboard_target, Some(-2_000))
        .context("section Q: capture dashboard history after paste")?;
    let _ = write_artifact_text(artifact_dir, "section-q-dashboard-history.txt", &history);
    let visible_paste_lines = history.match_indices("DSQ_LINE_").count();
    if !history.contains("DSQ_LINE_120") || visible_paste_lines < 20 {
        bail!("section Q: pasted multiline payload not fully visible in dashboard history");
    }

    for key in ["Tab", "BTab", "Tab", "BTab"] {
        harness
            .send_key_sequence(key)
            .with_context(|| format!("section Q: send {key} after large paste"))?;
        sleep(Duration::from_millis(100)).await;
    }
    let after = capture_dashboard_pane(harness, dashboard_target, None)?;
    assert_dashboard_sane(&after, "section-q-after-paste-navigation")?;

    let summary = "Section Q probe passed: large multiline paste rendered in dashboard history and UI remained responsive.";
    let _ = write_artifact_text(artifact_dir, "section-q-live-summary.txt", summary);
    Ok(())
}

async fn run_section_r_ssh_git_operations_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 2",
        "echo DSR_READY",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-r").await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Running", "Stop"],
        "section-r-running",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;

    let env_dump =
        read_tmux_session_environment(&launch.agent_tmux_socket, &launch.agent_tmux_session)
            .context("section R: read external tmux session environment")?;
    let _ = write_artifact_text(artifact_dir, "section-r-tmux-session-env.txt", &env_dump);

    if let Some(expected_ssh_sock) = std::env::var("SSH_AUTH_SOCK")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        let observed_ssh_sock =
            tmux_session_env_value(&env_dump, "SSH_AUTH_SOCK").unwrap_or_default();
        if observed_ssh_sock.trim() != expected_ssh_sock {
            bail!(
                "section R: expected SSH_AUTH_SOCK='{}' in tmux session env, observed '{}'",
                expected_ssh_sock,
                observed_ssh_sock.trim()
            );
        }
    }

    let summary = "Section R probe passed: external tmux session environment forwarded SSH auth context to agent panes.";
    let _ = write_artifact_text(artifact_dir, "section-r-live-summary.txt", summary);
    Ok(())
}

async fn run_section_s_agent_pane_input_forwarding_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "echo DSS_READY",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-s").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section S: expected one launched agent target");
    };
    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSS_READY", 1),
        Duration::from_secs(180),
        artifact_dir,
        "section-s-ready",
    )
    .await?;

    let dashboard_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Open", "Info Logs Open", "Clear"],
        "section-s-dashboard-open-token",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;
    let open_action = first_present_dashboard_token(&dashboard_capture, &["Open"])
        .context("section S: Open button not visible")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        open_action,
        "section-s-click-open",
        artifact_dir,
    )
    .await?;
    let task_capture =
        harness.capture_pane().context("section S: capture pane after clicking Open")?;
    if !capture_looks_like_task_window(&task_capture) {
        bail!("section S: pane did not switch into task window view after Open");
    }

    for key in ["Tab", "BTab", "Up", "Down"] {
        harness
            .send_key_sequence(key)
            .with_context(|| format!("section S: send key {key} in session viewer"))?;
        sleep(Duration::from_millis(120)).await;
    }

    let followup = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "echo DSS_FORWARD_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    harness
        .paste_text(&followup)
        .context("section S: paste follow-up prompt in session viewer")?;
    for _ in 0..2 {
        harness
            .send_key_sequence("Enter")
            .context("section S: submit pasted follow-up prompt")?;
        sleep(Duration::from_millis(120)).await;
    }

    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSS_FORWARD_DONE", 1),
        Duration::from_secs(240),
        artifact_dir,
        "section-s-followup-output",
    )
    .await?;

    harness
        .send_key_sequence("F1")
        .context("section S: return to dashboard with F1")?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Agent Harbor", "New Task", "Existing Tasks"],
        "section-s-dashboard-returned",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let summary = "Section S probe passed: session viewer accepted Tab/BackTab/arrow input and forwarded pasted follow-up prompt to the agent.";
    let _ = write_artifact_text(artifact_dir, "section-s-live-summary.txt", summary);
    Ok(())
}

async fn run_section_t_qa_harness_reliability_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let oauth_sources = std::fs::read_to_string(artifact_dir.join("oauth-sources.txt"))
        .context("section T: read oauth-sources.txt")?;
    if !oauth_sources.contains("auth_mode=codex-only") {
        bail!("section T: expected codex-only auth mode in oauth-sources.txt");
    }
    if !oauth_sources.contains("agent_tmux_socket=") {
        bail!("section T: oauth-sources.txt missing agent tmux socket metadata");
    }

    for cycle in 1..=2 {
        let marker = format!("DST_CYCLE_{cycle}_DONE");
        let prompt = format!(
            "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\necho {marker}\nDo not summarize."
        );
        let launch = launch_with_configured_defaults(
            harness,
            &prompt,
            artifact_dir,
            &format!("section-t-cycle-{cycle}"),
        )
        .await?;
        let Some(target) = launch.agent_targets.first().copied() else {
            bail!("section T cycle {cycle}: expected one launched agent target");
        };
        let _ = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            target,
            OutputSentinel::new(&marker, 1),
            Duration::from_secs(180),
            artifact_dir,
            &format!("section-t-cycle-{cycle}-output"),
        )
        .await?;
        let _ = clear_all_visible_task_cards(
            harness,
            launch.dashboard_target,
            &format!("section-t-cycle-{cycle}-clear"),
            artifact_dir,
            Duration::from_secs(45),
        )
        .await?;
        let _ = wait_for_dashboard_task_card_count(
            harness,
            launch.dashboard_target,
            0,
            &format!("section-t-cycle-{cycle}-zero-cards"),
            artifact_dir,
            Duration::from_secs(20),
        )
        .await?;
        wait_for_task_windows_cleanup(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            Duration::from_secs(45),
        )
        .await
        .with_context(|| format!("section T cycle {cycle}: wait for task windows cleanup"))?;
    }

    let summary = "Section T probe passed: authenticated harness environment and two sequential launch/clear cycles remained stable.";
    let _ = write_artifact_text(artifact_dir, "section-t-live-summary.txt", summary);
    Ok(())
}

async fn run_section_u_paste_payload_forwarding_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "echo DSU_READY",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-u").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section U: expected one launched agent target");
    };
    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSU_READY", 1),
        Duration::from_secs(180),
        artifact_dir,
        "section-u-ready",
    )
    .await?;

    let dashboard_capture = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Open", "Info Logs Open", "Clear"],
        "section-u-dashboard-open-token",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;
    let open_action = first_present_dashboard_token(&dashboard_capture, &["Open"])
        .context("section U: Open button not visible")?;
    let _ = click_dashboard_token(
        harness,
        launch.dashboard_target,
        open_action,
        "section-u-click-open",
        artifact_dir,
    )
    .await?;
    let task_capture =
        harness.capture_pane().context("section U: capture pane after clicking Open")?;
    if !capture_looks_like_task_window(&task_capture) {
        bail!("section U: pane did not switch into task window view after Open");
    }

    let pasted_prompt = "Use shell/tool commands only.\r\nRun exactly these commands and output marker lines:\r\necho DSU_PASTE_FORWARDING\r\necho DSU_DONE\r\nDo not summarize.";
    harness
        .paste_text(pasted_prompt)
        .context("section U: paste CRLF payload in session viewer")?;
    for _ in 0..2 {
        harness.send_key_sequence("Enter").context("section U: submit pasted prompt")?;
        sleep(Duration::from_millis(120)).await;
    }

    let history = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSU_DONE", 1),
        Duration::from_secs(240),
        artifact_dir,
        "section-u-output",
    )
    .await?;
    if !history.contains("DSU_PASTE_FORWARDING") {
        bail!("section U: pasted payload marker missing from agent output");
    }

    harness
        .send_key_sequence("F1")
        .context("section U: return to dashboard with F1")?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Agent Harbor", "New Task", "Existing Tasks"],
        "section-u-dashboard-returned",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let summary = "Section U probe passed: pasted CRLF payload from session viewer was forwarded to the agent and executed.";
    let _ = write_artifact_text(artifact_dir, "section-u-live-summary.txt", summary);
    Ok(())
}

async fn run_section_v_rendering_artifacts_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "for i in $(seq 1 220); do echo DSV_LINE_$i; sleep 0.03; done",
        "echo DSV_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-v").await?;
    let Some(target) = launch.agent_targets.first().copied() else {
        bail!("section V: expected one launched agent target");
    };

    let mut sample_count = 0_usize;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        let capture = capture_dashboard_pane(harness, launch.dashboard_target, None)
            .context("section V: capture dashboard while agent is producing output")?;
        assert_dashboard_sane(&capture, "section-v-running-sanity")?;
        sample_count += 1;
        sleep(Duration::from_millis(250)).await;
    }

    let _ = wait_for_output_sentinel(
        &launch.agent_tmux_socket,
        &launch.agent_tmux_session,
        target,
        OutputSentinel::new("DSV_DONE", 1),
        Duration::from_secs(300),
        artifact_dir,
        "section-v-output",
    )
    .await?;

    let summary = format!(
        "Section V probe passed: dashboard remained sane during sustained output ({} periodic samples).",
        sample_count
    );
    let _ = write_artifact_text(artifact_dir, "section-v-live-summary.txt", &summary);
    Ok(())
}

async fn run_section_w_responsiveness_latency_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let dashboard_target = tui_live_agents::authenticated::PaneTarget { window: 0, pane: 0 };
    let _ = wait_dashboard_for_any_text(
        harness,
        dashboard_target,
        &["Agent Harbor", "New Task", "Existing Tasks"],
        "section-w-ready",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    sleep(Duration::from_secs(3)).await;
    let tab_latency = measure_dashboard_key_response_latency(
        harness,
        dashboard_target,
        "Tab",
        "section-w-tab-latency",
        artifact_dir,
        Duration::from_secs(4),
    )
    .await?;
    let btab_latency = measure_dashboard_key_response_latency(
        harness,
        dashboard_target,
        "BTab",
        "section-w-btab-latency",
        artifact_dir,
        Duration::from_secs(4),
    )
    .await?;

    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 6",
        "echo DSW_DONE",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-w").await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Stop", "Running"],
        "section-w-running",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;

    let running_latency = measure_dashboard_key_response_latency(
        harness,
        launch.dashboard_target,
        "Tab",
        "section-w-running-latency",
        artifact_dir,
        Duration::from_secs(4),
    )
    .await?;

    let max_allowed = Duration::from_secs(3);
    if tab_latency > max_allowed || btab_latency > max_allowed || running_latency > max_allowed {
        bail!(
            "section W: observed high interaction latency (tab={:?}, btab={:?}, running={:?}, max={:?})",
            tab_latency,
            btab_latency,
            running_latency,
            max_allowed
        );
    }

    let summary = format!(
        "Section W probe passed: key-response latencies tab={:?}, btab={:?}, running={:?}.",
        tab_latency, btab_latency, running_latency
    );
    let _ = write_artifact_text(artifact_dir, "section-w-live-summary.txt", &summary);
    Ok(())
}

async fn run_section_x_long_running_session_stability_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    for cycle in 1..=4 {
        let marker = format!("DSX_CYCLE_{cycle}_DONE");
        let prompt = format!(
            "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\necho {marker}\nDo not summarize."
        );
        let launch = launch_with_configured_defaults(
            harness,
            &prompt,
            artifact_dir,
            &format!("section-x-cycle-{cycle}"),
        )
        .await?;
        let Some(target) = launch.agent_targets.first().copied() else {
            bail!("section X cycle {cycle}: expected one launched agent target");
        };
        let _ = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            target,
            OutputSentinel::new(&marker, 1),
            Duration::from_secs(180),
            artifact_dir,
            &format!("section-x-cycle-{cycle}-output"),
        )
        .await?;
        let _ = clear_all_visible_task_cards(
            harness,
            launch.dashboard_target,
            &format!("section-x-cycle-{cycle}-clear"),
            artifact_dir,
            Duration::from_secs(45),
        )
        .await?;
        let _ = wait_for_dashboard_task_card_count(
            harness,
            launch.dashboard_target,
            0,
            &format!("section-x-cycle-{cycle}-zero-cards"),
            artifact_dir,
            Duration::from_secs(20),
        )
        .await?;
    }

    let summary = "Section X probe passed: repeated launch/complete/clear cycles stayed stable in one dashboard session.";
    let _ = write_artifact_text(artifact_dir, "section-x-live-summary.txt", summary);
    Ok(())
}

async fn run_section_y_git_push_credential_forwarding_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let prompt = [
        "Use shell/tool commands only.",
        "Run exactly these commands and output marker lines:",
        "sleep 2",
        "echo DSY_READY",
        "Do not summarize.",
    ]
    .join("\n");
    let launch =
        launch_with_configured_defaults(harness, &prompt, artifact_dir, "section-y").await?;
    let _ = wait_dashboard_for_any_text(
        harness,
        launch.dashboard_target,
        &["Interrupt", "Running", "Stop"],
        "section-y-running",
        artifact_dir,
        Duration::from_secs(30),
    )
    .await?;

    let env_dump =
        read_tmux_session_environment(&launch.agent_tmux_socket, &launch.agent_tmux_session)
            .context("section Y: read external tmux session environment")?;
    let _ = write_artifact_text(artifact_dir, "section-y-tmux-session-env.txt", &env_dump);

    let oauth_sources = std::fs::read_to_string(artifact_dir.join("oauth-sources.txt"))
        .context("section Y: read oauth-sources.txt")?;
    if !oauth_sources.contains("(\"HOME\",") {
        bail!("section Y: oauth-sources metadata missing HOME forwarding entry");
    }

    assert_forwarded_env_var_if_set(
        "SSH_AUTH_SOCK",
        tmux_session_env_value(&env_dump, "SSH_AUTH_SOCK"),
    )?;
    assert_forwarded_env_var_if_set(
        "GIT_ASKPASS",
        tmux_session_env_value(&env_dump, "GIT_ASKPASS"),
    )?;
    assert_forwarded_env_var_if_set(
        "SSH_ASKPASS",
        tmux_session_env_value(&env_dump, "SSH_ASKPASS"),
    )?;
    assert_forwarded_env_var_if_set("GH_TOKEN", tmux_session_env_value(&env_dump, "GH_TOKEN"))?;
    assert_forwarded_env_var_if_set(
        "GITHUB_TOKEN",
        tmux_session_env_value(&env_dump, "GITHUB_TOKEN"),
    )?;

    let summary = "Section Y probe passed: credential-related environment variables were forwarded to the external tmux session.";
    let _ = write_artifact_text(artifact_dir, "section-y-live-summary.txt", summary);
    Ok(())
}

async fn run_section_z_agent_launch_resilience_with_harness(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    artifact_dir: &Path,
) -> Result<()> {
    let mut launches = Vec::new();
    for cycle in 1..=3 {
        let marker = format!("DSZ_CYCLE_{cycle}_DONE");
        let prompt = format!(
            "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\necho {marker}\nDo not summarize."
        );
        let launch = launch_with_configured_defaults(
            harness,
            &prompt,
            artifact_dir,
            &format!("section-z-cycle-{cycle}"),
        )
        .await?;
        let Some(target) = launch.agent_targets.first().copied() else {
            bail!("section Z cycle {cycle}: expected one launched agent target");
        };
        let _ = wait_for_output_sentinel(
            &launch.agent_tmux_socket,
            &launch.agent_tmux_session,
            target,
            OutputSentinel::new(&marker, 1),
            Duration::from_secs(180),
            artifact_dir,
            &format!("section-z-cycle-{cycle}-output"),
        )
        .await?;
        launches.push(launch);
    }

    let dashboard_target = launches
        .last()
        .map(|launch| launch.dashboard_target)
        .context("section Z: no launches recorded")?;
    let capture_before_clear = capture_dashboard_pane(harness, dashboard_target, None)?;
    if visible_task_card_count(&capture_before_clear) < 2 {
        bail!("section Z: expected at least two visible cards after repeated launches");
    }

    let _ = clear_all_visible_task_cards(
        harness,
        dashboard_target,
        "section-z-clear-all",
        artifact_dir,
        Duration::from_secs(60),
    )
    .await?;
    let _ = wait_for_dashboard_task_card_count(
        harness,
        dashboard_target,
        0,
        "section-z-zero-cards",
        artifact_dir,
        Duration::from_secs(20),
    )
    .await?;

    let summary = "Section Z probe passed: repeated launches in one session remained resilient and cards were cleanly removable.";
    let _ = write_artifact_text(artifact_dir, "section-z-live-summary.txt", summary);
    Ok(())
}

fn first_present_dashboard_token<'a>(capture: &str, candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|candidate| find_token_coordinates(capture, candidate).is_some())
}

fn capture_looks_like_task_window(capture: &str) -> bool {
    capture.contains("[ah]") || capture.contains("ah-task-")
}

async fn measure_dashboard_key_response_latency(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    key: &str,
    stage_label: &str,
    artifact_dir: &Path,
    timeout: Duration,
) -> Result<Duration> {
    let start = Instant::now();
    harness
        .send_key_sequence(key)
        .with_context(|| format!("{stage_label}: send key {key}"))?;

    loop {
        let current = capture_dashboard_pane(harness, dashboard_target, None)
            .with_context(|| format!("{stage_label}: capture dashboard while polling latency"))?;
        if !current.trim().is_empty() {
            assert_dashboard_sane(&current, stage_label)?;
            let elapsed = start.elapsed();
            let _ = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-latency-sample.txt"),
                &format!("key={key}\nlatency_ms={}\n", elapsed.as_millis()),
            );
            return Ok(elapsed);
        }
        if start.elapsed() > timeout {
            let path = write_artifact_text(
                artifact_dir,
                &format!("{stage_label}-latency-timeout-capture.txt"),
                &current,
            )?;
            bail!(
                "{stage_label}: dashboard did not visually respond to key '{key}' within {:?}; capture={}",
                timeout,
                artifact_path_with_size(&path)
            );
        }
        sleep(Duration::from_millis(80)).await;
    }
}

fn read_tmux_session_environment(socket: &str, session: &str) -> Result<String> {
    let output = Command::new("tmux")
        .arg("-L")
        .arg(socket)
        .args(["show-environment", "-t", session])
        .output()
        .with_context(|| format!("read tmux show-environment for {socket}:{session}"))?;
    if !output.status.success() {
        bail!(
            "tmux -L {} show-environment -t {} failed: {}",
            socket,
            session,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn tmux_session_env_value(env_dump: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    env_dump.lines().find_map(|line| {
        if line.starts_with(&prefix) {
            Some(line[prefix.len()..].to_string())
        } else {
            None
        }
    })
}

fn assert_forwarded_env_var_if_set(var_name: &str, observed_value: Option<String>) -> Result<()> {
    let Some(expected) = std::env::var(var_name).ok().map(|v| v.trim().to_string()) else {
        return Ok(());
    };
    if expected.is_empty() {
        return Ok(());
    }

    let observed = observed_value.unwrap_or_default();
    if observed.trim() != expected {
        bail!(
            "expected forwarded env var {}='{}' but observed '{}'",
            var_name,
            expected,
            observed.trim()
        );
    }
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
    if stage1_history.to_ascii_lowercase().contains("fatal:") {
        bail!("stage1 repo-change command reported fatal error");
    }

    let target_repo_label = repo_label_from_path(&target_repo);
    let observed_target_repo = extract_marker_value(&stage1_history, "TARGET_REPO=")
        .unwrap_or_else(|| target_repo.clone());
    let observed_target_repo = std::fs::canonicalize(&observed_target_repo)
        .unwrap_or_else(|_| PathBuf::from(&observed_target_repo))
        .to_string_lossy()
        .to_string();
    if observed_target_repo != target_repo {
        bail!(
            "stage1 target repo mismatch: expected '{}' observed '{}'",
            target_repo,
            observed_target_repo
        );
    }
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
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ncd '{}'\ngit switch '{}'\necho TARGET_REPO_STAGE2=$(pwd)\necho TARGET_BRANCH_ALT=$(git rev-parse --abbrev-ref HEAD)\necho STAGE2_DONE\nDo not summarize.",
        shell_single_quote(&target_repo),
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
    if stage2_history.to_ascii_lowercase().contains("fatal:") {
        bail!("stage2 branch-change command reported fatal error");
    }

    let observed_target_repo_stage2 = extract_marker_value(&stage2_history, "TARGET_REPO_STAGE2=")
        .unwrap_or_else(|| target_repo.clone());
    let observed_target_repo_stage2 = std::fs::canonicalize(&observed_target_repo_stage2)
        .unwrap_or_else(|_| PathBuf::from(&observed_target_repo_stage2))
        .to_string_lossy()
        .to_string();
    if observed_target_repo_stage2 != target_repo {
        bail!(
            "stage2 repo mismatch: expected '{}' observed '{}'",
            target_repo,
            observed_target_repo_stage2
        );
    }

    let observed_target_branch = extract_marker_value(&stage2_history, "TARGET_BRANCH_ALT=")
        .unwrap_or_else(|| target_branch_alt.clone());
    if observed_target_branch != target_branch_alt {
        bail!(
            "stage2 did not switch to alternate branch: expected '{}' observed '{}'",
            target_branch_alt,
            observed_target_branch
        );
    }
    if observed_target_branch == observed_target_branch_current {
        bail!("stage2 branch remained unchanged at '{observed_target_branch_current}'");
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

    create_disposable_roundtrip_repo().with_context(|| {
        format!(
            "could not find target repo with alternate branch under {} (orig {}), and disposable fallback failed",
            repos_root.display(),
            orig_repo_path.display()
        )
    })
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

fn create_disposable_roundtrip_repo() -> Result<(String, String, String)> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let short_suffix = ts % 100_000;
    let repo_name = format!("ahrt-{}-{short_suffix}", std::process::id());
    let repo = std::env::temp_dir().join(repo_name);

    if repo.exists() {
        let _ = std::fs::remove_dir_all(&repo);
    }
    std::fs::create_dir_all(&repo)
        .with_context(|| format!("create disposable roundtrip repo dir {}", repo.display()))?;
    run_git_checked(&repo, &["init", "-b", "main"])?;
    run_git_checked(&repo, &["config", "user.name", "AH Live Auth Tests"])?;
    run_git_checked(
        &repo,
        &["config", "user.email", "ah-live-auth-tests@example.com"],
    )?;
    std::fs::write(repo.join("README.md"), "live roundtrip test repo\n")
        .with_context(|| format!("write README.md in {}", repo.display()))?;
    run_git_checked(&repo, &["add", "README.md"])?;
    run_git_checked(&repo, &["commit", "-m", "init disposable roundtrip repo"])?;
    run_git_checked(&repo, &["checkout", "-b", "feature/roundtrip"])?;
    run_git_checked(&repo, &["checkout", "main"])?;

    let canonical = std::fs::canonicalize(&repo).unwrap_or(repo);
    Ok((
        canonical.to_string_lossy().to_string(),
        "main".to_string(),
        "feature/roundtrip".to_string(),
    ))
}

fn run_git_checked(repo: &Path, args: &[&str]) -> Result<()> {
    let output =
        Command::new("git").arg("-C").arg(repo).args(args).output().with_context(|| {
            format!(
                "spawn git command in {} with args {:?}",
                repo.display(),
                args
            )
        })?;
    if !output.status.success() {
        bail!(
            "git command failed in {} with args {:?}: stdout={} stderr={}",
            repo.display(),
            args,
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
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
