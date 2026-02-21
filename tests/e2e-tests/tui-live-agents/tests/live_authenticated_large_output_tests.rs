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

    test_result.with_context(|| format!("artifacts: {}", artifact_dir.display()))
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

    wait_dashboard_for_repo(
        harness,
        launch.dashboard_target,
        &orig_repo_label,
        "stage0-orig-repo",
        artifact_dir,
    )
    .await
    .context("dashboard should show original repo label after launch")?;
    wait_dashboard_for_branch(
        harness,
        launch.dashboard_target,
        &orig_branch,
        "stage0-orig-branch",
        artifact_dir,
    )
    .await
    .context("dashboard should show original branch after launch")?;

    let (target_repo, _target_branch_current, target_branch_alt) =
        select_target_repo_with_alt_branch(&orig_repo)
            .context("select target repository with alternate branch for roundtrip test")?;

    let stage1_prompt = format!(
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ncd '{}'\necho TARGET_REPO=$(pwd)\necho STAGE1_DONE\nDo not summarize.",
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
    wait_dashboard_for_repo(
        harness,
        launch.dashboard_target,
        &target_repo_label,
        "stage1-target-repo",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect target repo after repo change")?;

    let stage2_prompt = format!(
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ngit switch --discard-changes '{}'\necho TARGET_BRANCH_ALT=$(git rev-parse --abbrev-ref HEAD)\necho STAGE2_DONE\nDo not summarize.",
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
    if observed_target_branch == orig_branch {
        bail!(
            "stage2 did not produce a branch change (observed branch remained '{observed_target_branch}')"
        );
    }

    wait_dashboard_for_repo(
        harness,
        launch.dashboard_target,
        &target_repo_label,
        "stage2-target-repo",
        artifact_dir,
    )
    .await
    .context("dashboard should keep target repo after branch change")?;
    wait_dashboard_for_branch(
        harness,
        launch.dashboard_target,
        &observed_target_branch,
        "stage2-target-branch",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect target branch change")?;

    let stage3_prompt = format!(
        "Use shell/tool commands only.\nRun exactly these commands and output marker lines:\ncd '{}'\ngit switch --discard-changes '{}'\necho RETURN_REPO=$(pwd)\necho RETURN_BRANCH=$(git rev-parse --abbrev-ref HEAD)\necho STAGE3_DONE\nDo not summarize.",
        shell_single_quote(&orig_repo),
        shell_single_quote(&orig_branch)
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
    wait_dashboard_for_repo(
        harness,
        launch.dashboard_target,
        &returned_repo_label,
        "stage3-return-repo",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect returned repo")?;
    wait_dashboard_for_branch(
        harness,
        launch.dashboard_target,
        &returned_branch,
        "stage3-return-branch",
        artifact_dir,
    )
    .await
    .context("dashboard should reflect returned branch")?;

    let summary = format!(
        "orig_repo={orig_repo}\norig_branch={orig_branch}\ntarget_repo={target_repo}\ntarget_branch_alt={target_branch_alt}\nobserved_target_branch={observed_target_branch}\nreturned_repo={returned_repo}\nreturned_branch={returned_branch}\ndashboard_target={:?}\nagent_target={:?}\nagent_tmux_socket={}\nagent_tmux_session={}",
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
        if current_branch.is_empty() {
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

    Ok(())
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

async fn wait_dashboard_for_repo(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    repo_label: &str,
    stage_label: &str,
    artifact_dir: &Path,
) -> Result<String> {
    wait_dashboard_for_tokens(
        harness,
        dashboard_target,
        &[format!("📁 {repo_label}"), repo_label.to_string()],
        stage_label,
        artifact_dir,
    )
    .await
}

async fn wait_dashboard_for_branch(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    branch: &str,
    stage_label: &str,
    artifact_dir: &Path,
) -> Result<String> {
    let probes = branch_visibility_probes(branch);
    wait_dashboard_for_tokens(
        harness,
        dashboard_target,
        &probes,
        stage_label,
        artifact_dir,
    )
    .await
}

async fn wait_dashboard_for_tokens(
    harness: &tui_live_agents::harness::LiveDashboardHarness,
    dashboard_target: tui_live_agents::authenticated::PaneTarget,
    probes: &[String],
    stage_label: &str,
    artifact_dir: &Path,
) -> Result<String> {
    let start = Instant::now();
    let mut last_capture = capture_dashboard_pane(harness, dashboard_target, None)
        .context("initial dashboard capture for token wait")?;

    loop {
        if probes.iter().any(|probe| !probe.is_empty() && last_capture.contains(probe)) {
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
            bail!(
                "dashboard did not show any expected token {:?} for {stage_label}; current={} history={}",
                probes,
                artifact_path_with_size(&current_path),
                artifact_path_with_size(&history_path)
            );
        }

        sleep(DASHBOARD_POLL_INTERVAL).await;
        last_capture = capture_dashboard_pane(harness, dashboard_target, None)
            .context("poll dashboard capture while waiting for token")?;
    }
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
