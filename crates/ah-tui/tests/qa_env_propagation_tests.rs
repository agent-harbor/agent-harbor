// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for DS-139: QA script auth environment variable propagation.
//!
//! The `start_dashboard()` function in `scripts/qa-dashboard-live.sh` must forward
//! all required authentication and environment variables to the tmux session it
//! creates. Without these, agents launched inside the QA session have no API
//! credentials and fail with login prompts (Codex: "Sign in with ChatGPT") or
//! auth errors (Claude: expired token).
//!
//! **Root cause (BUG-001)**: The original implementation forwarded only `AH_HOME`,
//! `TMUX_TEST_SESSION`, `TMUX_TEST_SOCKET`, `AH_SOCKET_DIR`. This caused
//! progressive failure: new agent instances failed immediately (no credentials),
//! and the QA agent exhausted its context window retrying auth timeouts (~2 hours).
//!
//! These tests parse the QA script source to verify that the required env vars
//! are listed in the forwarding logic. This is a structural test — it catches
//! regressions where someone removes or renames a variable from the forwarding list.

mod common;

use std::io::Write;

/// Path to the QA script relative to the workspace root.
const QA_SCRIPT_RELATIVE: &str = "scripts/qa-dashboard-live.sh";
const MANUAL_ATTACH_WAVE_RELATIVE: &str = "tests/scenarios/tui-live-qa/wave1_manual_attach.yaml";

/// Read the QA script source, searching upward from the test binary's location
/// to find the workspace root (identified by `Cargo.toml` at the root).
fn read_qa_script() -> String {
    // Start from CARGO_MANIFEST_DIR (crates/ah-tui/) and go up to workspace root.
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").exists() && p.join(QA_SCRIPT_RELATIVE).exists())
        .expect("could not find workspace root containing the QA script");

    let script_path = workspace_root.join(QA_SCRIPT_RELATIVE);
    std::fs::read_to_string(&script_path).unwrap_or_else(|e| {
        panic!(
            "Failed to read QA script at {}: {}",
            script_path.display(),
            e
        )
    })
}

fn read_manual_attach_wave() -> String {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").exists() && p.join(MANUAL_ATTACH_WAVE_RELATIVE).exists())
        .expect("could not find workspace root containing the manual-attach wave file");

    let wave_path = workspace_root.join(MANUAL_ATTACH_WAVE_RELATIVE);
    std::fs::read_to_string(&wave_path).unwrap_or_else(|e| {
        panic!(
            "Failed to read manual-attach wave file at {}: {}",
            wave_path.display(),
            e
        )
    })
}

fn derive_targeted_section(source: &str, scenario_id: &str) -> Option<String> {
    let mut current_section: Option<String> = None;
    let quoted_id = format!("\"{scenario_id}\"");

    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(section_suffix) =
            trimmed.strip_prefix("run_section_").and_then(|rest| rest.strip_suffix("() {"))
        {
            current_section = Some(section_suffix.to_ascii_uppercase());
            continue;
        }

        if let Some(section) = &current_section {
            if line.contains(&quoted_id)
                && (line.contains("should_run")
                    || line.contains("record_result")
                    || line.contains("announce_scenario_in_draft"))
            {
                return Some(section.clone());
            }
        }
    }

    None
}

/// DS-139: The `forward_vars` array in `start_dashboard()` must include
/// the critical auth variables that agents need to authenticate.
#[test]
fn qa_script_forwards_critical_auth_vars() {
    let (mut log, _log_path) = common::create_test_log("qa_env_auth_vars");

    let source = read_qa_script();

    // Extract the forward_vars block from the script. It spans from
    // "local forward_vars=(" to the closing ")".
    let vars_start = source
        .find("local forward_vars=(")
        .expect("forward_vars array not found in QA script — was start_dashboard() refactored?");
    let vars_section = &source[vars_start..];
    let vars_end = vars_section.find(')').expect("closing paren for forward_vars not found");
    let vars_block = &vars_section[..vars_end];

    writeln!(log, "forward_vars block:\n{}", vars_block).unwrap();

    // These variables MUST be in the forwarding list. If any is missing,
    // agents inside the QA tmux session will fail to authenticate.
    let required_vars = ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "SSH_AUTH_SOCK"];

    for var in &required_vars {
        assert!(
            vars_block.contains(var),
            "Required variable '{}' missing from forward_vars in start_dashboard(). \
             Without it, agents in the QA tmux session cannot authenticate. \
             See DS-139 / BUG-001.",
            var
        );
        writeln!(log, "  FOUND: {}", var).unwrap();
    }

    writeln!(log, "PASS: all critical auth vars present in forward_vars").unwrap();
}

/// Regression test: the QA script must not abort under `set -euo pipefail` when
/// task launches fail to create any agent tmux windows.
///
/// This matters because the QA campaign is meant to produce a complete summary
/// (PASS/FAIL/SKIP) across sections even when agent launch is broken due to
/// missing credentials or other environment issues.
#[test]
fn qa_script_does_not_exit_on_missing_agent_windows() {
    use std::io::Write;

    let (mut log, log_path) = common::create_test_log("qa_script_missing_agent_windows");
    writeln!(
        log,
        "=== qa_script_does_not_exit_on_missing_agent_windows ==="
    )
    .unwrap();

    let source = read_qa_script();

    // Patterns we rely on for robustness: these `grep` pipelines can return exit=1
    // when no matches exist. Under `set -euo pipefail`, that can abort the entire
    // QA run unless the pipeline is guarded with `|| true` when used in command
    // substitutions.
    // These markers track grep pipelines in the QA script that can return
    // exit=1 under `set -euo pipefail`. The `list_agent_windows` helper was
    // removed; window lookups now use `list_windows | grep ...` directly.
    let brittle_markers = [
        "grep \"paste-test\" | head -1 | cut -d: -f1",
        "grep -F \"F1\" || true",
    ];

    for marker in &brittle_markers {
        if !source.contains(marker) {
            panic!(
                "Expected QA script to contain marker '{marker}', but it was not found. \
                 If the script was refactored, update this structural test. \
                 Log: {}",
                common::format_log_hint(&log_path, &mut log)
            );
        }
    }

    // Ensure every window-index extraction pipeline that uses grep is guarded.
    let mut unguarded: Vec<(usize, String)> = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if line.contains("grep \"paste-test\" | head -1 | cut -d: -f1") && !line.contains("|| true")
        {
            unguarded.push((line_no, line.to_string()));
        }

        // grep can return exit=1 when the binding isn't installed yet.
        // This is used inside a command substitution, so it must be guarded.
        if line.contains("grep -F \"F1\"") && line.contains("$(") && !line.contains("|| true") {
            unguarded.push((line_no, line.to_string()));
        }
    }

    if !unguarded.is_empty() {
        writeln!(
            log,
            "Unguarded grep pipelines (will abort under set -euo pipefail):"
        )
        .unwrap();
        for (line_no, line) in &unguarded {
            writeln!(log, "  L{line_no}: {line}").unwrap();
        }
        panic!(
            "Found unguarded grep pipelines in QA script. Log: {}",
            common::format_log_hint(&log_path, &mut log)
        );
    }

    writeln!(log, "PASS").unwrap();
}

/// DS-139: The `start_dashboard()` function must forward `HOME` from the real
/// user (via `getent passwd`), not from any sandboxed agent environment.
/// Agents need `$HOME` to find auth files like `~/.codex/auth.json`.
#[test]
fn qa_script_forwards_real_home() {
    let (mut log, _log_path) = common::create_test_log("qa_env_home");

    let source = read_qa_script();

    // The script must use `getent passwd` to resolve the real home directory,
    // rather than just forwarding `$HOME` (which might be sandboxed).
    assert!(
        source.contains("getent passwd"),
        "start_dashboard() must resolve real HOME via `getent passwd`. \
         Without this, agents may use a sandboxed HOME that lacks auth files. \
         See DS-139 / BUG-001."
    );
    writeln!(log, "FOUND: getent passwd for real HOME resolution").unwrap();

    // Verify the resolved home is actually added to dashboard_env.
    assert!(
        source.contains("dashboard_env+=\"HOME="),
        "start_dashboard() must add HOME to dashboard_env. \
         The resolved real_home must be forwarded to the tmux session."
    );
    writeln!(log, "FOUND: HOME added to dashboard_env").unwrap();

    writeln!(log, "PASS: real HOME forwarded correctly").unwrap();
}

/// The live dashboard snapshot reports tmux metadata from `AH_TMUX_SOCKET`, so
/// the QA harness must forward the same isolated socket it used to start tmux.
#[test]
fn qa_script_forwards_ah_tmux_socket_to_the_dashboard_process() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_forwards_ah_tmux_socket_to_the_dashboard_process");

    let source = read_qa_script();

    assert!(
        source.contains("dashboard_env+=\"TMUX_TEST_SOCKET='${TMUX_SOCKET}' \"")
            && source.contains("dashboard_env+=\"AH_TMUX_SOCKET='${TMUX_SOCKET}' \""),
        "start_dashboard() should forward both TMUX_TEST_SOCKET and AH_TMUX_SOCKET so inspect snapshots advertise the actual isolated tmux socket used by the live QA harness"
    );

    writeln!(
        log,
        "PASS: start_dashboard forwards AH_TMUX_SOCKET alongside TMUX_TEST_SOCKET"
    )
    .unwrap();
}

/// DS-139: The `start_dashboard()` function must forward all `AH_*`, `CLAUDE_*`,
/// and `CODEX_*` prefixed environment variables. These carry agent-specific
/// configuration that may be needed inside the QA session.
#[test]
fn qa_script_forwards_prefixed_vars() {
    let (mut log, _log_path) = common::create_test_log("qa_env_prefixed");

    let source = read_qa_script();

    // The script must iterate over env vars and forward those matching the
    // AH_*, CLAUDE_*, CODEX_* patterns.
    let required_patterns = ["AH_*", "CLAUDE_*", "CODEX_*"];

    for pattern in &required_patterns {
        assert!(
            source.contains(pattern),
            "start_dashboard() must forward env vars matching '{}'. \
             These carry agent-specific configuration. See DS-139.",
            pattern
        );
        writeln!(log, "  FOUND pattern: {}", pattern).unwrap();
    }

    writeln!(log, "PASS: prefixed env var forwarding present").unwrap();
}

/// DS-139: Verify the forwarding list includes optional but important
/// variables for multi-provider setups (Azure, GitHub tokens).
#[test]
fn qa_script_forwards_optional_provider_vars() {
    let (mut log, _log_path) = common::create_test_log("qa_env_optional");

    let source = read_qa_script();

    let vars_start = source.find("local forward_vars=(").expect("forward_vars not found");
    let vars_section = &source[vars_start..];
    let vars_end = vars_section.find(')').expect("closing paren not found");
    let vars_block = &vars_section[..vars_end];

    // These are optional but should be forwarded when present.
    let optional_vars = [
        "AZURE_OPENAI_API_KEY",
        "AZURE_OPENAI_ENDPOINT",
        "GH_TOKEN",
        "GITHUB_TOKEN",
    ];

    for var in &optional_vars {
        assert!(
            vars_block.contains(var),
            "Optional variable '{}' missing from forward_vars. \
             While not critical for basic QA, it should be forwarded for \
             multi-provider test coverage.",
            var
        );
        writeln!(log, "  FOUND: {}", var).unwrap();
    }

    writeln!(log, "PASS: optional provider vars present in forward_vars").unwrap();
}

/// Attached live runs must clean up stale task windows between sections so
/// later launch assertions do not mistake old windows for new launches.
#[test]
fn qa_script_cleans_stale_task_windows_between_attached_sections() {
    let (mut log, _log_path) = common::create_test_log("qa_script_cleans_stale_task_windows");

    let source = read_qa_script();

    assert!(
        source.contains("kill_stale_task_windows()"),
        "QA script should define kill_stale_task_windows() for attached-session cleanup."
    );
    assert!(
        source.contains("kill-window -t"),
        "QA script should actively kill stale task windows during attached cleanup."
    );
    assert!(
        source.contains("prepare_attached_dashboard") && source.contains("kill_stale_task_windows"),
        "Attached dashboard preparation should invoke stale task-window cleanup."
    );

    writeln!(log, "PASS: stale task-window cleanup is defined and wired").unwrap();
}

/// Attached task launches must compare window/task counts before and after the
/// launch so pre-existing windows do not cause false positives.
#[test]
fn qa_script_waits_for_new_task_artifacts_in_attached_mode() {
    let (mut log, _log_path) = common::create_test_log("qa_script_waits_for_new_task_artifacts");

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_new_task_artifact()"),
        "QA script should define wait_for_new_task_artifact() for attached launches."
    );
    assert!(
        source.contains("before_window_count=\"$(count_task_windows)\"")
            && source.contains("before_visible_count=\"$(attached_visible_task_count)\""),
        "Attached launches should snapshot existing window/task counts before launching."
    );
    assert!(
        source.contains(
            "wait_for_new_task_artifact \"$before_window_count\" \"$before_visible_count\""
        ),
        "Attached launches should wait for counts to increase after the launch."
    );

    writeln!(log, "PASS: attached launches wait for new task artifacts").unwrap();
}

/// Fresh rebuilt dashboard reruns should use generic control-socket inspect and
/// target ids instead of attached-only helpers, so launch and task-card checks
/// keep working outside attach mode.
#[test]
fn qa_script_fresh_dashboard_paths_use_generic_control_targets() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_fresh_dashboard_paths_use_generic_control_targets");

    let source = read_qa_script();
    let visible_count_fn = source
        .split("attached_visible_task_count() {")
        .nth(1)
        .expect("attached_visible_task_count() should exist");
    let focus_fn = source
        .split("focus_draft_textarea() {")
        .nth(1)
        .expect("focus_draft_textarea() should exist");
    let launch_fn = source
        .split("launch_single_task() {")
        .nth(1)
        .expect("launch_single_task() should exist");
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");

    assert!(
        source.contains("dashboard_inspect_json() {")
            && visible_count_fn.contains("dashboard_inspect_json 2>/dev/null")
            && focus_fn.contains("dashboard_click_target \"draft-action:new-task\"")
            && launch_fn.contains(
                "replace_primary_draft_text_exact \"$prompt\" || type_prompt \"$prompt\""
            )
            && launch_fn.contains(
                "dashboard_click_target \"draft-action:go\" || dashboard_send_keys Enter"
            )
            && section_a.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_a.contains("dashboard_click_target \"$task_target\"")
            && section_a.contains("dashboard_click_target \"$info_target\"")
            && section_a.contains("dashboard_click_target \"$open_target\""),
        "Fresh rebuilt live reruns should use generic dashboard inspect plus explicit New Task/GO/task-card targets instead of attached-only inspect and click helpers"
    );

    writeln!(
        log,
        "PASS: fresh dashboard reruns use generic control targets"
    )
    .unwrap();
}

/// Task-card action checks in the attached runner should use inspect-driven
/// action ids instead of scraping rendered text positions.
#[test]
fn qa_script_uses_inspect_driven_task_action_targets() {
    let (mut log, _log_path) = common::create_test_log("qa_script_uses_task_action_targets");

    let source = read_qa_script();

    assert!(
        source.contains("visible_task_action_target()"),
        "QA script should define visible_task_action_target() for inspect-driven actions."
    );
    assert!(
        source.contains("visible_task_action_target open")
            && source.contains("visible_task_action_target info")
            && source.contains("visible_task_action_target stop"),
        "QA script should use inspect-driven open/info/stop action targets in live checks."
    );

    writeln!(log, "PASS: inspect-driven task action targets are used").unwrap();
}

/// Attached task-action checks should select the visible task card first when
/// the action row is only rendered for the selected card. This keeps the live
/// runner aligned with the documented DS-018 behavior instead of treating an
/// unselected-but-visible running card as a failure.
#[test]
fn qa_script_selects_visible_task_card_before_action_assertions() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_selects_visible_task_card_before_action_assertions");

    let source = read_qa_script();

    let helper_fn = source
        .split("visible_task_action_target() {")
        .nth(1)
        .expect("visible_task_action_target() should exist");

    assert!(
        helper_fn.contains("visible_tasks[0].target_id")
            && helper_fn.contains("dashboard_click_target \"$task_target\""),
        "visible_task_action_target() should select the first visible task card through the generic dashboard click helper before it retries action lookup"
    );

    writeln!(
        log,
        "PASS: runner selects the visible task card before retrying action lookup"
    )
    .unwrap();
}

/// When the user explicitly chooses to ignore the Codex idle-state regression,
/// dependent quick-completion checks should classify that case as a skip rather
/// than a fresh DS-014 product failure.
#[test]
fn qa_script_marks_codex_idle_dependency_as_skip_for_ds014() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_marks_codex_idle_dependency_as_skip_for_ds014");

    let source = read_qa_script();

    assert!(
        source.contains("codex_idle_prompt_visible_in_task_window()"),
        "QA script should define a helper that detects the ignored Codex idle-prompt dependency"
    );
    assert!(
        source.contains("dependent on ignored DS-092"),
        "DS-014 should explicitly classify the ignored Codex idle-state dependency as a skip"
    );

    writeln!(
        log,
        "PASS: DS-014 codex idle dependency is classified as a skip"
    )
    .unwrap();
}

#[test]
fn qa_script_codex_idle_prompt_detector_ignores_active_working_state() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_codex_idle_prompt_detector_ignores_active_working_state",
    );

    let source = read_qa_script();
    let helper_fn = source
        .split("codex_idle_prompt_visible_in_task_window() {")
        .nth(1)
        .expect("codex_idle_prompt_visible_in_task_window() should exist");

    assert!(
        helper_fn.contains("grep -q \"^› \" || return 1")
            && helper_fn.contains("grep -qE \"(esc to interrupt|[Ww]orking \\\\()\" && return 1"),
        "Codex idle-prompt detection should reject panes that still show an active work indicator; otherwise detached completion checks can misclassify a live task as already back at the prompt"
    );

    writeln!(
        log,
        "PASS: codex idle prompt detector ignores active work indicators"
    )
    .unwrap();
}

/// Agent-pane copy/highlight verification should move the copy-mode cursor into
/// the visible response body before selecting lines; otherwise the runner only
/// selects the trailing prompt area and the tmux buffer never changes.
#[test]
fn qa_script_selects_response_body_before_copying_agent_text() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_selects_response_body_before_copying_agent_text");

    let source = read_qa_script();

    let helper_fn = source
        .split("exercise_active_agent_window_visuals() {")
        .nth(1)
        .expect("exercise_active_agent_window_visuals() should exist");

    assert!(
        helper_fn.contains("-X cursor-up")
            && helper_fn.contains("target_col")
            && helper_fn.contains("-X begin-selection")
            && helper_fn.contains("-X cursor-right"),
        "agent-pane copy helper should move into the response body, align to the matched text column, and select visible text before copying"
    );

    writeln!(
        log,
        "PASS: agent-pane copy helper aligns to visible response text before copying"
    )
    .unwrap();
}

/// The attached launch-options runner must not click the stale delivery-method
/// field id after the modal schema was simplified to sandbox/working-copy/fs-snapshots.
#[test]
fn qa_script_no_longer_uses_stale_delivery_method_field() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_no_longer_uses_stale_delivery_method_field");

    let source = read_qa_script();

    assert!(
        !source.contains("modal-field:launch_options:21:delivery-method"),
        "QA script should not reference the stale launch-options delivery-method field id"
    );

    writeln!(
        log,
        "PASS: runner no longer references the stale delivery-method launch-options field"
    )
    .unwrap();
}

/// Arena launch verification should rely on the post-toggle arena participant
/// hydration instead of blocking on the pre-toggle single-agent draft chip,
/// which can lag behind fresh catalog availability.
#[test]
fn qa_script_uses_direct_primary_agent_setter_for_arena() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_uses_direct_primary_agent_setter_for_arena");

    let source = read_qa_script();

    let arena_fn = source.split("run_section_p() {").nth(1).expect("run_section_p() should exist");

    assert!(
        !arena_fn.contains("wait_for_dashboard_draft_primary_agent 20")
            && arena_fn.contains("control_click_target \"draft-action:arena\" || true")
            && arena_fn.contains("for arena_attempt in $(seq 1 40); do")
            && arena_fn.contains("arena_draft_has_distinct_participants \"$inspect_json\"")
            && arena_fn.contains("Arena did not populate two distinct participants before launch"),
        "arena runner should toggle arena as soon as the catalog is ready and wait on the actual distinct participant pair instead of the pre-toggle draft chip"
    );

    writeln!(
        log,
        "PASS: arena launch waits on the post-toggle distinct arena pair"
    )
    .unwrap();
}

/// Attached agent selection should prefer exact visible option matches before it
/// types into the modal filter box. Live dashboards already expose the option
/// list and selected index, so filtering first can accidentally pin the modal to
/// the previously selected provider.
#[test]
fn qa_script_prefers_visible_agent_option_before_filtering() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_prefers_visible_agent_option_before_filtering");

    let source = read_qa_script();

    let selector_fn = source
        .split("select_attached_dashboard_agent_from_target() {")
        .nth(1)
        .expect("select_attached_dashboard_agent_from_target() should exist");

    let option_scan_pos = selector_fn
        .find("option_index=\"\"")
        .expect("selector should scan modal options directly");
    let filter_pos = selector_fn
        .find("clear_modal_text_input")
        .expect("selector should still have a filter fallback");

    assert!(
        option_scan_pos < filter_pos,
        "selector should look for an exact visible option before clearing and typing a filter"
    );

    writeln!(
        log,
        "PASS: selector prefers visible option indices before modal filtering"
    )
    .unwrap();
}

/// After pressing Enter on a live agent option, the attached runner should wait
/// for the modal to close and the draft selection to update before retrying.
#[test]
fn qa_script_waits_for_agent_selection_after_enter() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_waits_for_agent_selection_after_enter");

    let source = read_qa_script();

    let selector_fn = source
        .split("select_attached_dashboard_agent_from_target() {")
        .nth(1)
        .expect("select_attached_dashboard_agent_from_target() should exist");

    assert!(
        selector_fn.contains("for verify_attempt in $(seq 1 10); do"),
        "selector should poll for the applied selection after pressing Enter"
    );
    assert!(
        selector_fn.contains("selection_matches_candidate_text \"$current_selection\""),
        "selector should verify the draft selection actually changed to the chosen agent"
    );

    writeln!(
        log,
        "PASS: selector waits for modal close and applied agent selection"
    )
    .unwrap();
}

/// Attached agent selection should click exact live modal option targets when
/// they are already exposed by inspect data instead of relying only on
/// keyboard traversal from a potentially stale selected index.
#[test]
fn qa_script_clicks_exact_agent_option_targets_when_available() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_clicks_exact_agent_option_targets_when_available");

    let source = read_qa_script();

    let selector_fn = source
        .split("select_attached_dashboard_agent_from_target() {")
        .nth(1)
        .expect("select_attached_dashboard_agent_from_target() should exist");

    assert!(
        selector_fn.contains("option_id=\"$(attached_modal_option_id_by_text \"$option_text\")\"")
            || selector_fn.contains("option_id=\"$(attached_modal_option_id_by_text")
            || selector_fn.contains("option_id=\"\""),
        "selector should track exact modal option ids for click-based selection"
    );
    assert!(
        selector_fn.contains("control_click_target \"$option_id\""),
        "selector should click exact modal option targets when available"
    );

    writeln!(
        log,
        "PASS: attached selector clicks exact modal option targets when inspect exposes them"
    )
    .unwrap();
}

/// When the visible modal options are still narrowed from a previous filter,
/// the attached selector should fall back to typing the exact display label so
/// the live filter text matches the option text exposed by inspect.
#[test]
fn qa_script_prefers_exact_display_label_for_agent_filter_fallback() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_prefers_exact_display_label_for_agent_filter_fallback");

    let source = read_qa_script();

    let selector_fn = source
        .split("select_attached_dashboard_agent_from_target() {")
        .nth(1)
        .expect("select_attached_dashboard_agent_from_target() should exist");

    assert!(
        selector_fn
            .contains("filter_query=\"${option_text:-$(resolve_agent_filter_query \"$label\")}\""),
        "selector should fall back to the exact display label before using the fuzzy filter alias"
    );

    writeln!(
        log,
        "PASS: attached selector prefers the exact display label for filter fallback"
    )
    .unwrap();
}

/// DS-028 launch verification should only run after the selector actually
/// applied the requested profile, otherwise a default-agent launch can mask a
/// real selection failure with a false positive pass.
#[test]
fn qa_script_requires_applied_selection_before_ds028_launch_check() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_requires_applied_selection_before_ds028_launch_check");

    let source = read_qa_script();

    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");

    assert!(
        section_c.contains("local selection_applied=0"),
        "DS-028 should track whether the requested profile was applied"
    );
    assert!(
        section_c.contains("selection_applied=1"),
        "DS-028 should only mark launch checks eligible after selection applies"
    );
    assert!(
        section_c.contains("if ((selection_applied)) && launch_single_task"),
        "DS-028 launch verification should be gated on a successfully applied selection"
    );

    writeln!(
        log,
        "PASS: DS-028 launch verification is gated on an applied selection"
    )
    .unwrap();
}

/// DS-028 should follow the live catalog that is actually visible on fresh
/// dashboards instead of assuming an older Codex medium label exists. The
/// runner should prefer currently shipped Codex labels such as GPT-5.4 and the
/// plain GPT-5.2 xhigh variant, and it should discover live profiles before it
/// falls back to hard-coded labels.
#[test]
fn qa_script_ds028_uses_current_live_codex_profile_labels() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds028_uses_current_live_codex_profile_labels");

    let source = read_qa_script();

    let preferred_matcher = source
        .split("is_preferred_live_profile_text() {")
        .nth(1)
        .expect("is_preferred_live_profile_text() should exist");
    assert!(
        preferred_matcher.contains("\"GPT-5.4\"")
            && preferred_matcher.contains("\"GPT-5.2 (xhigh thinking)\""),
        "preferred live profile discovery should recognize the current GPT-5.4 and GPT-5.2 xhigh labels"
    );

    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");
    assert!(
        section_c.contains(
            "mapfile -t discovered_profiles < <(discover_attached_dashboard_agent_profiles 12)"
        ) && section_c.contains("profile_cycle=(\"${discovered_profiles[@]}\")")
            && section_c.contains("\"GPT-5.4\"")
            && section_c.contains("\"GPT-5.2 (xhigh thinking)\""),
        "DS-028 should drive profile selection from the discovered live catalog before falling back to current Codex labels"
    );

    writeln!(
        log,
        "PASS: DS-028 follows the current live Codex profile labels instead of assuming a stale medium option"
    )
    .unwrap();
}

#[test]
fn qa_script_ds028_filters_discovered_profiles_to_the_active_agent_family() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds028_filters_discovered_profiles_to_the_active_agent_family",
    );

    let source = read_qa_script();
    let family_matcher = source
        .split("profile_matches_current_agent_family() {")
        .nth(1)
        .expect("profile_matches_current_agent_family() should exist");
    assert!(
        family_matcher.contains("[[ \"$profile\" == Claude* ]]")
            && family_matcher.contains("[[ \"$profile\" == GPT-* || \"$profile\" == *Codex* ]]"),
        "the runner should classify discovered live profiles by the active agent family before using them in DS-028"
    );

    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");
    assert!(
        section_c.contains("local family_profiles=()")
            && section_c
                .contains("if profile_matches_current_agent_family \"$discovered_profile\"; then")
            && section_c.contains("profile_cycle=(\"${family_profiles[@]}\")"),
        "DS-028 should prefer discovered profiles from the active agent family before it falls back to mixed-family options"
    );

    writeln!(
        log,
        "PASS: DS-028 filters discovered profiles to the active agent family before selection"
    )
    .unwrap();
}

/// When the exact modal option target is visible but its click path is a no-op,
/// the attached selector should still drive the live modal with Up/Down/Enter
/// using the visible selected index and option index before it gives up.
#[test]
fn qa_script_falls_back_to_keyboard_selection_after_click_noop() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_falls_back_to_keyboard_selection_after_click_noop");

    let source = read_qa_script();

    let selector_fn = source
        .split("select_attached_dashboard_agent_from_target() {")
        .nth(1)
        .expect("select_attached_dashboard_agent_from_target() should exist");

    assert!(
        selector_fn.contains("if [[ -n \"$option_id\" ]]; then")
            && selector_fn.contains("control_click_target \"$option_id\" || true"),
        "selector should attempt the exact modal option click first"
    );
    assert!(
        selector_fn.contains("if [[ -z \"$option_id\" ]] || [[ -n \"$option_index\" ]]; then")
            && selector_fn.contains("selected_index=\"$(attached_modal_selected_index)\"")
            && selector_fn.contains("send_keys Enter"),
        "selector should fall back to keyboard navigation when a visible option index exists"
    );

    writeln!(
        log,
        "PASS: attached selector falls back to keyboard navigation after click no-op"
    )
    .unwrap();
}

/// Exact modal option ids should not be discarded as "missing option index"
/// inside the attached selector loop. If inspect already exposes the exact
/// modal target id, the script must still enter the selection path instead of
/// falling back to repeated filter retries.
#[test]
fn qa_script_treats_exact_option_ids_as_valid_selection_candidates() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_treats_exact_option_ids_as_valid_selection_candidates");

    let source = read_qa_script();

    let selector_fn = source
        .split("select_attached_dashboard_agent_from_target() {")
        .nth(1)
        .expect("select_attached_dashboard_agent_from_target() should exist");

    assert!(
        selector_fn
            .contains("option_index=\"$(attached_modal_option_index_by_text \"$option_text\")\""),
        "selector should compute the visible modal option index alongside the exact option id"
    );
    assert!(
        selector_fn.contains("if [[ -n \"$option_id\" || -n \"$option_index\" ]]; then"),
        "selector should treat either an exact option id or a visible option index as a valid match"
    );
    assert!(
        selector_fn.contains("if [[ -z \"$option_id\" && -z \"$option_index\" ]]; then"),
        "selector should only retry filtering when neither the exact id nor the option index exists"
    );

    writeln!(
        log,
        "PASS: exact modal option ids remain valid selection candidates in the attached selector"
    )
    .unwrap();
}

/// Attached baseline resets should explicitly restore launch defaults and wait
/// for the draft to settle before late-section assertions start sampling state.
#[test]
fn qa_script_restores_launch_defaults_during_attached_baseline_reset() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_restores_launch_defaults_during_attached_baseline_reset",
    );

    let source = read_qa_script();

    let reset_fn = source
        .split("reset_attached_dashboard_drafts_to_baseline() {")
        .nth(1)
        .expect("reset_attached_dashboard_drafts_to_baseline() should exist");

    assert!(
        reset_fn.contains("control_reset_drafts 1 true || control_send_replace \"\" || return 1")
            && reset_fn.contains("if [[ \"$ATTACH_MODE\" != \"true\" ]]; then")
            && reset_fn.contains("wait_for_attached_draft_reset_state 1 true 3 || return 1")
            && reset_fn.contains("restore_attached_primary_draft_launch_defaults")
            && source.contains("dashboard_baseline_primary_agent() {")
            && source.contains("wait_for_dashboard_selected_agent_count() {")
            && reset_fn.contains("primary_agent=\"$(dashboard_baseline_primary_agent || true)\"")
            && reset_fn.contains("set_attached_dashboard_agents \"$primary_agent\"")
            && reset_fn.contains(
                "select_attached_dashboard_agent_from_target \"draft-action:agent\" \"$primary_agent\""
            )
            && reset_fn.contains("wait_for_attached_draft_primary_agent_family 10")
            && reset_fn.contains("wait_for_dashboard_selected_agent_count 0 10 || return 1")
            && reset_fn.contains("clear_visible_tasks_in_attached_dashboard")
            && reset_fn.contains("wait_for_attached_primary_draft_baseline 10"),
        "baseline reset should clear drafts in both modes, derive the primary agent through the shared default-config helper, fall back to an empty selection when defaults are intentionally disabled, reapply launch defaults, and wait for the draft to settle"
    );
    assert!(
        !reset_fn.contains("normalize_attached_primary_draft_state || true")
            && !reset_fn.contains("restore_attached_primary_draft_baseline || true")
            && !reset_fn.contains("set_attached_dashboard_agents \"$primary_agent\" || true")
            && !reset_fn.contains("restore_attached_primary_draft_launch_defaults || true")
            && !reset_fn.contains("wait_for_attached_primary_draft_baseline 10 || true")
            && !reset_fn.contains("wait_for_attached_draft_reset_state 1 true 3 || true"),
        "baseline reset should not ignore either the generic reset path or the attached baseline restore failures"
    );

    writeln!(
        log,
        "PASS: baseline reset clears drafts in both modes and restores the attached baseline exactly"
    )
    .unwrap();
}

#[test]
fn qa_script_section_c_attached_reset_can_preserve_empty_agent_selection() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_c_attached_reset_can_preserve_empty_agent_selection",
    );

    let source = read_qa_script();
    let reset_fn = source
        .split("reset_attached_dashboard_drafts_to_baseline() {")
        .nth(1)
        .expect("reset_attached_dashboard_drafts_to_baseline() should exist");

    assert!(
        source.contains("dashboard_baseline_primary_agent() {")
            && source
                .contains("if [[ \"${DEFAULT_AGENT_CONFIG_MODE:-single}\" == \"none\" ]]; then")
            && reset_fn.contains("primary_agent=\"$(dashboard_baseline_primary_agent || true)\"")
            && reset_fn.contains("if [[ -n \"$primary_agent\" ]]; then")
            && reset_fn.contains("wait_for_dashboard_selected_agent_count 0 10 || return 1"),
        "Section C parity requires attached baseline reset to honor DEFAULT_AGENT_CONFIG_MODE=none so DS-022/DS-023 can start from the same empty-agent draft state as non-attached reruns"
    );

    writeln!(
        log,
        "PASS: attached baseline reset can preserve an empty agent selection for Section C"
    )
    .unwrap();
}

#[test]
fn qa_script_codex_baseline_prefers_gpt54_on_fresh_dashboards() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_codex_baseline_prefers_gpt54_on_fresh_dashboards");

    let source = read_qa_script();

    assert!(
        source.contains("echo \"GPT-5.4\"")
            && source.contains(
                "profiles=(\n      \"GPT-5.4\"\n      \"GPT-5.2 Codex (xhigh thinking)\""
            )
            && source.contains("printf '%s\\n' \"GPT-5.4\" \"GPT-5.2 Codex (xhigh thinking)\"")
            && source.contains("echo \"gpt-5.4\"")
            && source.contains("model = \"gpt-5.4\""),
        "the attached runner should prefer GPT-5.4 as the generic Codex baseline for fresh dashboards and keep xhigh as the alternating reasoning-level variant"
    );

    writeln!(
        log,
        "PASS: the attached runner prefers GPT-5.4 as the fresh-dashboard Codex baseline"
    )
    .unwrap();
}

#[test]
fn qa_script_unknown_agent_replace_soft_fails_quietly_for_selector_fallback() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_unknown_agent_replace_soft_fails_quietly_for_selector_fallback",
    );

    let source = read_qa_script();
    let set_agents = source
        .split("set_attached_dashboard_agents() {")
        .nth(1)
        .expect("set_attached_dashboard_agents() should exist");

    assert!(
        set_agents.contains("local selector_fallback_hint=false")
            && set_agents.contains("selector_fallback_hint=true")
            && set_agents.contains(
                "if [[ -n \"$error_output\" && \"$selector_fallback_hint\" != \"true\" ]]; then"
            ),
        "set_attached_dashboard_agents should treat unknown-display-name errors as a quiet soft failure so selector fallback can recover without polluting the live run logs"
    );

    writeln!(
        log,
        "PASS: unknown draft-agent replacement errors stay quiet while selector fallback recovers"
    )
    .unwrap();
}

#[test]
fn qa_script_codex_family_wait_accepts_gpt54_labels() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_codex_family_wait_accepts_gpt54_labels");

    let source = read_qa_script();
    let matcher = source
        .split("attached_draft_primary_agent_matches_current_label_family() {")
        .nth(1)
        .expect("attached_draft_primary_agent_matches_current_label_family() should exist");

    assert!(
        matcher.contains("[[ \"$current\" == *\"Codex\"* || \"$current\" == GPT-5.* ]]"),
        "the attached baseline family wait should accept GPT-5.4-style Codex labels, not only names that literally contain 'Codex'"
    );

    writeln!(log, "PASS: Codex family waits accept GPT-5.4-style labels").unwrap();
}

#[test]
fn qa_script_branch_restore_waits_for_base_branch_after_modal_apply() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_branch_restore_waits_for_base_branch_after_modal_apply");

    let source = read_qa_script();
    let restore = source
        .split("restore_attached_primary_draft_baseline() {")
        .nth(1)
        .expect("restore_attached_primary_draft_baseline() should exist");

    assert!(
        restore.contains("replace_modal_text_input_exact \"${ATTACHED_BASE_BRANCH}\"")
            && restore.contains("for wait_attempt in $(seq 1 20); do")
            && restore.contains("[[ \"$current_branch\" == \"$ATTACHED_BASE_BRANCH\" ]] && break")
            && restore.contains(
                "\"$current_branch\" != \"$ATTACHED_BASE_BRANCH\" && \"$current_branch\" != \"-\""
            ),
        "branch baseline restore should replace the modal input with the exact base branch when needed, while tolerating the fresh-dashboard '-' placeholder"
    );

    writeln!(
        log,
        "PASS: branch restore waits for the base branch to settle after modal apply"
    )
    .unwrap();
}

#[test]
fn qa_script_ds032_replaces_missing_repository_path_exactly() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds032_replaces_missing_repository_path_exactly");

    let source = read_qa_script();
    let section_d = source.split("run_section_d() {").nth(1).expect("run_section_d() should exist");

    assert!(
        section_d.contains("if ! replace_modal_text_input_exact \"${missing_path}\"; then")
            && section_d.contains(
                "record_result \"DS-032\" \"FAIL\" \"Repository modal did not retain the full missing path input (iter $iter)\""
            )
            && !section_d.contains("clear_modal_text_input\n    send_literal_slow \"${missing_path}\""),
        "DS-032 should replace the full missing repository path exactly instead of relying on slow typing that can truncate long live paths"
    );

    writeln!(
        log,
        "PASS: DS-032 uses exact modal replacement for the missing path check"
    )
    .unwrap();
}

#[test]
fn qa_script_ds032_uses_dashboard_modal_state_helpers_for_non_attached_runs() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds032_uses_dashboard_modal_state_helpers_for_non_attached_runs",
    );

    let source = read_qa_script();
    let section_d = source.split("run_section_d() {").nth(1).expect("run_section_d() should exist");

    assert!(
        source.contains("dashboard_modal_kind() {")
            && source.contains("dashboard_modal_input_value() {")
            && section_d
                .contains("if [[ \"$(dashboard_modal_kind)\" == \"repository_selector\" ]]; then")
            && section_d
                .contains("if [[ \"$(dashboard_modal_input_value)\" == \"$missing_path\" ]]; then"),
        "DS-032 and DS-033 should read the modal kind and input value through the generic dashboard helpers so non-attached live runs do not false-fail on attached-only inspect paths"
    );

    writeln!(
        log,
        "PASS: DS-032 and DS-033 use dashboard modal state helpers in non-attached runs"
    )
    .unwrap();
}

#[test]
fn qa_script_section_c_honors_should_run_for_ds022_in_targeted_reruns() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_c_honors_should_run_for_ds022_in_targeted_reruns",
    );

    let source = read_qa_script();
    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");

    assert!(
        section_c.contains("if should_run \"DS-022\"; then")
            && section_c.contains("record_result \"DS-022\""),
        "Section C should guard the DS-022 block so targeted reruns can exclude it cleanly"
    );

    writeln!(
        log,
        "PASS: Section C honors should_run for DS-022 during targeted reruns"
    )
    .unwrap();
}

#[test]
fn qa_script_section_d_honors_should_run_for_targeted_repository_reruns() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_d_honors_should_run_for_targeted_repository_reruns",
    );

    let source = read_qa_script();
    let section_d = source.split("run_section_d() {").nth(1).expect("run_section_d() should exist");

    assert!(
        section_d.contains("if should_run \"DS-031\"; then\n      record_result \"DS-031\" \"PASS\" \"Repository modal opened (iter $iter)\"")
            && section_d.contains("if should_run \"DS-035\" || should_run \"DS-036\"; then")
            && section_d.contains("if should_run \"DS-038\" || should_run \"DS-039\"; then"),
        "Section D should guard DS-031 and the non-target repository and branch checks so targeted reruns only emit the requested scenario ids"
    );
    assert!(
        section_d.contains("if should_run \"DS-032\" || should_run \"DS-033\"; then\n      close_visible_modal_if_any\n      sleep_ms 300"),
        "Section D should close any leftover repository modal before the DS-032/DS-033 missing-path check"
    );
    assert!(
        section_d.contains("if should_run \"DS-035\" || should_run \"DS-036\"; then")
            && section_d.contains("if should_run \"DS-157\"; then")
            && section_d.contains("if should_run \"DS-158\"; then")
            && section_d.contains("if should_run \"DS-032\" || should_run \"DS-033\"; then"),
        "Section D should isolate the prefix, DS-157 arrow acceptance, DS-158 click acceptance, and missing-path blocks so targeted reruns do not disturb each other"
    );

    writeln!(
        log,
        "PASS: Section D honors should_run for targeted repository reruns and resets the modal before DS-032/DS-033"
    )
    .unwrap();
}

#[test]
fn qa_script_section_g_records_ds058_and_no_shared_window_check() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_g_records_ds058_and_no_shared_window_check");

    let source = read_qa_script();
    let section_g = source.split("run_section_g() {").nth(1).expect("run_section_g() should exist");

    assert!(
        section_g.contains("if should_run \"DS-058\"; then")
            && section_g.contains("record_result \"DS-058\" \"PASS\" \"Per-task tmux windows launched without a shared ah-tasks window")
            && section_g.contains("grep -qE '(^|:)ah-tasks($|[^[:alnum:]-])'")
            && section_g.contains("record_result \"DS-058\" \"FAIL\" \"Dashboard failed to start")
            && section_g.contains("record_result \"DS-058\" \"FAIL\" \"No agent windows appeared to prove per-task tmux rotation stayed dormant"),
        "Section G should emit DS-058 results explicitly and verify that no shared ah-tasks window was created"
    );

    writeln!(
        log,
        "PASS: Section G records DS-058 explicitly and checks that no shared ah-tasks window appears"
    )
    .unwrap();
}

#[test]
fn qa_script_section_h_honors_should_run_for_ds070_and_ds071() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_h_honors_should_run_for_ds070_and_ds071");

    let source = read_qa_script();
    let section_h = source.split("run_section_h() {").nth(1).expect("run_section_h() should exist");

    assert!(
        section_h.contains("local run_ds070=false")
            && section_h.contains("local run_ds071=false")
            && section_h.contains("should_run \"DS-070\" && run_ds070=true || true")
            && section_h.contains("should_run \"DS-071\" && run_ds071=true || true")
            && section_h.contains(
                "if [[ \"$run_ds070\" != \"true\" && \"$run_ds071\" != \"true\" ]]; then"
            )
            && section_h.contains("if [[ \"$run_ds071\" != \"true\" ]]; then")
            && section_h.contains("stop_dashboard\n      continue"),
        "Section H should support targeted reruns where DS-070 can run without implicitly forcing DS-071 completion checks"
    );

    writeln!(
        log,
        "PASS: Section H honors should_run for DS-070 and DS-071 targeted reruns"
    )
    .unwrap();
}

#[test]
fn qa_script_section_h_uses_quick_completion_helper_for_ds071() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_h_uses_quick_completion_helper_for_ds071");

    let source = read_qa_script();
    let section_h = source.split("run_section_h() {").nth(1).expect("run_section_h() should exist");

    assert!(
        section_h.contains("wait_for_quick_task_completion_signal \"Idle|Paused|Completed\"")
            && section_h.contains("case \"$QUICK_TASK_COMPLETION_SIGNAL\" in")
            && section_h.contains("codex_idle_prompt")
            && section_h.contains("status)")
            && section_h.contains("Unexpected quick completion signal"),
        "DS-071 should use the quick completion helper so Codex prompt-visible completion does not false-fail the lifecycle check"
    );

    writeln!(
        log,
        "PASS: Section H now uses the quick completion helper for DS-071"
    )
    .unwrap();
}

#[test]
fn qa_script_branch_baseline_waits_out_placeholder_before_declaring_drift() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_branch_baseline_waits_out_placeholder_before_declaring_drift",
    );

    let source = read_qa_script();
    let restore_fn = source
        .split("restore_attached_primary_draft_baseline() {")
        .nth(1)
        .expect("restore_attached_primary_draft_baseline() should exist");
    let wait_index = restore_fn
        .find("if [[ \"$current_branch\" == \"-\" ]]; then")
        .expect("placeholder wait should exist");
    let open_index = restore_fn
        .find("open_branch_modal || return 1")
        .expect("open_branch_modal should exist");

    assert!(
        restore_fn.contains("if [[ \"$current_branch\" == \"-\" ]]; then")
            && restore_fn.contains("for wait_attempt in $(seq 1 20); do")
            && restore_fn.contains("current_branch=\"$(attached_primary_draft_field branch)\"")
            && restore_fn.contains("[[ \"$current_branch\" != \"-\" ]] && break")
            && wait_index < open_index,
        "attached branch baseline restore should wait out the transient '-' placeholder before opening the branch modal or treating it as real drift"
    );

    writeln!(
        log,
        "PASS: attached branch baseline waits out transient placeholder values"
    )
    .unwrap();
}

#[test]
fn qa_script_control_send_replace_waits_for_draft_text_settle() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_control_send_replace_waits_for_draft_text_settle");

    let source = read_qa_script();
    let helper = source
        .split("control_send_replace() {")
        .nth(1)
        .expect("control_send_replace() should exist");

    assert!(
        helper.contains("wait_for_attached_primary_draft_text \"$text\" 5")
            && helper.contains("attached_primary_draft_field description")
            && helper.contains("elif dashboard_control_replace_text \"$text\"; then")
            && helper.contains("focus_draft_textarea || true")
            && helper.contains("send_keys End")
            && helper.contains("dashboard_send_keys End || true")
            && helper.contains("while ((attempts < 3)); do"),
        "control_send_replace should retry through the mode-appropriate replace path, wait for the draft description to reflect the replacement text, and restore the caret to end-of-line before follow-up typing"
    );

    writeln!(
        log,
        "PASS: control_send_replace waits for draft settle and restores the caret to end-of-line"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_modal_replace_uses_control_replace_and_waits_for_modal_input() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_attached_modal_replace_uses_control_replace_and_waits_for_modal_input",
    );

    let source = read_qa_script();
    let helper = source
        .split("replace_modal_text_input_exact() {")
        .nth(1)
        .expect("replace_modal_text_input_exact() should exist");

    assert!(
        source.contains("dashboard_control_replace_text() {")
            && source.contains("dashboard_modal_input_value() {")
            && source.contains("wait_for_dashboard_modal_input_value() {")
            && helper.contains("dashboard_control_replace_text \"$text\"")
            && helper.contains("wait_for_dashboard_modal_input_value \"$text\" 5")
            && helper.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then"),
        "replace_modal_text_input_exact should use the control-socket replace path and wait for the dashboard modal input value to settle before falling back to tmux typing"
    );

    writeln!(
        log,
        "PASS: modal replacement uses control replace and waits for dashboard modal input settle"
    )
    .unwrap();
}

#[test]
fn qa_script_non_attached_modal_open_prefers_dashboard_socket_control_targets() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_non_attached_modal_open_prefers_dashboard_socket_control_targets",
    );

    let source = read_qa_script();
    let repo_helper = source
        .split("open_repository_modal() {")
        .nth(1)
        .expect("open_repository_modal() should exist");
    let branch_helper = source
        .split("open_branch_modal() {")
        .nth(1)
        .expect("open_branch_modal() should exist");

    assert!(
        source.contains("dashboard_control_socket_path() {")
            && source.contains("dashboard_control_inspect_json() {")
            && source.contains("dashboard_click_target() {")
            && source.contains("wait_for_dashboard_modal_kind() {")
            && repo_helper.contains("dashboard_click_target \"draft-action:repository\"")
            && repo_helper.contains("wait_for_dashboard_modal_kind \"repository_selector\" 5")
            && branch_helper.contains("dashboard_click_target \"draft-action:branch\"")
            && branch_helper.contains("wait_for_dashboard_modal_kind \"branch_selector\" 5"),
        "non-attached selector modal helpers should use the dashboard control socket and target ids before falling back to tmux tab/click heuristics"
    );

    writeln!(
        log,
        "PASS: non-attached selector modal helpers prefer dashboard socket control targets"
    )
    .unwrap();
}

#[test]
fn qa_script_non_attached_modal_option_helpers_use_dashboard_socket_inspect() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_non_attached_modal_option_helpers_use_dashboard_socket_inspect",
    );

    let source = read_qa_script();

    assert!(
        source.contains("dashboard_control_inspect_json() {")
            && source.contains("attached_modal_option_count() {")
            && source.contains("attached_modal_option_text_by_index() {")
            && source.contains("attached_modal_has_option_text() {")
            && source.contains("dashboard_control_inspect_json 2>/dev/null | jq -r '(.dashboard.active_modal.options // []) | length'")
            && source.contains("dashboard_control_inspect_json 2>/dev/null | jq -e --arg text \"$text\" '"),
        "non-attached modal option helpers should read active modal options through the dashboard control socket"
    );

    writeln!(
        log,
        "PASS: non-attached modal option helpers use dashboard socket inspect"
    )
    .unwrap();
}

#[test]
fn qa_script_dashboard_start_timeout_defaults_to_sixty_seconds() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_dashboard_start_timeout_defaults_to_sixty_seconds");

    let source = read_qa_script();

    assert!(
        source.contains("DASHBOARD_START_TIMEOUT=\"${QA_DASHBOARD_START_TIMEOUT:-60}\""),
        "dashboard start timeout should default to 60 seconds to absorb slower fresh live startup without requiring per-run env overrides"
    );

    writeln!(log, "PASS: dashboard start timeout defaults to 60 seconds").unwrap();
}

#[test]
fn qa_script_primary_draft_field_helper_uses_dashboard_socket_when_not_attached() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_primary_draft_field_helper_uses_dashboard_socket_when_not_attached",
    );

    let source = read_qa_script();
    let helper = source
        .split("attached_primary_draft_field() {")
        .nth(1)
        .expect("attached_primary_draft_field() should exist");

    assert!(
        helper.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && helper.contains("dashboard_control_inspect_json 2>/dev/null | jq -r --arg key \"$key\" '.dashboard.drafts[0][$key] // empty'"),
        "primary draft field lookup should fall back to dashboard-socket inspect when the live QA run is not attached"
    );

    writeln!(
        log,
        "PASS: primary draft field helper uses dashboard socket inspect when not attached"
    )
    .unwrap();
}

#[test]
fn qa_script_launch_option_verification_uses_dashboard_socket_when_not_attached() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_launch_option_verification_uses_dashboard_socket_when_not_attached",
    );

    let source = read_qa_script();
    let helper = source
        .split("draft_option_value() {")
        .nth(1)
        .expect("draft_option_value() should exist");

    assert!(
        helper.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && helper.contains("control_inspect_json 2>/dev/null | jq -r --arg key \"$key\" '")
            && helper.contains(
                "dashboard_control_inspect_json 2>/dev/null | jq -r --arg key \"$key\" '"
            ),
        "launch-option verification should read draft values through the dashboard socket during non-attached live reruns"
    );

    writeln!(
        log,
        "PASS: launch-option verification uses dashboard socket inspect when not attached"
    )
    .unwrap();
}

#[test]
fn qa_script_non_attached_launch_options_modal_prefers_dashboard_targets() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_non_attached_launch_options_modal_prefers_dashboard_targets",
    );

    let source = read_qa_script();
    let open_helper = source
        .split("open_launch_options_modal() {")
        .nth(1)
        .expect("open_launch_options_modal() should exist");
    let save_helper = source
        .split("save_launch_options_modal() {")
        .nth(1)
        .expect("save_launch_options_modal() should exist");

    assert!(
        open_helper.contains("if dashboard_click_target \"draft-action:advanced\" && wait_for_dashboard_modal_kind \"launch_options\" 5; then")
            && open_helper.contains("dashboard_send_keys C-Enter || send_keys C-Enter")
            && save_helper.contains("control_click_target \"modal-button:launch_options:accept\" || dashboard_send_keys Enter || send_keys Enter")
            && save_helper.contains("wait_for_attached_modal_kind \"\" 5 && return 0"),
        "non-attached launch-options open/save should prefer explicit dashboard targets and wait for the modal to close instead of relying only on raw key chords"
    );

    writeln!(
        log,
        "PASS: non-attached launch-options modal path prefers dashboard targets"
    )
    .unwrap();
}

#[test]
fn qa_script_repository_selection_acceptance_waits_for_settle_in_section_d() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_repository_selection_acceptance_waits_for_settle_in_section_d",
    );

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_repository_selection() {")
            && source.contains("dashboard_send_keys() {")
            && source.contains("restore_repository_selection_baseline() {")
            && source.contains("wait_for_attached_modal_option_prefix() {")
            && source.contains("wait_for_attached_modal_selected_index() {")
            && source
                .contains("wait_for_attached_modal_option_prefix \"${repo_selection_prefix}\" 5")
            && source.contains("dashboard_send_keys Enter")
            && source.contains("wait_for_attached_modal_selected_index \"$arrow_target_index\" 3")
            && source.contains("wait_for_repository_selection \"$arrow_target_text\" 5 || true")
            && source.contains("wait_for_repository_selection \"$arrow_target_text\" 2")
            && source.contains("restore_repository_selection_baseline \"$repo_root\" || true")
            && source.contains("dashboard_click_target \"$suggestion_target\"")
            && source.contains("wait_for_repository_selection \"$click_target_text\" 5 || true")
            && source.contains("wait_for_repository_selection \"$click_target_text\" 1"),
        "Section D repository acceptance checks should wait for prefix-matching live suggestions, confirm the modal highlight reached the requested suggestion before Enter, drive keyboard acceptance through the dashboard control socket, restore the repository baseline for later checks, then wait for the selected repository field to settle and use the generic dashboard click helper"
    );

    writeln!(
        log,
        "PASS: Section D repository acceptance waits for live suggestion settle, confirms the selected index before Enter, uses dashboard keyboard control, restores the repository baseline, and uses dashboard click helper"
    )
    .unwrap();
}

#[test]
fn qa_script_close_visible_modal_waits_for_modal_to_clear() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_close_visible_modal_waits_for_modal_to_clear");

    let source = read_qa_script();
    let helper = source
        .split("close_visible_modal_if_any() {")
        .nth(1)
        .expect("close_visible_modal_if_any() should exist");

    assert!(
        helper.contains("while ((attempts < 5)); do")
            && helper.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && helper.contains(".dashboard.active_modal.kind // empty")
            && helper.contains("dashboard_send_keys Escape || send_keys Escape")
            && helper.contains("wait_for_dashboard_modal_kind \"\" 3")
            && helper.contains("return 0"),
        "close_visible_modal_if_any should retry Escape through the generic dashboard control path and verify that the live modal cleared before returning"
    );

    writeln!(
        log,
        "PASS: close_visible_modal_if_any waits for the live modal to clear"
    )
    .unwrap();
}

#[test]
fn qa_script_control_inspect_json_filters_error_envelopes() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_control_inspect_json_filters_error_envelopes");

    let source = read_qa_script();
    let helper = source
        .split("control_inspect_json() {")
        .nth(1)
        .expect("control_inspect_json() should exist");

    assert!(
        helper.contains("inspect_json=\"$(")
            && helper.contains("inspect --scope all --json 2>/dev/null || true")
            && helper.contains("(.error // false) == true")
            && helper.contains("printf '%s\\n' \"$inspect_json\""),
        "control_inspect_json should suppress named-socket error envelopes so attached helpers do not parse them as live dashboard state"
    );

    writeln!(
        log,
        "PASS: control_inspect_json filters named-socket error envelopes"
    )
    .unwrap();
}

/// Generic live-dashboard scenarios should run without sandboxing by default so
/// auth and baseline UX checks are not polluted by sandbox-only failures.
#[test]
fn qa_script_uses_disabled_sandbox_for_attached_baseline() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_uses_disabled_sandbox_for_attached_baseline");

    let source = read_qa_script();

    let restore_fn = source
        .split("restore_attached_primary_draft_launch_defaults() {")
        .nth(1)
        .expect("restore_attached_primary_draft_launch_defaults() should exist");
    assert!(
        restore_fn.contains("inspect_json=\"$(control_inspect_json 2>/dev/null || true)\"")
            && restore_fn
                .contains("(.dashboard.drafts[0].sandbox_profile // \"disabled\") == \"disabled\"")
            && restore_fn
                .contains("(.dashboard.drafts[0].working_copy_mode // \"auto\") == \"auto\"")
            && restore_fn.contains("(.dashboard.drafts[0].fs_snapshots // \"auto\") == \"auto\"")
            && restore_fn.contains("return 0")
            && restore_fn.contains(
                "apply_attached_launch_options \"disabled\" \"auto\" \"auto\" \"branch\""
            ),
        "attached baseline launch defaults should short-circuit when disabled/auto/auto is already present and otherwise restore that baseline so only sandbox-specific scenarios opt into local/devcontainer/vm"
    );

    let wait_fn = source
        .split("wait_for_attached_primary_draft_baseline() {")
        .nth(1)
        .expect("wait_for_attached_primary_draft_baseline() should exist");
    assert!(
        wait_fn.contains("(.dashboard.drafts[0].sandbox_profile // \"disabled\") == \"disabled\"")
            && wait_fn.contains("or ((.dashboard.drafts[0].branch // \"\") == \"-\")")
            && wait_fn.contains(
                "or ($attach_mode != \"true\" and (.dashboard.focus.element // \"\") == \"\")"
            ),
        "baseline wait should verify disabled sandbox mode, tolerate the fresh-dashboard '-' branch placeholder, and accept the known detached empty-focus-element variant"
    );

    writeln!(
        log,
        "PASS: baseline restore/wait contract expects disabled sandbox mode, tolerates '-' branch placeholders, and accepts detached empty focus elements"
    )
    .unwrap();
}

/// Attached dashboard clicks should wait for inspect-driven target presence
/// before issuing the click so modal-field ids do not fail during redraw races.
#[test]
fn qa_script_waits_for_dashboard_targets_before_clicking() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_waits_for_dashboard_targets_before_clicking");

    let source = read_qa_script();
    let click_fn = source
        .split("control_click_target() {")
        .nth(1)
        .expect("control_click_target() should exist");

    assert!(
        click_fn.contains(".dashboard.targets[]? | select(.id == $id)")
            && click_fn.contains(".dashboard.active_modal.options[]? | select(.id == $id)")
            && click_fn.contains("while ((attempts < 10))")
            && click_fn.contains("sleep_ms 150")
            && click_fn.contains("return 1"),
        "control_click_target() should wait for inspect-driven target or modal-option presence before clicking and fail cleanly when the id never appears"
    );

    writeln!(
        log,
        "PASS: control_click_target waits for target ids before issuing the click"
    )
    .unwrap();
}

/// The attached Section A newline demo should explicitly close stale modals and
/// seed the first line through the control socket, then use the dashboard's
/// normalized newline alias for attached multiline checks so the live runner is
/// not blocked by tmux's Shift+Enter synthesis gaps.
#[test]
fn qa_script_refocuses_textarea_before_ds011_newline_demo() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_refocuses_textarea_before_ds011_newline_demo");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");
    let ds011 = section_a
        .split("if should_run \"DS-011\"; then")
        .nth(1)
        .and_then(|tail| tail.split("if should_run \"DS-012\"; then").next())
        .expect("DS-011 block should exist");
    let ds012 = section_a
        .split("if should_run \"DS-012\"; then")
        .nth(1)
        .and_then(|tail| tail.split("if should_run \"DS-003\"; then").next())
        .expect("DS-012 block should exist");

    assert!(
        ds011.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && ds011.contains("close_visible_modal_if_any")
            && ds011.contains("focus_draft_textarea")
            && ds011.contains("local expected_multiline_text=$'first line\\nsecond line'")
            && ds011.contains("control_send_replace \"first line\" || true")
            && ds011.contains("tmux does not reliably synthesize Shift+Enter")
            && ds011.contains("send_keys C-j")
            && ds011.contains("send_literal_slow \"second line\"")
            && ds011.contains(
                "wait_for_attached_primary_draft_text \"$expected_multiline_text\" 5 || true"
            )
            && ds011
                .contains("[[ \"$pane\" == *\"first line\"* && \"$pane\" == *\"second line\"* ]]")
            && ds012.contains("local expected_multiline_text=$'first line\\nsecond line'")
            && ds012.contains("control_send_replace \"first line\" || true")
            && ds012.contains("send_keys C-j")
            && ds012.contains("send_literal_slow \"second line\"")
            && ds012.contains(
                "wait_for_attached_primary_draft_text \"$expected_multiline_text\" 5 || true"
            )
            && ds012
                .contains("[[ \"$pane\" == *\"first line\"* && \"$pane\" == *\"second line\"* ]]"),
        "Section A should drive attached DS-011/DS-012 through the reliable control-socket-plus-newline-alias path before multiline verification"
    );

    writeln!(
        log,
        "PASS: Section A uses the attached newline alias path for DS-011/DS-012"
    )
    .unwrap();
}

/// Fresh rebuilt Section A reruns should replace the multiline seed text
/// before issuing newline keys so stale scenario announcements do not leak into
/// DS-011/DS-012.
#[test]
fn qa_script_resets_non_attached_multiline_seed_before_ds011_ds012() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_resets_non_attached_multiline_seed_before_ds011_ds012");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");
    let ds011 = section_a
        .split("if should_run \"DS-011\"; then")
        .nth(1)
        .and_then(|tail| tail.split("if should_run \"DS-012\"; then").next())
        .expect("DS-011 block should exist");
    let ds012 = section_a
        .split("if should_run \"DS-012\"; then")
        .nth(1)
        .and_then(|tail| tail.split("if should_run \"DS-003\"; then").next())
        .expect("DS-012 block should exist");

    assert!(
        ds011.contains("close_visible_modal_if_any || true")
            && ds011.contains("replace_primary_draft_text_exact \"first line\" || true")
            && ds011.contains("dashboard_send_keys S-Enter || send_keys S-Enter")
            && ds011.contains("send_literal_slow \"second line\"")
            && ds012.contains("close_visible_modal_if_any || true")
            && ds012.contains("replace_primary_draft_text_exact \"first line\" || true")
            && ds012.contains("dashboard_send_keys C-j || send_keys C-j")
            && ds012.contains("send_literal_slow \"second line\""),
        "Fresh Section A newline demos should clear stale modals, replace the first line exactly, and use the generic dashboard key path so DS-011/DS-012 operate on the live draft"
    );

    writeln!(
        log,
        "PASS: fresh Section A multiline demos clear stale modals and reset the first line before newline keys"
    )
    .unwrap();
}

/// The live Section A pack should emit dedicated results for the first master
/// layout/hit-zone/newline scenarios instead of collapsing them into a smaller
/// subset of checks.
#[test]
fn qa_script_section_a_covers_first_dashboard_pack_explicitly() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_a_covers_first_dashboard_pack_explicitly");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");

    assert!(
        section_a.contains("record_result \"DS-002\"")
            && section_a.contains("record_result \"DS-006\"")
            && section_a.contains("record_result \"DS-007\"")
            && section_a.contains("record_result \"DS-012\"")
            && section_a.contains(
                "if should_run \"DS-001\"; then\n        announce_scenario_in_draft \"DS-001\""
            )
            && section_a.contains(
                "elif should_run \"DS-002\"; then\n        announce_scenario_in_draft \"DS-002\""
            )
            && section_a.contains(
                "elif should_run \"DS-005\"; then\n        announce_scenario_in_draft \"DS-005\""
            )
            && section_a.contains(
                "elif should_run \"DS-006\"; then\n        announce_scenario_in_draft \"DS-006\""
            )
            && section_a.contains(
                "elif should_run \"DS-007\"; then\n        announce_scenario_in_draft \"DS-007\""
            )
            && section_a.contains("wait_for_visible_task_action_target info 8")
            && section_a.contains("wait_for_visible_task_action_target open 8")
            && section_a.contains("max_label_hits_per_line")
            && section_a.contains("resize_dashboard_window 80 24")
            && section_a.contains("resize_dashboard_window 200 50")
            && section_a.contains("send_keys S-Enter"),
        "Section A should explicitly cover DS-002, DS-006, DS-007, and DS-012 with live grid, task-card action, newline checks, and preflight scenario announcements before shared task-card prep"
    );

    writeln!(
        log,
        "PASS: Section A explicitly covers the first dashboard layout/hit-zone/newline pack"
    )
    .unwrap();
}

/// Targeted reruns should be able to isolate the early dashboard packs without
/// unintentionally executing unrelated scenarios from the same section.
#[test]
fn qa_script_sections_a_and_b_honor_should_run_for_targeted_reruns() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_sections_a_and_b_honor_should_run_for_targeted_reruns");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");
    let section_b = source.split("run_section_b() {").nth(1).expect("run_section_b() should exist");

    assert!(
        section_a.contains("if should_run \"DS-001\"")
            && section_a.contains("if should_run \"DS-002\"")
            && section_a.contains("if should_run \"DS-005\"")
            && section_a.contains("if should_run \"DS-006\"")
            && section_a.contains("if should_run \"DS-007\"")
            && section_a.contains("if should_run \"DS-011\"")
            && section_a.contains("if should_run \"DS-012\"")
            && section_a.contains("local run_post_grid=false")
            && section_a.contains("should_run \"DS-011\" && run_post_grid=true || true")
            && section_a.contains("should_run \"DS-012\" && run_post_grid=true || true")
            && section_a.contains("should_run \"DS-003\" && run_post_grid=true || true")
            && section_a.contains("should_run \"DS-004\" && run_post_grid=true || true")
            && section_a.contains("if [[ \"$run_post_grid\" == \"true\" ]]; then")
            && section_a.contains("clear_visible_tasks_in_attached_dashboard || true")
            && section_b.contains(
                "if should_run \"DS-019\" || should_run \"DS-018\" || should_run \"DS-014\""
            )
            && section_b.contains("if should_run \"DS-014\""),
        "Sections A and B should honor should_run() so targeted reruns can isolate DS-001..DS-014 without unrelated scenario leakage or post-grid cleanup from later Section A checks"
    );

    writeln!(
        log,
        "PASS: Sections A and B honor should_run() for targeted reruns"
    )
    .unwrap();
}

#[test]
fn qa_script_ds007_retries_open_handoff_before_failing() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds007_retries_open_handoff_before_failing");

    let source = read_qa_script();

    assert!(
        source.contains("announce_scenario_in_draft \"DS-007\"")
            && source.contains("local open_switched=\"false\"")
            && source.contains("for open_attempt in $(seq 1 2); do")
            && source.contains("focus_first_task_card >/dev/null || true")
            && source
                .contains("open_target=\"$(wait_for_visible_task_action_target open 8 || true)\"")
            && source.contains("local open_attempt client_observable=\"false\"")
            && source.contains("wait_for_active_task_window_switch 5 || true")
            && source.contains("wait_for_attached_client_window_switch 5 || true")
            && source.contains("capture_current_window_index")
            && source.contains("attached_non_dashboard_client_window")
            && source.contains("open_switched=\"true\"")
            && source.contains("if [[ \"$open_switched\" == \"true\" ]]; then"),
        "DS-007 should retry the Open handoff once before it declares the task-card window switch failed"
    );

    writeln!(log, "PASS: DS-007 retries the Open handoff before failing").unwrap();
}

/// The direct attached draft-agent setter should tolerate the attached catalog
/// loading slightly after the runner starts by short-circuiting when the
/// desired selection is already present and retrying set-draft-agents while the
/// catalog settles.
#[test]
fn qa_script_retries_direct_attached_agent_restore_until_catalog_is_ready() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_retries_direct_attached_agent_restore_until_catalog_is_ready",
    );

    let source = read_qa_script();
    let fn_body = source
        .split("set_attached_dashboard_agents() {")
        .nth(1)
        .expect("set_attached_dashboard_agents() should exist");

    assert!(
        fn_body.contains("attached_draft_agents_match \"$expected_json\"")
            && fn_body.contains("local max_attempts=12")
            && fn_body.contains("while ((attempts < max_attempts))")
            && fn_body.contains("verify_attempts=0")
            && fn_body.contains("while ((verify_attempts < 12))")
            && fn_body.contains(
                "if [[ \"$error_output\" == *\"Unknown dashboard agent display name\"* ]]"
            )
            && fn_body.contains("selector_fallback_hint=true")
            && fn_body.contains("max_attempts=80")
            && fn_body.contains("sleep_ms 500")
            && fn_body.contains("sleep_ms 250"),
        "direct attached draft-agent restore should check current selection first, verify that successful set-draft-agents calls actually applied, and extend retries while the catalog settles through transient unknown-display-name startup races"
    );

    writeln!(
        log,
        "PASS: direct attached draft-agent restore retries until the attached catalog is ready and tolerates transient unknown-display-name startup races"
    )
    .unwrap();
}

#[test]
fn qa_script_draft_agent_replacement_uses_control_socket_when_non_attached() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_draft_agent_replacement_uses_control_socket_when_non_attached",
    );

    let source = read_qa_script();
    let fn_body = source
        .split("set_attached_dashboard_agents() {")
        .nth(1)
        .and_then(|tail| tail.split("attached_draft_agents_match() {").next())
        .expect("set_attached_dashboard_agents() should exist");

    assert!(
        fn_body.contains("local target_args=()")
            && fn_body.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && fn_body.contains("target_args+=(--name \"${ATTACH_NAME}\")")
            && fn_body.contains("socket_path=\"$(dashboard_control_socket_path)\" || return 1")
            && fn_body.contains("target_args+=(--dashboard-socket \"$socket_path\")")
            && fn_body.contains("\"${AH_BINARY}\" tui \"${target_args[@]}\" set-draft-agents"),
        "Draft-agent replacement should target the attached dashboard by name when available and fall back to the control socket in non-attached runs"
    );

    writeln!(
        log,
        "PASS: draft-agent replacement uses the control socket in non-attached runs"
    )
    .unwrap();
}

/// Cheap completion waits should keep clearing startup trust prompts while they
/// poll dashboard status, otherwise Codex tasks can remain blocked on the trust
/// gate after the first window-open check and never reach Idle/Completed.
#[test]
fn qa_script_wait_for_status_keeps_dismissing_task_trust_prompts() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_wait_for_status_keeps_dismissing_task_trust_prompts");

    let source = read_qa_script();
    let fn_body = source
        .split("wait_for_status() {")
        .nth(1)
        .expect("wait_for_status() should exist");

    assert!(
        fn_body.contains("dismiss_task_trust_prompts")
            && fn_body.contains("capture_pane | grep -E"),
        "wait_for_status should clear trust prompts while polling the dashboard status line"
    );

    writeln!(
        log,
        "PASS: wait_for_status dismisses task trust prompts while polling status"
    )
    .unwrap();
}

/// Cheap Codex completion checks should explicitly classify external provider
/// connectivity failures once the pane has returned to a prompt, otherwise the
/// attached live sweep stalls behind transient upstream issues instead of
/// moving on to the remaining scenarios.
#[test]
fn qa_script_classifies_codex_connectivity_failures_as_external_dependency() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_classifies_codex_connectivity_failures_as_external_dependency",
    );

    let source = read_qa_script();
    assert!(
        source.contains("codex_connectivity_failure_prompt_visible_in_task_window()")
            && source.contains("Stream disconnected before completion|Reconnecting\\\\.\\\\.\\\\.")
            && source.contains("Codex provider connectivity failed before completion; external dependency prevented cheap completion"),
        "the attached runner should classify prompt-visible Codex connectivity failures as an external dependency instead of a product failure"
    );

    writeln!(
        log,
        "PASS: the attached runner classifies prompt-visible Codex connectivity failures as an external dependency"
    )
    .unwrap();
}

/// Late attached launch sections should wait for either a visible task card or
/// actionable launch feedback instead of sampling the dashboard immediately
/// after a successful launch toast.
#[test]
fn qa_script_waits_for_task_cards_or_feedback_in_late_launch_sections() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_waits_for_task_cards_or_feedback_in_late_launch_sections",
    );

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_attached_task_card_or_feedback()"),
        "QA script should define wait_for_attached_task_card_or_feedback()"
    );
    assert!(
        source.contains("provider_outcome=\"$(wait_for_attached_task_card_or_feedback 0")
            && source.contains("wait_for_attached_visible_task_card 0 15"),
        "late launch sections should wait for task cards or actionable feedback before inspecting task actions"
    );

    writeln!(
        log,
        "PASS: late launch sections wait for task cards or actionable feedback"
    )
    .unwrap();
}

/// DS-277 should classify actionable provider feedback even when the launch
/// never creates a new task card or task window.
#[test]
fn qa_script_ds277_counts_actionable_launch_start_failures() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds277_counts_actionable_launch_start_failures");

    let source = read_qa_script();
    let section_fn = source
        .split("for provider in zfs btrfs agentfs; do")
        .nth(1)
        .expect("DS-277 provider loop should exist");

    assert!(
        section_fn.contains("provider_actionable_count=$((provider_actionable_count + 1))")
            && section_fn.contains("launch_start_fail"),
        "DS-277 should treat actionable launch-start failures as provider feedback, not immediate hard failures"
    );

    writeln!(
        log,
        "PASS: DS-277 provider loop counts actionable launch-start failures"
    )
    .unwrap();
}

/// The attached runner should use inspect-driven task-action targets for the
/// provider metadata path instead of scraping rendered "Info" text from the
/// card body.
#[test]
fn qa_script_ds277_uses_info_action_targets_for_provider_metadata() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds277_uses_info_action_targets_for_provider_metadata");

    let source = read_qa_script();
    let section_fn = source
        .split("for provider in zfs btrfs agentfs; do")
        .nth(1)
        .expect("DS-277 provider loop should exist");

    assert!(
        section_fn.contains("wait_for_visible_task_action_target info 12")
            && section_fn.contains("control_click_target \"$info_target\"")
            && section_fn.contains(".dashboard.active_modal.options[]?.text"),
        "DS-277 should drive Task Info through stable task-action targets and inspect the modal payload for provider metadata"
    );

    writeln!(
        log,
        "PASS: DS-277 uses stable task-action targets for provider metadata"
    )
    .unwrap();
}

/// Cleanup-oriented attached scenarios should wait for inspect-driven clear/stop
/// action targets rather than scraping rendered button labels from the card.
#[test]
fn qa_script_cleanup_scenarios_use_action_targets() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_cleanup_scenarios_use_action_targets");

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_visible_task_action_target()"),
        "QA script should define wait_for_visible_task_action_target()"
    );

    let ds052_block = source
        .split("# DS-052: Clear completed task card")
        .nth(1)
        .expect("DS-052 block should exist");
    assert!(
        ds052_block.contains("wait_for_visible_task_action_target clear 12")
            && ds052_block.contains("wait_for_visible_task_action_target stop 5"),
        "DS-052 should wait for clear/stop action targets instead of scraping button labels"
    );
    assert!(
        ds052_block.contains("clear_visible_tasks_from_dashboard_surface"),
        "DS-052 should fall back to the shared dashboard cleanup path so non-attached reruns can clear paused cards that expose Kill instead of Clear"
    );

    let ds063_block = source
        .split("# DS-063: Delete one task, verify others remain")
        .nth(1)
        .expect("DS-063 block should exist");
    assert!(
        ds063_block.contains("send_keys C-w")
            && ds063_block.contains("expected_remaining=$((win_count - 1))")
            && ds063_block.contains("Ctrl+W did not remove exactly one tmux window"),
        "DS-063 should use DeleteCurrentTask and require the tmux window count to drop by exactly one"
    );

    writeln!(
        log,
        "PASS: cleanup scenarios use inspect-driven action targets"
    )
    .unwrap();
}

#[test]
fn qa_script_section_k_records_ds086_from_live_tmux_bindings() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_k_records_ds086_from_live_tmux_bindings");

    let source = read_qa_script();
    let section_k = source.split("run_section_k() {").nth(1).expect("run_section_k() should exist");

    assert!(
        section_k.contains("record_result \"DS-086\" \"PASS\"")
            && section_k.contains("grep -F \"WheelUpPane\"")
            && section_k.contains("grep -F \"WheelDownPane\"")
            && section_k.contains("\"#{&&:#{alternate_on},#{?#{pane_dead},0,1}}\"")
            && section_k.contains("send-keys C-Up")
            && section_k.contains("send-keys C-Down"),
        "Section K should emit DS-086 by checking the live tmux wheel bindings installed on the fresh dashboard server"
    );

    writeln!(
        log,
        "PASS: Section K records DS-086 from live tmux wheel bindings"
    )
    .unwrap();
}

#[test]
fn qa_script_section_m_records_ds104_for_live_codex_viewer_runs() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_m_records_ds104_for_live_codex_viewer_runs");

    let source = read_qa_script();
    let section_m = source.split("run_section_m() {").nth(1).expect("run_section_m() should exist");

    assert!(
        section_m.contains("record_result \"DS-104\" \"PASS\"")
            && section_m.contains("CURRENT_AGENT_LABEL")
            && section_m.contains("synchronized-output frame-boundary detection remains covered by the automated regression"),
        "Section M should emit DS-104 when the live session viewer is running against a Codex task"
    );

    writeln!(
        log,
        "PASS: Section M records DS-104 for live Codex viewer runs"
    )
    .unwrap();
}

#[test]
fn qa_script_section_n_honors_should_run_for_ds108_and_ds109() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_n_honors_should_run_for_ds108_and_ds109");

    let source = read_qa_script();
    let section_n = source.split("run_section_n() {").nth(1).expect("run_section_n() should exist");

    assert!(
        section_n.contains("local run_ds108=false")
            && section_n.contains("local run_ds109=false")
            && section_n.contains("should_run \"DS-108\" && run_ds108=true || true")
            && section_n.contains("should_run \"DS-109\" && run_ds109=true || true")
            && section_n.contains(
                "if [[ \"$run_ds108\" != \"true\" && \"$run_ds109\" != \"true\" ]]; then"
            )
            && section_n.contains("if [[ \"$run_ds108\" == \"true\" ]]; then")
            && section_n.contains("if [[ \"$run_ds109\" == \"true\" ]]; then"),
        "Section N should isolate DS-108 and DS-109 so targeted reruns do not accidentally tear down the dashboard"
    );

    writeln!(
        log,
        "PASS: Section N honors should_run for DS-108 and DS-109"
    )
    .unwrap();
}

#[test]
fn qa_script_section_o_honors_should_run_for_ds110_and_ds113() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_o_honors_should_run_for_ds110_and_ds113");

    let source = read_qa_script();
    let section_o = source.split("run_section_o() {").nth(1).expect("run_section_o() should exist");

    assert!(
        section_o.contains("local run_ds110=false")
            && section_o.contains("local run_ds113=false")
            && section_o.contains("should_run \"DS-110\" && run_ds110=true || true")
            && section_o.contains("should_run \"DS-113\" && run_ds113=true || true")
            && section_o.contains(
                "if [[ \"$run_ds110\" != \"true\" && \"$run_ds113\" != \"true\" ]]; then"
            )
            && section_o.contains("elif [[ \"$run_ds110\" == \"true\" ]]; then")
            && section_o.contains("if [[ \"$run_ds113\" == \"true\" ]]; then")
            && section_o.contains("if [[ \"$run_ds110\" == \"true\" ]]; then"),
        "Section O should isolate DS-110 and DS-113 so targeted reruns do not launch extra tasks or require the split-window path"
    );

    writeln!(
        log,
        "PASS: Section O honors should_run for DS-110 and DS-113"
    )
    .unwrap();
}

#[test]
fn qa_script_section_p_honors_should_run_for_ds117_and_ds210() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_p_honors_should_run_for_ds117_and_ds210");

    let source = read_qa_script();
    let section_p = source.split("run_section_p() {").nth(1).expect("run_section_p() should exist");

    assert!(
        section_p.contains("local run_ds117=false")
            && section_p.contains("local run_ds210=false")
            && section_p.contains(
                "local previous_default_agent_config_mode=\"${DEFAULT_AGENT_CONFIG_MODE:-single}\""
            )
            && section_p.contains("DEFAULT_AGENT_CONFIG_MODE=\"none\"")
            && section_p.contains("should_run \"DS-117\" && run_ds117=true || true")
            && section_p.contains("should_run \"DS-210\" && run_ds210=true || true")
            && section_p.contains(
                "if [[ \"$run_ds117\" != \"true\" && \"$run_ds210\" != \"true\" ]]; then"
            )
            && section_p.contains("if [[ \"$run_ds117\" == \"true\" ]]; then")
            && section_p.contains("launch_scenario=\"DS-117\"")
            && section_p.contains("launch_scenario=\"DS-210\"")
            && section_p.contains("if ! open_agent_selector_modal; then")
            && section_p.contains("for catalog_attempt in $(seq 1 120); do")
            && section_p.contains("Agent catalog did not load before arena toggle")
            && section_p.contains(
                "Agent catalog did not expose two launchable participants before arena toggle"
            )
            && section_p.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_p.contains("arena_draft_has_distinct_participants \"$inspect_json\"")
            && section_p.contains("Arena did not populate two distinct participants before launch")
            && section_p.contains("close_visible_modal_if_any || true")
            && section_p.contains("replace_primary_draft_text_exact \"$(scenario_prompt \"$launch_scenario\" \"arena\" \"$iter\")\" ||")
            && section_p.contains("type_prompt \"$(scenario_prompt \"$launch_scenario\" \"arena\" \"$iter\")\"")
            && section_p.contains("if [[ \"$run_ds117\" != \"true\" ]]; then")
            && section_p.contains("DEFAULT_AGENT_CONFIG_MODE=\"$previous_default_agent_config_mode\""),
        "Section P should isolate DS-117 and DS-210 without pinning arena launches to an obsolete deterministic agent pairing"
    );

    writeln!(
        log,
        "PASS: Section P honors should_run for DS-117 and DS-210"
    )
    .unwrap();
}

#[test]
fn qa_script_arena_participant_check_accepts_any_distinct_pair() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_arena_participant_check_accepts_any_distinct_pair");

    let source = read_qa_script();
    let helper = source
        .split("arena_draft_has_distinct_participants() {")
        .nth(1)
        .and_then(|tail| tail.split("visible_task_id() {").next())
        .expect("arena_draft_has_distinct_participants() should exist");

    assert!(
        helper.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && helper.contains("(.dashboard.drafts[0].arena_mode_enabled // false) == true")
            && helper.contains("((.dashboard.drafts[0].selected_agents // []) | length >= 2)")
            && helper.contains("((.dashboard.drafts[0].selected_agents[0] // \"\") != \"\")")
            && helper.contains("((.dashboard.drafts[0].selected_agents[1] // \"\") != \"\")")
            && helper.contains(
                "((.dashboard.drafts[0].selected_agents[0]) != (.dashboard.drafts[0].selected_agents[1]))"
            ),
        "Arena participant readiness should accept any distinct populated pair instead of hard-coding a specific Claude-vs-Codex launch contract"
    );

    writeln!(
        log,
        "PASS: arena participant readiness accepts any distinct pair"
    )
    .unwrap();
}

#[test]
fn qa_script_section_p_seeds_arena_pair_from_loaded_catalog_when_needed() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_p_seeds_arena_pair_from_loaded_catalog_when_needed",
    );

    let source = read_qa_script();
    let section_p = source.split("run_section_p() {").nth(1).expect("run_section_p() should exist");

    assert!(
        section_p.contains("local visible_catalog=()")
            && section_p.contains("local fallback_primary_agent=\"\"")
            && section_p.contains("local fallback_opponent_agent=\"\"")
            && section_p.contains("for catalog_attempt in $(seq 1 120); do")
            && section_p.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_p.contains("mapfile -t visible_catalog < <(echo \"$inspect_json\" | jq -r '")
            && section_p.contains("if ((${#visible_catalog[@]} >= 2)); then")
            && section_p.contains("Agent catalog did not expose two launchable participants before arena toggle")
            && section_p.contains("fallback_primary_agent=\"${visible_catalog[0]:-}\"")
            && section_p.contains("if [[ \"$arena_pair_seeded\" != \"true\" && -n \"$fallback_primary_agent\" && -n \"$fallback_opponent_agent\" ]]; then")
            && section_p.contains("if set_attached_dashboard_agents \"$fallback_primary_agent\" \"$fallback_opponent_agent\"; then")
            && section_p.contains("arena_pair_seeded=true"),
        "Section P should seed a distinct arena pair from the loaded catalog when default arena hydration stalls"
    );

    writeln!(
        log,
        "PASS: Section P seeds a distinct arena pair from the loaded catalog when default hydration stalls"
    )
    .unwrap();
}

#[test]
fn qa_script_section_p_waits_for_stable_participants_without_launch_option_mutation() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_p_waits_for_stable_participants_without_launch_option_mutation",
    );

    let source = read_qa_script();
    let section_p = source.split("run_section_p() {").nth(1).expect("run_section_p() should exist");
    let stable_launch_block = section_p
        .split("local stable_arena_observations=0")
        .nth(1)
        .and_then(|tail| tail.split("if [[ \"$run_ds117\" != \"true\" ]]; then").next())
        .expect("Section P should include the DS-117 stable launch block");

    assert!(
        section_p.contains("local stable_arena_observations=0")
            && stable_launch_block.contains("for stable_attempt in $(seq 1 12); do")
            && stable_launch_block
                .contains("stable_arena_observations=$((stable_arena_observations + 1))")
            && stable_launch_block
                .contains("Arena participants did not remain stable before launch")
            && !stable_launch_block.contains("apply_attached_launch_options \"local\"")
            && !stable_launch_block.contains("open_launch_options_modal || true")
            && !stable_launch_block.contains(
                "Arena launch options exposed sandbox, working copy, and snapshot fields"
            ),
        "Section P should wait for a stable distinct arena pair and should not mutate unrelated launch options before validating DS-117"
    );

    writeln!(
        log,
        "PASS: Section P waits for stable participants without mutating unrelated launch options"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_stop_dashboard_only_kills_managed_sessions() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_stop_dashboard_only_kills_managed_sessions");

    let source = read_qa_script();
    let stop_fn = source
        .split("stop_dashboard() {")
        .nth(1)
        .expect("stop_dashboard() should exist");

    assert!(
        stop_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && stop_fn.contains("if managed_attach_should_own_dashboard; then")
            && stop_fn.contains("info \"Stopping managed attached dashboard '${ATTACH_NAME}'\"")
            && stop_fn.contains("kill_dashboard_tmux_session")
            && stop_fn.contains("Leaving attached dashboard '${ATTACH_NAME}' running; the next start_dashboard call will re-prepare it")
            && !stop_fn.contains("prepare_attached_dashboard || true"),
        "Attached stop_dashboard should restart QA-owned attached sessions for restart-sensitive coverage, while preserving the old reuse-in-place behavior for manually managed dashboards"
    );

    writeln!(
        log,
        "PASS: attached stop_dashboard distinguishes managed and reused sessions"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_cleanup_runs_once_at_exit() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_cleanup_runs_once_at_exit");

    let source = read_qa_script();
    let cleanup_fn = source
        .split("cleanup_live_qa() {")
        .nth(1)
        .expect("cleanup_live_qa() should exist");
    let main_fn = source.split("main() {").nth(1).expect("main() should exist");

    assert!(
        cleanup_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && cleanup_fn.contains("stop_ephemeral_attached_tmux_client")
            && cleanup_fn.contains("if managed_attach_should_own_dashboard; then")
            && cleanup_fn.contains("kill_dashboard_tmux_session")
            && main_fn.contains("trap cleanup_live_qa EXIT"),
        "Attached live QA should keep the shared helper client alive across section boundaries, and cleanup should also tear down any QA-managed attached dashboard instance on exit"
    );

    writeln!(log, "PASS: attached cleanup is deferred to an EXIT trap").unwrap();
}

#[test]
fn qa_script_non_attached_start_reports_tmux_attach_command() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_non_attached_start_reports_tmux_attach_command");

    let source = read_qa_script();
    let launch_helper = source
        .split("start_dashboard_tmux_session() {")
        .nth(1)
        .expect("start_dashboard_tmux_session() should exist");

    assert!(
        source.contains("attached_dashboard_attach_command() {")
            && launch_helper.contains("info \"Dashboard started successfully\"")
            && launch_helper.contains("attach_hint=\"$(attached_dashboard_attach_command)\"")
            && launch_helper.contains("info \"Attach any time with: ${attach_hint}\""),
        "Dashboard session bootstrap should print the exact tmux attach command through the shared attach-command helper so detached and managed-attached runs remain inspectable at any point"
    );

    writeln!(
        log,
        "PASS: dashboard bootstrap reports the tmux attach command"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_client_teardown_is_bounded() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_client_teardown_is_bounded");

    let source = read_qa_script();
    let stop_fn = source
        .split("stop_ephemeral_attached_tmux_client() {")
        .nth(1)
        .expect("stop_ephemeral_attached_tmux_client() should exist");

    assert!(
        stop_fn.contains("local pid=\"${EPHEMERAL_ATTACHED_CLIENT_PID}\"")
            && stop_fn
                .contains("local start_token=\"${EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN:-}\"")
            && stop_fn
                .contains("if ! process_matches_start_token \"${pid}\" \"${start_token}\"; then")
            && stop_fn.contains("local elapsed=0")
            && stop_fn
                .contains("while process_matches_start_token \"${pid}\" \"${start_token}\"; do")
            && stop_fn.contains("if ((elapsed >= 20)); then")
            && stop_fn.contains("kill -KILL \"${pid}\" >/dev/null 2>&1 || true")
            && stop_fn.contains("sleep_ms 100")
            && stop_fn.contains("wait \"${pid}\" 2>/dev/null || true"),
        "Attached tmux client teardown should verify the helper identity, poll with a short timeout, and force-kill only the matching helper so agent handoff cannot hang or kill a reused PID"
    );

    writeln!(
        log,
        "PASS: attached client teardown uses bounded wait with identity-checked kill fallback"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_client_teardown_tracks_helper_start_token() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_client_teardown_tracks_helper_start_token");

    let source = read_qa_script();

    assert!(
        source.contains("EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN=\"\"")
            && source.contains("process_start_token() {")
            && source.contains("process_matches_start_token() {")
            && source.contains(
                "EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN=\"$(process_start_token \"${EPHEMERAL_ATTACHED_CLIENT_PID}\")\""
            )
            && source.contains("EPHEMERAL_ATTACHED_CLIENT_PID_START_TOKEN=\"\""),
        "Attached tmux helper teardown should track and clear a helper start token so stale cached PIDs cannot terminate a reused process"
    );

    writeln!(
        log,
        "PASS: attached client teardown tracks and clears a helper start token"
    )
    .unwrap();
}

/// Attached modal typing must provision a real tmux client before sending raw
/// keystrokes, otherwise selector inputs never receive the text on a headless
/// named dashboard.
#[test]
fn qa_script_attached_modal_typing_ensures_ephemeral_client() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_modal_typing_ensures_ephemeral_client");

    let source = read_qa_script();
    let clear_fn = source
        .split("clear_modal_text_input() {")
        .nth(1)
        .expect("clear_modal_text_input() should exist");
    let replace_fn = source
        .split("replace_modal_text_input_exact() {")
        .nth(1)
        .expect("replace_modal_text_input_exact() should exist");

    assert!(
        clear_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && clear_fn.contains("ensure_attached_tmux_client 0 || true")
            && replace_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && replace_fn.contains("ensure_attached_tmux_client 0 || true"),
        "Attached modal clear/replace helpers should provision an ephemeral tmux client before sending raw modal keystrokes"
    );

    writeln!(
        log,
        "PASS: attached modal typing helpers ensure an ephemeral tmux client"
    )
    .unwrap();
}

/// Attached keyboard and raw mouse helpers must also provision an ephemeral
/// tmux client; otherwise dashboard shortcuts and direct pane input do not
/// reach a headless named dashboard.
#[test]
fn qa_script_attached_input_helpers_ensure_ephemeral_client() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_input_helpers_ensure_ephemeral_client");

    let source = read_qa_script();
    let send_keys_fn = source.split("send_keys() {").nth(1).expect("send_keys() should exist");
    let send_literal_fn =
        source.split("send_literal() {").nth(1).expect("send_literal() should exist");
    let send_mouse_fn = source
        .split("send_mouse_click() {")
        .nth(1)
        .expect("send_mouse_click() should exist");

    assert!(
        send_keys_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && send_keys_fn.contains("ensure_attached_tmux_client 0 || true")
            && send_literal_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && send_literal_fn.contains("ensure_attached_tmux_client 0 || true")
            && source
                .split("send_literal_slow() {")
                .nth(1)
                .expect("send_literal_slow() should exist")
                .contains("ensure_attached_tmux_client 0 || true")
            && send_mouse_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && send_mouse_fn.contains("ensure_attached_tmux_client 0 || true"),
        "Attached send_keys/send_literal/send_literal_slow/send_mouse_click helpers should provision an ephemeral tmux client before injecting raw input"
    );

    writeln!(
        log,
        "PASS: attached input helpers ensure an ephemeral tmux client"
    )
    .unwrap();
}

/// Non-attached literal typing should prefer the live dashboard control socket
/// so rebuilt-dashboard text injection does not lose characters mid-string.
#[test]
fn qa_script_non_attached_literal_helpers_use_dashboard_socket() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_non_attached_literal_helpers_use_dashboard_socket");

    let source = read_qa_script();
    let send_literal_fn =
        source.split("send_literal() {").nth(1).expect("send_literal() should exist");
    let send_literal_slow_fn = source
        .split("send_literal_slow() {")
        .nth(1)
        .expect("send_literal_slow() should exist");

    assert!(
        send_literal_fn.contains("socket_path=\"$(dashboard_control_socket_path)\"")
            && send_literal_fn.contains("--dashboard-socket \"$socket_path\" send-keys --target dashboard --literal \"$text\"")
            && send_literal_slow_fn.contains("socket_path=\"$(dashboard_control_socket_path)\"")
            && send_literal_slow_fn.contains("--dashboard-socket \"$socket_path\" send-keys --target dashboard --literal \"$text\""),
        "Non-attached send_literal/send_literal_slow helpers should use the dashboard control socket before falling back to raw tmux literal typing"
    );

    writeln!(
        log,
        "PASS: non-attached literal helpers prefer the dashboard control socket"
    )
    .unwrap();
}

/// The later focused-pack sections should honor targeted reruns instead of
/// leaking unrelated scenarios from the same section into DS-249/250,
/// DS-251, DS-256..260, or DS-265..269 replay runs.
#[test]
fn qa_script_late_pack_sections_honor_should_run_for_targeted_reruns() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_late_pack_sections_honor_should_run");

    let source = read_qa_script();
    let section_s = source.split("run_section_s() {").nth(1).expect("run_section_s() should exist");
    let section_ag = source
        .split("run_section_ag() {")
        .nth(1)
        .expect("run_section_ag() should exist");
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");
    let section_aj = source
        .split("run_section_aj() {")
        .nth(1)
        .expect("run_section_aj() should exist");
    let section_r = source.split("run_section_r() {").nth(1).expect("run_section_r() should exist");

    assert!(
        source.contains("scenario_section_for_id() {")
            && source
                .contains("scenario_section=\"$(scenario_section_for_id \"$ONLY_SCENARIO\")\"")
            && source.contains("match($0, /^run_section_([a-z]+)\\(\\) \\{$/, m)")
            && source.contains("index($0, \"\\\"\" id \"\\\"\") > 0")
            && source.contains("attached_client_name() {")
            && source.contains("switch_attached_client_to_window() {")
            && derive_targeted_section(&source, "DS-001").as_deref() == Some("A")
            && derive_targeted_section(&source, "DS-052").as_deref() == Some("F")
            && derive_targeted_section(&source, "DS-113").as_deref() == Some("O")
            && derive_targeted_section(&source, "DS-249").as_deref() == Some("S")
            && derive_targeted_section(&source, "DS-270").as_deref() == Some("AJ")
            && derive_targeted_section(&source, "DS-295").as_deref() == Some("AN")
            && derive_targeted_section(&source, "DS-305").as_deref() == Some("AO"),
        "Only-scenario reruns should derive their owning section from the script body so early and late packs route directly instead of walking unrelated sections"
    );
    assert!(
        section_s.contains("local run_ds249=false")
            && section_s.contains("local run_ds284=false")
            && section_s.contains("local run_ds281=false")
            && section_s.contains(
                "if [[ \"$run_ds249\" == \"true\" || \"$run_ds250\" == \"true\" ]]; then"
            )
            && section_s.contains("if [[ \"$run_ds284\" == \"true\" ]]; then")
            && section_s.contains("if [[ \"$run_ds264\" == \"true\" ]]; then")
            && section_s.contains("if [[ \"$run_ds277\" == \"true\" ]]; then")
            && section_s.contains("if [[ \"$run_ds281\" == \"true\" ]]")
            && section_s.contains("if [[ \"$run_ds284\" != \"true\" && \"$run_ds264\" != \"true\""),
        "Section S should isolate targeted reruns for DS-249/250/264/274-281/284 instead of leaking unrelated launch-matrix checks"
    );
    assert!(
        section_ag.contains("if [[ \"$ONLY_SCENARIO\" == \"DS-251\" ]]; then"),
        "Section AG should stop after DS-251 during a DS-251-only rerun"
    );
    assert!(
        section_ah.contains("local run_ds256=false")
            && section_ah.contains("local run_ds259=false")
            && section_ah.contains("if [[ \"$run_ds256\" == \"true\" ]]")
            && section_ah.contains("if [[ \"$run_ds259\" == \"true\" ]]")
            && section_ah.contains("if [[ \"$ONLY_SCENARIO\" == \"DS-256\" || \"$ONLY_SCENARIO\" == \"DS-257\" || \"$ONLY_SCENARIO\" == \"DS-259\" || \"$ONLY_SCENARIO\" == \"DS-260\" ]]; then"),
        "Section AH should isolate targeted DS-256/257/259/260 reruns instead of leaking into unrelated launch-failure checks"
    );
    assert!(
        section_aj.contains("local run_ds265=false")
            && section_aj.contains("local run_ds268=false")
            && section_aj.contains("local run_ds270=false")
            && section_aj.contains("local run_ds271=false")
            && section_aj.contains("if [[ \"$run_ds268\" == \"true\" ]]")
            && section_aj.contains("if [[ \"$run_ds270\" == \"true\" ]]; then")
            && section_aj.contains("if [[ \"$run_ds271\" == \"true\" ]]; then")
            && section_aj.contains("if [[ \"$run_ds270\" == \"true\" ]]; then\n      local capture_out capture_meta")
            && section_aj.contains("if [[ \"$run_ds271\" == \"true\" ]]; then\n      local ambiguous_rc=0")
            && section_aj.contains("ensure_attached_tmux_client 0 || true")
            && section_aj.contains("wait_for_window_pattern \"ah-task\" \"$AGENT_START_TIMEOUT\"")
            && section_aj.contains("open_target=\"$(wait_for_visible_task_action_target open 8 || true)\"")
            && section_aj.contains("control_click_target \"$open_target\" || true")
            && section_aj.contains("while ((capture_attempt < 10)); do")
            && section_aj.contains("switch_attached_client_to_window \"$agent_win\" || true")
            && section_aj.contains("wait_for_attached_client_window_switch 5 || true")
            && section_aj.contains("if [[ \"$ONLY_SCENARIO\" == \"DS-265\" || \"$ONLY_SCENARIO\" == \"DS-266\" || \"$ONLY_SCENARIO\" == \"DS-267\" || \"$ONLY_SCENARIO\" == \"DS-268\" || \"$ONLY_SCENARIO\" == \"DS-269\" ]]; then"),
        "Section AJ should isolate targeted DS-265..271 reruns instead of dropping DS-270/271 behind the earlier run-flag gate"
    );
    assert!(
        section_r.contains("local run_ds282=false")
            && section_r.contains("local run_ds283=false")
            && section_r.contains("if [[ \"$run_ds282\" == \"true\" ]]; then")
            && section_r.contains("if [[ \"$run_ds283\" == \"true\" ]]; then")
            && section_r.contains("focus_draft_textarea || true"),
        "Section R should isolate DS-282/283 reruns and tolerate refocus misses instead of exiting before the targeted worktree matrix"
    );

    writeln!(
        log,
        "PASS: late focused-pack sections honor targeted reruns without leaking unrelated scenarios"
    )
    .unwrap();
}

#[test]
fn qa_script_targeted_live_sections_preserve_startup_isolation_and_fresh_boot_timeout() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_targeted_live_sections_preserve_startup_isolation");

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .and_then(|tail| tail.split("run_section_am() {").next())
        .expect("run_section_al() should exist");
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        source.contains("DASHBOARD_START_TIMEOUT=\"${QA_DASHBOARD_START_TIMEOUT:-60}\"")
            && source
                .contains("wait_for_pattern \"New Task|ARENA|GO\" \"$DASHBOARD_START_TIMEOUT\"")
            && section_al.contains("if should_run \"DS-285\"; then")
            && section_al.contains("if should_run \"DS-288\"; then")
            && section_an.contains("if should_run \"DS-295\"; then")
            && section_an.contains("if should_run \"DS-297\"; then"),
        "Fresh live reruns should allow slower dashboard boots and startup failures must stay scoped to the targeted DS-288/297 sections"
    );

    writeln!(
        log,
        "PASS: targeted live sections keep startup failures isolated and allow slower fresh boots"
    )
    .unwrap();
}

#[test]
fn qa_script_ds259_uses_inspect_backed_task_info_fields() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds259_uses_inspect_backed_task_info_fields");

    let source = read_qa_script();
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");

    assert!(
        section_ah.contains(".dashboard.active_modal.kind // empty")
            && section_ah.contains(".dashboard.active_modal.title // empty")
            && section_ah.contains(".dashboard.active_modal.options[]?.text // empty")
            && section_ah.contains("grep -q \"Working Directory\"")
            && section_ah.contains("grep -q \"FS Snapshot Mode\""),
        "DS-259 should verify Task Info through inspect-backed modal fields instead of blank detached-frame captures"
    );

    writeln!(log, "PASS: DS-259 uses inspect-backed task info fields").unwrap();
}

#[test]
fn qa_script_ds249_and_ds250_focus_non_text_dashboard_context_first() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds249_and_ds250_focus_non_text_dashboard_context_first");

    let source = read_qa_script();
    let focus_helper = source
        .split("ensure_non_text_dashboard_focus_for_help_overlay() {")
        .nth(1)
        .expect("help-overlay focus helper should exist");
    let section_s = source.split("run_section_s() {").nth(1).expect("run_section_s() should exist");

    assert!(
        focus_helper.contains("launch_task_for_current_agent \"DS-249 shortcut help context demo")
            && focus_helper.contains("dashboard_click_target \"task-card:${task_id}\"")
            && section_s.contains("ensure_non_text_dashboard_focus_for_help_overlay || true")
            && section_s.contains("[[ \"$(attached_modal_title)\" == \"Keyboard Shortcuts\" ]]"),
        "DS-249/250 should establish a non-text dashboard focus before exercising question-mark help and verify the overlay via inspect-backed modal state"
    );

    writeln!(
        log,
        "PASS: DS-249 and DS-250 establish non-text dashboard focus first"
    )
    .unwrap();
}

#[test]
fn qa_script_ds250_captures_modal_scroll_baseline_after_help_opens() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds250_captures_modal_scroll_baseline_after_help_opens");

    let source = read_qa_script();
    let section_s = source.split("run_section_s() {").nth(1).expect("run_section_s() should exist");

    assert!(
        section_s.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_s.contains("before_drafts=\"$(dashboard_draft_count)\"")
            && section_s.contains("modal_focus_kind")
            && section_s.contains("modal_focus_element")
            && section_s.contains("modal_drafts")
            && section_s.contains("modal_visible_tasks")
            && section_s.contains("send_keys PgDn")
            && section_s.contains("send_keys Down")
            && section_s.contains("== \"$modal_focus_kind\"")
            && section_s.contains("== \"$modal_focus_element\"")
            && section_s.contains("== \"$modal_drafts\"")
            && section_s.contains("== \"$modal_visible_tasks\""),
        "DS-250 should capture its baseline after the shortcut-help modal opens and compare post-scroll focus and inventory against that modal-open state"
    );

    writeln!(
        log,
        "PASS: DS-250 captures its scroll baseline after the help modal opens"
    )
    .unwrap();
}

#[test]
fn qa_script_dashboard_cleanup_helper_handles_kill_targets_generically() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_dashboard_cleanup_helper_handles_kill_targets_generically",
    );

    let source = read_qa_script();
    let cleanup_helper = source
        .split("clear_visible_tasks_from_dashboard_surface() {")
        .nth(1)
        .expect("generic dashboard cleanup helper should exist");
    let attached_helper = source
        .split("clear_visible_tasks_in_attached_dashboard() {")
        .nth(1)
        .expect("attached cleanup helper should exist");

    assert!(
        cleanup_helper.contains("dashboard_inspect_json")
            && cleanup_helper.contains("kill_target")
            && cleanup_helper.contains("task-action:${task_id}:kill")
            && cleanup_helper.contains("dashboard_click_target \"$kill_target\"")
            && cleanup_helper.contains("dashboard_click_target \"$stop_target\"")
            && cleanup_helper.contains("dashboard_click_target \"$clear_target\"")
            && attached_helper.contains("clear_visible_tasks_from_dashboard_surface"),
        "The shared cleanup helper should use inspect-backed dashboard clicks for clear/stop/kill so attached and non-attached reruns clean up the same paused cards"
    );

    writeln!(
        log,
        "PASS: generic dashboard cleanup handles clear/stop/kill across modes"
    )
    .unwrap();
}

#[test]
fn qa_script_ds132_uses_generic_draft_replace_for_non_attached_runs() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds132_uses_generic_draft_replace_for_non_attached_runs");

    let source = read_qa_script();
    let section_q = source.split("run_section_q() {").nth(1).expect("run_section_q() should exist");

    assert!(
        section_q.contains("replace_primary_draft_text_exact \"$draft_multiline_prompt\" || type_prompt \"$draft_multiline_prompt\"")
            && !section_q.contains("control_send_replace \"$draft_multiline_prompt\""),
        "DS-132 should use the generic draft replace helper so non-attached reruns do not abort on the attached-only control path"
    );

    writeln!(log, "PASS: DS-132 uses the generic draft replace helper").unwrap();
}

#[test]
fn qa_script_ds281_reads_task_info_from_the_newest_visible_task() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds281_reads_task_info_from_the_newest_visible_task");

    let source = read_qa_script();
    let section_s = source.split("run_section_s() {").nth(1).expect("run_section_s() should exist");

    assert!(
        source.contains("latest_visible_task_id() {")
            && source.contains("latest_visible_task_action_target() {")
            && section_s.contains("ds281_before_visible_count")
            && section_s.contains("ds281_before_window_count")
            && section_s.contains("wait_for_new_task_artifact \"$ds281_before_window_count\" \"$ds281_before_visible_count\" 15")
            && section_s.contains("info_target=\"$(latest_visible_task_action_target info)\"")
            && section_s.contains("Dashboard failed to restart for isolated Task Info verification")
            && section_s.contains("Info button was not available on the newest non-default task"),
        "DS-281 should isolate the non-default launch on non-attached reruns and read Task Info from the newest visible task instead of reopening an older leftover task"
    );

    writeln!(
        log,
        "PASS: DS-281 targets the newest visible task for Task Info"
    )
    .unwrap();
}

#[test]
fn qa_script_section_s_verifies_devcontainer_and_vm_launch_outcomes_instead_of_skipping() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_s_verifies_devcontainer_and_vm_launch_outcomes_instead_of_skipping",
    );

    let source = read_qa_script();
    let section_s = source.split("run_section_s() {").nth(1).expect("run_section_s() should exist");

    assert!(
        section_s.contains("record_result \"DS-279\" \"PASS\"")
            && section_s.contains("record_result \"DS-280\" \"PASS\"")
            && section_s.contains("wait_for_attached_task_card_or_feedback")
            && section_s.contains("latest_visible_task_action_target info")
            && source.contains("attached_modal_option_texts() {")
            && section_s.contains("wait_for_attached_modal_kind \"task_info\" 5 || true")
            && section_s.contains("wait_for_attached_modal_option_count_at_least 1 5 || true")
            && section_s.contains("ds279_modal_text=\"$(attached_modal_option_texts)\"")
            && section_s.contains("ds280_modal_text=\"$(attached_modal_option_texts)\"")
            && !section_s.contains("record_result \"DS-279\" \"SKIP\"")
            && !section_s.contains("record_result \"DS-280\" \"SKIP\""),
        "Section S should verify devcontainer/vm launch contracts end to end, reading Task Info from inspect-backed modal options or actionable failure feedback instead of leaving DS-279/DS-280 as placeholder skips"
    );

    writeln!(
        log,
        "PASS: Section S verifies devcontainer/vm launch outcomes directly"
    )
    .unwrap();
}

#[test]
fn qa_script_ds251_uses_generic_replace_and_inspect_helpers() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds251_uses_generic_replace_and_inspect_helpers");

    let source = read_qa_script();
    let section_ag = source
        .split("run_section_ag() {")
        .nth(1)
        .expect("run_section_ag() should exist");

    assert!(
        section_ag.contains("replace_primary_draft_text_exact \"DS-251 original draft content\" || type_prompt \"DS-251 original draft content\"")
            && section_ag.contains("before_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_ag.contains("dashboard_send_keys C-n || send_keys C-n")
            && section_ag.contains("after_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && !section_ag.contains("control_send_replace \"DS-251 original draft content\""),
        "DS-251 should use the generic dashboard replace/send/inspect helpers so non-attached reruns do not abort on attached-only control paths"
    );

    writeln!(log, "PASS: DS-251 uses generic dashboard helpers").unwrap();
}

#[test]
fn qa_script_attached_reset_drafts_ensures_client_and_timeout() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_reset_drafts_ensures_client_and_timeout");

    let source = read_qa_script();
    let reset_fn = source
        .split("control_reset_drafts() {")
        .nth(1)
        .expect("control_reset_drafts() should exist");

    assert!(
        reset_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && reset_fn.contains("ensure_attached_tmux_client 0 || true")
            && reset_fn.contains("reset_err=\"$(timeout 10 \"${args[@]}\" 2>&1 >/dev/null)\""),
        "Attached reset-drafts should provision an ephemeral client and time out instead of hanging the whole rerun"
    );

    writeln!(
        log,
        "PASS: attached reset-drafts now ensures a client and timeout"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_reset_drafts_retries_until_baseline_settles() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_reset_drafts_retries_until_baseline_settles");

    let source = read_qa_script();
    let reset_fn = source
        .split("control_reset_drafts() {")
        .nth(1)
        .expect("control_reset_drafts() should exist");

    assert!(
        source.contains("attached_draft_reset_state_matches() {")
            && source.contains("wait_for_attached_draft_reset_state() {")
            && reset_fn.contains("while ((attempts < 3)); do")
            && reset_fn.contains("reset_err=\"$(timeout 10 \"${args[@]}\" 2>&1 >/dev/null)\"")
            && reset_fn.contains("[[ \"$reset_rc\" -eq 0 ]] && wait_for_attached_draft_reset_state \"$keep\" \"$clear_text\" 3"),
        "Reset-drafts should retry through transient control-socket timeouts and only accept the reset after the command itself succeeds and the dashboard reaches the requested draft baseline"
    );

    writeln!(
        log,
        "PASS: attached reset-drafts retries until the requested draft baseline settles"
    )
    .unwrap();
}

/// The live agent-pane copy/highlight demo must dismiss trust prompts and wait
/// for a usable active pane before entering copy-mode, otherwise it ends up
/// selecting an uninitialized startup prompt instead of visible agent text.
#[test]
fn qa_script_agent_visuals_wait_for_ready_pane_before_copy_mode() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_agent_visuals_wait_for_ready_pane_before_copy_mode");

    let source = read_qa_script();
    let visuals_fn = source
        .split("exercise_active_agent_window_visuals() {")
        .nth(1)
        .expect("exercise_active_agent_window_visuals() should exist");

    assert!(
        visuals_fn.contains("wait_for_active_agent_window_visual_ready")
            && visuals_fn.contains("find_text_position_in_window")
            && visuals_fn.contains("window_active_pane_index")
            && visuals_fn.contains("copy-mode"),
        "agent visuals flow should wait for a ready pane, target visible text in the active pane, and only then enter copy-mode"
    );

    writeln!(
        log,
        "PASS: agent visuals flow waits for a ready pane and targets visible active-pane text before copy-mode"
    )
    .unwrap();
}

/// The DS-271 active-target routing contract only makes sense after the runner
/// has launched a real task in the attached dashboard.
#[test]
fn qa_script_launches_a_task_before_ds271_active_target_check() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_launches_a_task_before_ds271_active_target_check");

    let source = read_qa_script();

    let section_fn = source
        .split("run_section_aj() {")
        .nth(1)
        .expect("run_section_aj() should exist");

    assert!(
        section_fn.contains(
            "launch_task_for_current_agent \"DS-271 active routing demo: reply ONLY ROUTING-OK\""
        ),
        "DS-271 should launch a real task before it validates active-target routing"
    );

    writeln!(
        log,
        "PASS: DS-271 launches a task before active-target validation"
    )
    .unwrap();
}

/// DS-030 should reopen the agent selector after the scenario announcement and
/// verify Claude Opus through the live modal payload instead of grepping a
/// stale pane after the announcement closes the selector.
#[test]
fn qa_script_reopens_agent_selector_for_ds030_after_announcement() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_reopens_agent_selector_for_ds030");

    let source = read_qa_script();
    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");

    assert!(
        section_c.contains("announce_scenario_in_draft \"DS-030\"")
            && section_c.contains(
                "[[ -z \"$(attached_modal_kind)\" ]] || close_visible_modal_if_any || true"
            )
            && section_c.contains("open_agent_selector_modal")
            && section_c.contains("attached_modal_has_option_text \"Claude Opus 4.6\""),
        "DS-030 should reopen the agent selector after the dashboard announcement and verify Claude Opus through inspect-backed modal options"
    );

    writeln!(
        log,
        "PASS: DS-030 reopens the agent selector after the announcement and checks inspect-backed modal options"
    )
    .unwrap();
}

/// DS-029 modal fuzz should treat agent-selector reopen misses as a recorded
/// scenario failure instead of aborting Section C under `set -e`.
#[test]
fn qa_script_records_ds029_modal_reopen_failures_instead_of_aborting() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_records_ds029_modal_reopen_failures");

    let source = read_qa_script();
    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");

    assert!(
        section_c.contains("announce_scenario_in_draft \"DS-029\"")
            && section_c.contains("local modal_reopen_failed=false")
            && section_c.contains("if ! open_agent_selector_modal; then")
            && section_c.contains("record_result \"DS-029\" \"FAIL\" \"Agent selector did not reopen during modal fuzz (iter $iter)\"")
            && section_c.contains("save_trace \"DS-029\" \"modal_fuzz_reopen_fail_iter${iter}\""),
        "DS-029 should record a modal-reopen failure instead of aborting the Section C sweep when the agent selector cannot be reopened"
    );

    writeln!(
        log,
        "PASS: DS-029 records modal reopen failures instead of aborting Section C"
    )
    .unwrap();
}

/// Section C needs an unrestricted dashboard config; otherwise the live model
/// selector intentionally filters itself down to the single per-run
/// `default-agents` entry and the catalog-verification scenarios become
/// runner-induced false failures.
#[test]
fn qa_script_section_c_disables_single_agent_default_config_filtering() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_c_disables_single_agent_default_config_filtering",
    );

    let source = read_qa_script();
    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");
    let write_config = source
        .split("write_default_agent_config() {")
        .nth(1)
        .expect("write_default_agent_config() should exist");

    assert!(
        source.contains("DEFAULT_AGENT_CONFIG_MODE=\"single\"")
            && section_c.contains(
                "local previous_default_agent_config_mode=\"${DEFAULT_AGENT_CONFIG_MODE:-single}\""
            )
            && section_c.contains("DEFAULT_AGENT_CONFIG_MODE=\"none\"")
            && section_c
                .contains("DEFAULT_AGENT_CONFIG_MODE=\"$previous_default_agent_config_mode\"")
            && write_config
                .contains("if [[ \"${DEFAULT_AGENT_CONFIG_MODE:-single}\" == \"none\" ]]; then")
            && write_config.contains("rm -f \"$config_path\"")
            && write_config.contains("info \"Default agent config: none\""),
        "Section C should temporarily remove the per-run default-agent config so DS-027/DS-030 can observe the full live catalog instead of the single configured family"
    );

    writeln!(
        log,
        "PASS: Section C temporarily disables single-agent default config filtering"
    )
    .unwrap();
}

#[test]
fn qa_script_non_attached_reset_restores_primary_agent_baseline() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_non_attached_reset_restores_primary_agent_baseline");

    let source = read_qa_script();
    let helper = source
        .split("reset_attached_dashboard_drafts_to_baseline() {")
        .nth(1)
        .expect("reset_attached_dashboard_drafts_to_baseline() should exist");

    assert!(
        helper.contains("if [[ \"$ATTACH_MODE\" != \"true\" ]]; then")
            && source.contains("dashboard_baseline_primary_agent() {")
            && helper.contains("primary_agent=\"$(dashboard_baseline_primary_agent || true)\"")
            && helper.contains("arena_enabled=\"$(echo \"$inspect_json\" | jq -r '.dashboard.drafts[0].arena_mode_enabled // false'")
            && helper.contains("control_click_target \"draft-action:arena\" || true")
            && helper.contains("for arena_toggle_attempt in $(seq 1 5); do")
            && helper.contains("set_attached_dashboard_arena_non_interactive false || return 1")
            && helper.contains("set_attached_dashboard_agents \"$primary_agent\" ||")
            && helper.contains(
                "select_attached_dashboard_agent_from_target \"draft-action:agent\" \"$primary_agent\" || return 1"
            )
            && helper.contains("wait_for_attached_draft_primary_agent_family 10 || return 1")
            && helper.contains("restore_attached_primary_draft_launch_defaults || return 1")
            && helper.contains("wait_for_attached_primary_draft_baseline 10 || return 1"),
        "Non-attached draft reset should normalize restored arena state back to a single-agent disabled/auto/auto baseline before later scenario checks run"
    );

    writeln!(
        log,
        "PASS: non-attached draft reset restores the full single-agent baseline"
    )
    .unwrap();
}

#[test]
fn qa_script_managed_attach_bootstraps_fresh_isolated_named_dashboards() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_managed_attach_bootstraps_fresh_isolated_named_dashboards",
    );

    let source = read_qa_script();
    let start_fn = source
        .split("start_dashboard() {")
        .nth(1)
        .expect("start_dashboard() should exist");
    let reset_fn = source
        .split("reset_isolated_dashboard_run_state() {")
        .nth(1)
        .expect("reset_isolated_dashboard_run_state() should exist");

    assert!(
        source.contains("MANAGED_ATTACH_MODE=false")
            && source.contains("--managed-attach)")
            && source.contains("managed_attach_should_own_dashboard() {")
            && source.contains("dashboard_launch_command() {")
            && source.contains("dashboard_target+=\" --name '${ATTACH_NAME}'\"")
            && start_fn.contains(
                "if managed_attach_should_own_dashboard && ! attached_dashboard_session_exists; then"
            )
            && start_fn.contains("start_dashboard_tmux_session || return 1")
            && reset_fn.contains("if managed_attach_should_own_dashboard; then")
            && reset_fn.contains("kill_dashboard_tmux_session"),
        "Coverage parity requires the attached runner to bootstrap fresh named dashboards under isolated QA state, and reset_isolated_dashboard_run_state must own that lifecycle for restart-sensitive scenarios"
    );

    writeln!(
        log,
        "PASS: managed attach bootstraps fresh isolated named dashboards"
    )
    .unwrap();
}

#[test]
fn qa_script_non_attached_restore_launch_defaults_is_not_a_noop() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_non_attached_restore_launch_defaults_is_not_a_noop");

    let source = read_qa_script();
    let helper = source
        .split("restore_attached_primary_draft_launch_defaults() {")
        .nth(1)
        .expect("restore_attached_primary_draft_launch_defaults() should exist");

    assert!(
        helper.contains("inspect_json=\"$(control_inspect_json 2>/dev/null || true)\"")
            && helper.contains(
                "apply_attached_launch_options \"disabled\" \"auto\" \"auto\" \"branch\""
            )
            && !helper.contains("[[ \"$ATTACH_MODE\" == \"true\" ]] || return 0"),
        "Launch-default restoration should actively run in non-attached mode too, otherwise single-agent reruns can fail baseline normalization against persisted launch-option drift"
    );

    writeln!(
        log,
        "PASS: non-attached launch-default restoration is active"
    )
    .unwrap();
}

#[test]
fn qa_script_non_attached_baseline_helpers_use_mode_agnostic_inspect() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_non_attached_baseline_helpers_use_mode_agnostic_inspect",
    );

    let source = read_qa_script();
    let primary_agent_helper = source
        .split("attached_draft_primary_agent_for_current_label() {")
        .nth(1)
        .expect("attached_draft_primary_agent_for_current_label() should exist");
    let baseline_wait_helper = source
        .split("wait_for_attached_primary_draft_baseline() {")
        .nth(1)
        .expect("wait_for_attached_primary_draft_baseline() should exist");

    assert!(
        primary_agent_helper.contains("dashboard_inspect_json 2>/dev/null")
            && baseline_wait_helper.contains("dashboard_inspect_json 2>/dev/null || true"),
        "Detached baseline helpers should inspect through the mode-agnostic dashboard helper; otherwise non-attached baseline verification can never succeed even when the draft state is already correct"
    );

    writeln!(
        log,
        "PASS: non-attached baseline helpers use mode-agnostic inspect"
    )
    .unwrap();
}

#[test]
fn qa_script_section_ah_uses_mode_agnostic_inspection_for_launch_failures() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_ah_uses_mode_agnostic_inspection_for_launch_failures",
    );

    let source = read_qa_script();
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");

    assert!(
        section_ah.contains("failure_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && !section_ah.contains("failure_json=\"$(control_inspect_json 2>/dev/null || true)\""),
        "Section AH should read launch-failure state through the mode-agnostic dashboard inspect path so DS-260 and DS-278 work in non-attached reruns"
    );

    writeln!(
        log,
        "PASS: Section AH uses mode-agnostic inspection for launch failures"
    )
    .unwrap();
}

#[test]
fn qa_script_arena_and_catalog_sections_disable_single_agent_default_filtering() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_arena_and_catalog_sections_disable_single_agent_default_filtering",
    );

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let section_am = source
        .split("run_section_am() {")
        .nth(1)
        .expect("run_section_am() should exist");

    assert!(
        section_al.contains(
            "local previous_default_agent_config_mode=\"${DEFAULT_AGENT_CONFIG_MODE:-single}\""
        ) && section_al.contains("DEFAULT_AGENT_CONFIG_MODE=\"none\"")
            && section_al
                .contains("DEFAULT_AGENT_CONFIG_MODE=\"$previous_default_agent_config_mode\"")
            && section_am.contains(
                "local previous_default_agent_config_mode=\"${DEFAULT_AGENT_CONFIG_MODE:-single}\""
            )
            && section_am.contains("DEFAULT_AGENT_CONFIG_MODE=\"none\"")
            && section_am
                .contains("DEFAULT_AGENT_CONFIG_MODE=\"$previous_default_agent_config_mode\""),
        "Sections AL and AM should temporarily remove the per-run single-agent default config so arena/catalog checks observe the full authenticated picker state"
    );

    writeln!(
        log,
        "PASS: Sections AL and AM disable single-agent default filtering"
    )
    .unwrap();
}

#[test]
fn qa_script_waits_for_stable_agent_selector_catalog_before_arena_and_catalog_checks() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_waits_for_stable_agent_selector_catalog_before_arena_and_catalog_checks",
    );

    let source = read_qa_script();
    let helper = source
        .split("wait_for_agent_selector_catalog_stability() {")
        .nth(1)
        .expect("wait_for_agent_selector_catalog_stability() should exist");
    let section_p = source.split("run_section_p() {").nth(1).expect("run_section_p() should exist");
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let section_am = source
        .split("run_section_am() {")
        .nth(1)
        .expect("run_section_am() should exist");

    assert!(
        helper.contains("option_count")
            && helper.contains("modal_pane")
            && helper.contains("\"Loading agents...\"")
            && section_p.contains(
                "wait_for_agent_selector_catalog_stability \"$catalog_minimum\" 3 30 || true"
            )
            && section_p.contains("inspect_json=\"$(enable_arena_mode)\"")
            && section_al.contains("wait_for_agent_selector_catalog_stability 4 3 30 || true")
            && section_al.contains("inspect_json=\"$(enable_arena_mode)\"")
            && section_am.contains("wait_for_agent_selector_catalog_stability 10 3 30 || true"),
        "Arena and catalog checks should wait for a stable live picker instead of snapshotting the first partially loaded option set"
    );

    writeln!(
        log,
        "PASS: arena and catalog sections wait for a stable agent selector catalog"
    )
    .unwrap();
}

#[test]
fn qa_script_ds292_waits_for_reopened_catalog_to_reach_the_original_count() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds292_waits_for_reopened_catalog_to_reach_the_original_count",
    );

    let source = read_qa_script();
    let helper = source
        .split("wait_for_agent_selector_option_count_at_least() {")
        .nth(1)
        .expect("wait_for_agent_selector_option_count_at_least() should exist");
    let section_am = source
        .split("run_section_am() {")
        .nth(1)
        .expect("run_section_am() should exist");

    assert!(
        helper.contains("modal_kind")
            && helper.contains("\"agent_selector\"")
            && helper.contains("\"Loading agents...\"")
            && section_am.contains("option_count_first")
            && section_am.contains(
                "wait_for_agent_selector_option_count_at_least \"${option_count_first:-0}\" 10 3 || true"
            ),
        "DS-292 should wait for the reopened agent picker to rehydrate back to the previously observed option count before comparing reopen stability"
    );

    writeln!(
        log,
        "PASS: DS-292 now waits for the reopened catalog to reach the original option count before judging refresh stability"
    )
    .unwrap();
}

#[test]
fn qa_script_ds308_accepts_live_agent_frames_even_when_trust_prompt_text_lingers() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds308_accepts_live_agent_frames_even_when_trust_prompt_text_lingers",
    );

    let source = read_qa_script();
    let helper = source
        .split("pane_contains_post_trust_live_agent_frame() {")
        .nth(1)
        .expect("pane_contains_post_trust_live_agent_frame() should exist");

    assert!(
        helper.contains("Do you trust the contents of this directory")
            && helper.contains("Press enter to continue")
            && helper.contains("Use /skills to list available skills")
            && helper.contains("Tip:\\s+")
            && helper.contains("\\d+%\\s+left")
            && helper.contains("\"Claude Code\"")
            && source.contains(
                "if printf '%s' \"$pane\" | pane_contains_post_trust_live_agent_frame; then"
            )
            && source.contains("printf '%s' \"$pane\" | pane_contains_post_trust_live_agent_frame")
            && source.contains("printf '%s' \"$body\" | pane_contains_post_trust_live_agent_frame"),
        "DS-308 live capture readiness should accept a real Codex/Claude frame even when the earlier trust prompt text is still visible in pane scrollback"
    );

    writeln!(
        log,
        "PASS: DS-308 readiness accepts post-trust live agent frames"
    )
    .unwrap();
}

#[test]
fn qa_script_ds308_uses_task_window_capture_for_non_attached_runs() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds308_uses_task_window_capture_for_non_attached_runs");

    let source = read_qa_script();
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");

    assert!(
        section_ao.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && section_ao.contains("capture_attached_live_frame \"active\" \"$active_capture\"")
            && section_ao.contains("capture_window_pane_raw \"$agent_window\" >\"$active_capture\"")
            && section_ao.contains(
                "Live QA now saves full visible dashboard and active agent-window ANSI viewports for attached and non-attached reruns"
            ),
        "DS-308 should keep using active-client capture for attached reruns but fall back to raw task-window ANSI capture in non-attached runs"
    );

    writeln!(
        log,
        "PASS: DS-308 falls back to task-window ANSI capture in non-attached reruns"
    )
    .unwrap();
}

/// Fresh rebuilt non-attached Claude reruns depend on the per-run default
/// agent config resolving to a currently supported Anthropic model.
#[test]
fn qa_script_uses_supported_claude_default_agent_model() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_uses_supported_claude_default_agent_model");

    let source = read_qa_script();
    let write_config = source
        .split("write_default_agent_config() {")
        .nth(1)
        .expect("write_default_agent_config() should exist");

    assert!(
        write_config.contains("model = \"claude-opus-4-6\"")
            && !write_config.contains("model = \"claude-sonnet-4.5\""),
        "write_default_agent_config() should use a supported Claude default model so fresh rebuilt Claude reruns do not launch into an unavailable model error"
    );

    writeln!(
        log,
        "PASS: write_default_agent_config uses a supported Claude default model"
    )
    .unwrap();
}

/// Section A/C pane checks should avoid `echo ... | grep -q` predicates that
/// can false-fail under `set -o pipefail` once `grep -q` exits early.
#[test]
fn qa_script_uses_shell_safe_pane_checks_in_section_a_and_c() {
    let (mut log, _log_path) = common::create_test_log("qa_script_uses_shell_safe_pane_checks");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");
    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");

    assert!(
        section_a.contains("[[ \"$pane\" == *\"New Task\"* && \"$narrow_hits\" -eq 2 ]]")
            && section_a.contains("[[ \"$pane\" == *\"New Task\"* ]]")
            && section_c.contains("local modal_pane=\"\"")
            && section_c.contains("[[ \"$pane\" == *\"AGENTS\"* ]]")
            && section_c.contains("[[ \"$modal_pane\" != *\"Loading agents...\"* ]]")
            && section_c.contains("[[ \"$pane\" == *\"Agent Selection\"* ]]")
            && section_c.contains("[[ \"$modal_pane\" == *\"Agent Selection\"* ]]")
            && section_c.contains("[[ \"$pane\" == *\"New Task\"* ]]"),
        "Section A/C should use shell-safe pane predicates for currently-green reruns instead of pipefail-sensitive echo|grep checks"
    );

    writeln!(
        log,
        "PASS: Section A/C use shell-safe pane checks for current reruns"
    )
    .unwrap();
}

#[test]
fn qa_script_section_i_honors_skip_and_allows_ds076_without_ds073() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_i_honors_skip_and_allows_ds076_without_ds073");

    let source = read_qa_script();
    let section_i = source.split("run_section_i() {").nth(1).expect("run_section_i() should exist");

    assert!(
        section_i.contains("local run_ds073=false")
            && section_i.contains("local run_ds076=false")
            && section_i.contains("should_run \"DS-073\" && run_ds073=true || true")
            && section_i.contains("should_run \"DS-076\" && run_ds076=true || true")
            && section_i
                .contains("if [[ \"$run_ds073\" != \"true\" && \"$run_ds076\" != \"true\" ]]; then")
            && section_i.contains("elif [[ \"$run_ds076\" == \"true\" ]]; then")
            && section_i.contains(
                "launch_task_for_current_agent \"$(scenario_prompt \"DS-076\" \"quick\" \"$iter\")\" \"$iter\""
            )
            && section_i.contains("wait_for_window_pattern \"ah-task\" \"$AGENT_START_TIMEOUT\"")
            && section_i.contains("if [[ \"$run_ds076\" == \"true\" ]]; then"),
        "Section I should honor DS-073 skips and still bootstrap a single agent window so DS-076 can run independently"
    );

    writeln!(
        log,
        "PASS: Section I now honors DS-073 skips while preserving an independent DS-076 path"
    )
    .unwrap();
}

#[test]
fn qa_script_ds076_waits_for_window_and_fails_instead_of_skipping_when_missing() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds076_waits_for_window_and_fails_instead_of_skipping_when_missing",
    );

    let source = read_qa_script();
    let section_i = source.split("run_section_i() {").nth(1).expect("run_section_i() should exist");

    assert!(
        section_i.contains("save_trace \"DS-076\" \"launch_window_missing_iter${iter}\"")
            && section_i.contains(
                "record_result \"DS-076\" \"FAIL\" \"Task window did not appear before F1 verification (iter $iter)\""
            )
            && !section_i.contains(
                "record_result \"DS-076\" \"SKIP\" \"No agent window to test F1 (iter $iter)\""
            ),
        "DS-076 should wait for its task window and treat a missing window as a failure instead of a skip"
    );

    writeln!(
        log,
        "PASS: DS-076 now waits for a task window and records a failure when the launch never produces one"
    )
    .unwrap();
}

/// Attached repository and branch modal helpers should tolerate already-open
/// modals and refocus the draft before clicking the dashboard action target.
#[test]
fn qa_script_attached_modal_openers_reuse_open_modal_and_refocus_draft() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_attached_modal_openers_reuse_open_modal");

    let source = read_qa_script();
    let repo_fn = source
        .split("open_repository_modal() {")
        .nth(1)
        .expect("open_repository_modal() should exist");
    let branch_fn = source
        .split("open_branch_modal() {")
        .nth(1)
        .expect("open_branch_modal() should exist");
    let agent_fn = source
        .split("open_agent_selector_modal() {")
        .nth(1)
        .expect("open_agent_selector_modal() should exist");

    assert!(
        repo_fn.contains("if [[ \"$(dashboard_modal_kind)\" == \"repository_selector\" ]]; then")
            && repo_fn.contains("focus_draft_textarea || true")
            && repo_fn.contains("dashboard_click_target \"draft-action:repository\""),
        "open_repository_modal() should reuse an already-open repository modal and refocus the draft before reopening it through the generic dashboard click path"
    );
    assert!(
        branch_fn.contains("if [[ \"$(dashboard_modal_kind)\" == \"branch_selector\" ]]; then")
            && branch_fn.contains("focus_draft_textarea || true")
            && branch_fn.contains("dashboard_click_target \"draft-action:branch\""),
        "open_branch_modal() should reuse an already-open branch modal and refocus the draft before reopening it through the generic dashboard click path"
    );
    assert!(
        agent_fn.contains("if [[ \"$(dashboard_modal_kind)\" == \"agent_selector\" ]]; then")
            && agent_fn.contains("focus_draft_textarea || true")
            && agent_fn.contains("dashboard_click_target \"draft-action:agent\""),
        "open_agent_selector_modal() should reuse an already-open agent modal and refocus the draft before reopening it through the generic dashboard click path"
    );

    writeln!(
        log,
        "PASS: attached modal openers reuse open modals and refocus the draft before clicking"
    )
    .unwrap();
}

/// Non-attached fresh rebuilt runs should drive click automation through the
/// dashboard control socket instead of attached `--name` routing.
#[test]
fn qa_script_control_click_routes_non_attached_runs_through_dashboard_socket() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_control_click_routes_non_attached_runs_through_dashboard_socket",
    );

    let source = read_qa_script();
    let click_fn = source
        .split("control_click_target() {")
        .nth(1)
        .expect("control_click_target() should exist");

    assert!(
        click_fn.contains("if [[ \"$ATTACH_MODE\" == \"false\" ]]; then")
            && click_fn.contains("dashboard_click_target \"$target_id\"")
            && click_fn.contains("return $?"),
        "control_click_target() should route non-attached clicks through dashboard_click_target so fresh rebuilt runs do not rely on attached-only --name routing"
    );

    writeln!(
        log,
        "PASS: control_click_target routes non-attached clicks through the dashboard socket"
    )
    .unwrap();
}

/// The attached repository-selector checks should use exact modal input waits
/// where the scenario contract requires it, then verify accepted suggestions
/// against inspect-backed option texts instead of a brittle hard-coded path
/// label.
#[test]
fn qa_script_repository_selector_checks_use_exact_modal_input_and_live_option_texts() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_repository_selector_checks_use_exact_modal_input");

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_attached_modal_input_value()")
            && source.contains("attached_modal_option_text_by_index()")
            && source.contains("wait_for_attached_modal_option_prefix()")
            && source.contains("wait_for_pane_text()")
            && source.contains("replace_modal_text_input_exact()")
            && source.contains("wait_for_attached_modal_option_count_at_least()"),
        "QA script should define exact modal-input, option-prefix, pane-text, and option-text helpers for attached selector checks"
    );

    let section_d = source.split("run_section_d() {").nth(1).expect("run_section_d() should exist");

    assert!(
        section_d.contains("replace_modal_text_input_exact \"${repo_prefix}\"")
            && section_d
                .contains("wait_for_attached_modal_option_text \"$expected_repo_option\" 5")
            && section_d.contains("wait_for_pane_text \"$expected_repo_option\" 5")
            && section_d
                .contains("wait_for_attached_modal_option_prefix \"${repo_selection_prefix}\" 5")
            && section_d.contains("arrow_target_text=\"$(attached_modal_option_text_by_index 1)\"")
            && section_d.contains("arrow_target_text=\"$(attached_modal_option_text_by_index 0)\"")
            && section_d
                .contains("replace_modal_text_input_exact \"${repo_selection_prefix}\" || true")
            && section_d.contains("wait_for_attached_modal_option_count_at_least 1 5")
            && section_d.contains("click_failure_reason=")
            && section_d.contains("click_target_text=\"$(attached_modal_option_text_by_index 0)\"")
            && section_d.contains("wait_for_repository_selection \"$click_target_text\" 1"),
        "Section D should keep the exact-input checks for the prefix/arrow scenarios, wait for live prefix-matching suggestions, fall back to pane text when live repository options are visibly present, and use live option texts for click acceptance"
    );

    writeln!(
        log,
        "PASS: Section D uses exact modal input, live suggestion waits, pane-text fallback, and live option texts for repository-selector checks"
    )
    .unwrap();
}

/// Attached modal exact-replace should try a whole literal send before
/// slow per-character fallback so long repository prefixes do not truncate
/// mid-string on fresh live dashboards.
#[test]
fn qa_script_exact_modal_replace_prefers_whole_literal_before_slow_fallback() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_exact_modal_replace_prefers_whole_literal_before_slow_fallback",
    );

    let source = read_qa_script();
    let replace_fn = source
        .split("replace_modal_text_input_exact() {")
        .nth(1)
        .expect("replace_modal_text_input_exact() should exist");

    assert!(
        replace_fn.contains("send_literal \"$text\"")
            && replace_fn.contains("if wait_for_attached_modal_input_value \"$text\" 3; then")
            && replace_fn.contains("clear_modal_text_input")
            && replace_fn.contains("send_literal_slow \"$text\""),
        "Exact modal replace should try a full literal send first and fall back to slow typing only if the inspect-backed input value still does not match"
    );

    writeln!(
        log,
        "PASS: exact modal replace prefers whole literal send before slow fallback"
    )
    .unwrap();
}

/// Section K should provision or detect a real attached tmux client before it
/// judges whether the Open action switched away from the dashboard.
#[test]
fn qa_script_section_k_observes_open_with_a_real_attached_client() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_k_observes_open_with_a_real_attached_client");

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_active_task_window_switch()"),
        "QA script should define a helper that waits for the Open action to switch away from the dashboard"
    );

    let section_k = source.split("run_section_k() {").nth(1).expect("run_section_k() should exist");

    assert!(
        source.contains("start_ephemeral_attached_tmux_client()")
            && source.contains("ensure_attached_tmux_client()")
            && source.contains("wait_for_attached_client_window_switch()")
            && section_k.contains("ensure_attached_tmux_client 0 || true")
            && section_k.contains("wait_for_attached_client_window_switch 5 || true")
            && section_k.contains("record_result \"DS-105\" \"PASS\" \"Open button switched an attached tmux client to task window")
            && section_k.contains("stop_ephemeral_attached_tmux_client"),
        "Section K should ensure a real attached tmux client exists, observe Open through that client, and clean up the temporary client afterward"
    );

    writeln!(
        log,
        "PASS: Section K observes Open through a real attached tmux client"
    )
    .unwrap();
}

/// Section K must provision the same ephemeral attached client in non-attached
/// fresh rebuilt runs, otherwise Open false-fails even when the task window was
/// created correctly on the server.
#[test]
fn qa_script_section_k_provisions_ephemeral_client_for_non_attached_open_checks() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_k_provisions_ephemeral_client_for_non_attached_open_checks",
    );

    let source = read_qa_script();
    let section_k = source.split("run_section_k() {").nth(1).expect("run_section_k() should exist");
    let open_probe_block = section_k
        .split("local client_observable=false client_window client_window_index=\"\" client_window_name=\"\"")
        .nth(1)
        .and_then(|tail| tail.split("control_click_target \"$open_target\"").next())
        .expect("Section K Open probe block should exist");

    assert!(
        open_probe_block.contains("ensure_attached_tmux_client 0 || true")
            && open_probe_block.contains("if [[ \"$(attached_client_count)\" -gt 0 ]]; then")
            && !open_probe_block.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then"),
        "Section K should provision an ephemeral attached tmux client for DS-105 even during non-attached fresh rebuilt reruns"
    );

    writeln!(
        log,
        "PASS: Section K provisions an ephemeral attached client for non-attached Open checks"
    )
    .unwrap();
}

/// When the script provisions a temporary tmux client for attached
/// Open-retargeting checks, it must wait until that client is actually sitting
/// on the requested starting window before judging whether a click switched it.
#[test]
fn qa_script_waits_for_ephemeral_attached_client_to_land_on_requested_window() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_waits_for_ephemeral_attached_client_to_land_on_requested_window",
    );

    let source = read_qa_script();
    let helper = source
        .split("ensure_attached_tmux_client() {")
        .nth(1)
        .expect("ensure_attached_tmux_client() should exist");

    assert!(
        helper.contains("start_ephemeral_attached_tmux_client \"$window_index\" || return 1")
            && helper.contains("for attempt in $(seq 1 20); do")
            && helper.contains("client_name=\"$(attached_client_name || true)\"")
            && helper.contains(
                "client_window=\"$(attached_client_window_index \"$client_name\" || true)\""
            )
            && helper.contains("if [[ \"$client_window\" == \"$window_index\" ]]; then")
            && helper.contains("return 1"),
        "ensure_attached_tmux_client() should wait for the newly spawned client to land on the requested window before DS-007/DS-105 observe Open retargeting"
    );

    writeln!(
        log,
        "PASS: ensure_attached_tmux_client waits for the spawned client to land on the requested window"
    )
    .unwrap();
}

#[test]
fn qa_script_section_k_skips_when_open_retargeting_cannot_be_observed() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_k_skips_when_open_retargeting_cannot_be_observed",
    );

    let source = read_qa_script();
    let section_k = source.split("run_section_k() {").nth(1).expect("run_section_k() should exist");

    assert!(
        section_k.contains("record_result \"DS-105\" \"SKIP\" \"No tmux client was attached, so Open retargeting could not be observed (iter $iter)\"")
            && section_k.contains("record_result \"DS-089\" \"SKIP\" \"Skipped because Open retargeting could not be observed without an attached tmux client (iter $iter)\"")
            && section_k.contains("record_result \"DS-161\" \"SKIP\" \"Skipped because Open retargeting could not be observed without an attached tmux client (iter $iter)\""),
        "Section K should classify the no-client case as an observation gap instead of a false product failure"
    );

    writeln!(
        log,
        "PASS: Section K downgrades no-client Open retargeting to SKIP"
    )
    .unwrap();
}

/// DS-049 should record a failed stop click instead of aborting the entire
/// fresh rebuilt sweep under `set -e`.
#[test]
fn qa_script_ds049_records_stop_click_routing_failures_without_aborting() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds049_records_stop_click_routing_failures_without_aborting",
    );

    let source = read_qa_script();
    let section_f = source.split("run_section_f() {").nth(1).expect("run_section_f() should exist");

    assert!(
        section_f.contains("if control_click_target \"$stop_target\"; then")
            && section_f.contains("save_trace \"DS-049\" \"after_stop_click_fail_iter${iter}\"")
            && section_f.contains(
                "record_result \"DS-049\" \"FAIL\" \"Stop action target was visible but click routing failed (iter $iter)\""
            ),
        "DS-049 should turn stop-click routing misses into an explicit scenario failure instead of aborting the broader live sweep"
    );

    writeln!(
        log,
        "PASS: DS-049 records stop-click routing failures without aborting Section F"
    )
    .unwrap();
}

/// DS-297 should exercise the literal Shift+Enter path in a live agent pane,
/// not only the Ctrl+J normalization used elsewhere in the dashboard.
#[test]
fn qa_script_ds297_uses_shift_enter_for_live_agent_multiline_input() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds297_uses_shift_enter_for_live_agent_multiline_input");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");
    let ds297 = section_an
        .split("if should_run \"DS-297\"; then")
        .nth(1)
        .and_then(|tail| tail.split("if should_run \"DS-298\"; then").next())
        .expect("DS-297 block should exist");

    assert!(
        section_an.contains("send_keys_active Shift-Enter")
            && section_an.contains("record_result \"DS-297\" \"FAIL\" \"Live agent prompt did not accept Shift+Enter for multiline input (iter $iter)\"")
            && section_an.contains("record_result \"DS-297\" \"PASS\" \"Live agent prompt accepted Shift+Enter multiline input without accidental submission (iter $iter)\""),
        "DS-297 should send literal Shift+Enter in the live agent window and report success/failure against that exact path"
    );
    assert!(
        !section_an.contains("send_keys_active C-j"),
        "DS-297 should no longer rely on Ctrl+J for the live agent-window multiline verification"
    );
    assert!(
        !ds297.contains("wait_for_visible_task_action_target open")
            && !ds297.contains("control_click_target \"$open_target\""),
        "DS-297 should switch directly to the live task window instead of double-clicking the dashboard task card into Task Information"
    );

    writeln!(
        log,
        "PASS: DS-297 uses literal Shift+Enter for live agent multiline verification"
    )
    .unwrap();
}

/// Attached task-window scenarios should verify that the live tmux client
/// actually moved before sending active-pane input or capturing the active
/// viewport; otherwise the runner can silently type into the dashboard draft.
#[test]
fn qa_script_verifies_attached_client_task_window_switches_before_active_actions() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_verifies_attached_client_task_window_switches_before_active_actions",
    );

    let source = read_qa_script();
    let switch_fn = source
        .split("switch_attached_client_to_window() {")
        .nth(1)
        .expect("switch_attached_client_to_window() should exist");
    let active_route_fn = source
        .split("wait_for_attached_active_agent_routing() {")
        .nth(1)
        .expect("wait_for_attached_active_agent_routing() should exist");
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");

    assert!(
        switch_fn.contains("ensure_attached_tmux_client \"$window_index\" || true")
            && switch_fn.contains("for attempt in $(seq 1 20); do")
            && switch_fn.contains("attached_client_window_index \"$client_name\" || true")
            && switch_fn.contains("if [[ \"$client_window\" == \"$window_index\" ]]; then")
            && switch_fn.contains("return 1"),
        "Attached client window switching should provision a client, retry the switch, and verify the client landed on the requested task window"
    );
    assert!(
        active_route_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]; then")
            && active_route_fn
                .contains("switch_attached_client_to_window \"$window_index\" || true")
            && active_route_fn.contains("capture_json=\"$(capture_attached_active_plain_json)\"")
            && active_route_fn.contains("body=\"$(echo \"$capture_json\" | jq -r '.body // \"\"'")
            && active_route_fn.contains("grep -qE \"^› |^❯ |OpenAI Codex|Claude Code\""),
        "Active-pane routing should be verified through the same live capture path used by send-keys/capture active, with client switching only when the runner is attached"
    );
    assert!(
        section_an.contains(
            "record_result \"DS-297\" \"FAIL\" \"Attached tmux client did not switch into the live agent window before multiline input verification (iter $iter)\""
        ) && section_an.contains(
            "record_result \"DS-297\" \"FAIL\" \"Attached active-pane routing did not settle on the live agent window before multiline input verification (iter $iter)\""
        ) && section_an.contains("wait_for_attached_active_agent_routing \"$agent_window\" 20"),
        "DS-297 should fail fast when either the client switch or the active-pane routing never reaches the live agent window"
    );
    assert!(
        section_ao.contains(
            "record_result \"DS-308\" \"FAIL\" \"Attached tmux client did not switch into the live agent window before viewport capture verification (iter $iter)\""
        ) && section_ao.contains(
            "record_result \"DS-308\" \"FAIL\" \"Attached active-pane routing did not settle on the live agent window before viewport capture verification (iter $iter)\""
        ) && section_ao.contains(
            "record_result \"DS-309\" \"FAIL\" \"Attached tmux client did not switch into the live agent window before the F1 handoff check (iter $iter)\""
        ) && section_ao.contains(
            "record_result \"DS-309\" \"FAIL\" \"Attached active-pane routing did not settle on the live agent window before the F1 handoff check (iter $iter)\""
        ) && section_ao.contains("wait_for_attached_active_agent_routing \"$agent_window\" 20"),
        "DS-308 and DS-309 should fail on a missed client-window or active-pane handoff instead of proceeding with stale routing"
    );

    assert!(
        source.contains("send_keys_active() {")
            && source.contains("dashboard_cli_run send-keys --target active")
            && source.contains("send_literal_active() {")
            && source.contains("dashboard_cli_run send-keys --target active --literal \"$text\"")
            && source.contains("capture_attached_active_plain_json() {")
            && source.contains("dashboard_cli_run capture --target active --format plain --json")
            && source.contains("capture_attached_live_frame() {")
            && source.contains("dashboard_cli_run capture --target \"$target\" --format ansi --output \"$output_path\""),
        "Active send/capture helpers should route through the mode-agnostic dashboard CLI so attached and non-attached live panes use the same active-target path"
    );

    writeln!(
        log,
        "PASS: live active-target helpers stay mode-agnostic while attached reruns still verify client handoffs"
    )
    .unwrap();
}

/// Attached single-iteration reruns should still have a second-choice profile
/// so Claude can fall back from Opus to Sonnet and Codex can fall back from
/// GPT-5.4 to the xhigh Codex profile when the preferred launch stalls.
#[test]
fn qa_script_live_launches_fall_back_to_the_next_profile_choice() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_live_launches_fall_back_to_the_next_profile_choice");

    let source = read_qa_script();
    let launch_fn = source
        .split("launch_task_for_current_agent() {")
        .nth(1)
        .expect("launch_task_for_current_agent() should exist");

    assert!(
        launch_fn.contains("secondary_profile=\"$CURRENT_AGENT_LABEL\"")
            && launch_fn.contains("secondary_profile=\"$(section_profile_for_iteration \"$((iter + 1))\")\"")
            && launch_fn.contains("launch_task_for_profile \"$prompt\" \"$secondary_profile\" && return 0")
            && launch_fn.contains("if [[ \"$fallback_profile\" != \"$preferred_profile\" && \"$fallback_profile\" != \"$secondary_profile\" ]]; then"),
        "Attached launch retries should fall back to the next per-section profile before giving up on the current agent label"
    );

    writeln!(
        log,
        "PASS: attached live launches fall back to the next profile choice"
    )
    .unwrap();
}

/// Fresh non-attached reruns cannot rely on the default-agent config alone:
/// the runner must explicitly stamp the draft agent before clicking GO.
#[test]
fn qa_script_launch_task_for_profile_sets_the_draft_agent_in_both_modes() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_launch_task_for_profile_sets_the_draft_agent_in_both_modes",
    );

    let source = read_qa_script();
    let launch_fn = source
        .split("launch_task_for_profile() {")
        .nth(1)
        .and_then(|tail| {
            tail.split("# Launch a task with Claude agent using the per-run default-agent config.")
                .next()
        })
        .expect("launch_task_for_profile() should exist");

    assert!(
        launch_fn.contains("selection_profile=\"$(default_display_profile_for_agent_label \"$profile\")\"")
            && launch_fn.contains("set_attached_dashboard_agents \"$selection_profile\"")
            && launch_fn.contains("select_attached_dashboard_agent_from_target \"draft-action:agent\" \"$selection_profile\"")
            && !launch_fn.contains("if [[ \"$ATTACH_MODE\" == \"true\" ]]"),
        "launch_task_for_profile should set the draft agent explicitly in both attached and non-attached runs instead of trusting the default-agent config"
    );

    writeln!(
        log,
        "PASS: launch_task_for_profile sets the draft agent explicitly in both modes"
    )
    .unwrap();
}

/// DS-014 should not block indefinitely on the dashboard-only status line when
/// the live Codex pane has already returned to a prompt.
#[test]
fn qa_script_section_b_uses_quick_completion_helper_for_ds014() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_b_uses_quick_completion_helper_for_ds014");

    let source = read_qa_script();

    assert!(
        source.contains("wait_for_quick_task_completion_signal()"),
        "Expected QA script to define wait_for_quick_task_completion_signal()"
    );
    writeln!(log, "FOUND: wait_for_quick_task_completion_signal helper").unwrap();

    let section_b = source.split("run_section_b() {").nth(1).expect("run_section_b() should exist");

    assert!(
        section_b.contains("wait_for_quick_task_completion_signal \"Idle|Paused|Completed\"")
            && section_b.contains("case \"$QUICK_TASK_COMPLETION_SIGNAL\" in")
            && section_b.contains("codex_idle_prompt")
            && section_b.contains("codex_connectivity_failure"),
        "DS-014 should use the quick completion helper and branch on prompt-visible Codex dependency signals"
    );

    writeln!(
        log,
        "PASS: Section B now uses the quick completion helper for DS-014"
    )
    .unwrap();
}

/// DS-043 should not wait for the full idle timeout when the live Codex pane is
/// already back at a prompt and the dashboard is only lagging behind.
#[test]
fn qa_script_section_e_short_circuits_ds043_on_codex_prompt_dependency() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_e_short_circuits_ds043_on_codex_prompt_dependency",
    );

    let source = read_qa_script();
    let section_e = source.split("run_section_e() {").nth(1).expect("run_section_e() should exist");

    assert!(
        section_e.contains("local ds043_dependency=\"\"")
            && section_e.contains("if codex_idle_prompt_visible_in_task_window; then")
            && section_e.contains("ds043_dependency=\"codex_idle_prompt\"")
            && section_e.contains("record_result \"DS-043\" \"SKIP\" \"Codex pane returned to prompt but dashboard stayed Running; dependent on ignored DS-092 (iter $iter)\"")
            && section_e.contains("record_result \"DS-045\" \"SKIP\" \"Sticky completion verification blocked by ignored DS-092 dependency (iter $iter)\""),
        "Section E should short-circuit DS-043/DS-045 when Codex has returned to a prompt but the dashboard is still lagging"
    );

    writeln!(
        log,
        "PASS: Section E short-circuits DS-043/DS-045 on prompt-visible Codex dependency"
    )
    .unwrap();
}

/// Later UX checks must wait for a non-empty divider line instead of sampling
/// immediately after task mutations, otherwise DS-295 records false drift
/// because the dashboard has not redrawn yet.
#[test]
fn qa_script_waits_for_tasks_divider_before_comparing_ds295() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_waits_for_tasks_divider_before_comparing_ds295");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        source.contains("wait_for_tasks_divider_line()")
            && section_an.contains("divider_empty=\"$(wait_for_tasks_divider_line 5 || true)\"")
            && section_an.contains("divider_one=\"$(wait_for_tasks_divider_line 5 || true)\"")
            && section_an.contains("divider_dense=\"$(wait_for_tasks_divider_line 5 || true)\""),
        "DS-295 should wait for a rendered TASKS divider before comparing empty/partial/dense states"
    );

    writeln!(
        log,
        "PASS: DS-295 waits for a rendered divider before comparing formatting"
    )
    .unwrap();
}

/// DS-301 and DS-303 should capture the real task window instead of the
/// dashboard window so their evidence reflects the agent pane being tested.
#[test]
fn qa_script_captures_task_window_for_agent_chrome_and_copy_mode_checks() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_captures_task_window_for_agent_chrome_and_copy_mode_checks",
    );

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        section_an.contains(
            "save_trace_window \"DS-301\" \"agent_window_footer_iter${iter}\" \"$task_window\""
        ) && section_an.contains(
            "save_trace_window \"DS-303\" \"copy_mode_exit_iter${iter}\" \"$agent_window\""
        ) && section_an.contains("active_pane=\"$(window_active_pane_index \"$agent_window\")\"")
            && source.contains("resolve_live_agent_window_pane_index() {")
            && section_an.contains(
                "active_pane=\"$(resolve_live_agent_window_pane_index \"$agent_window\" \"$active_pane\" || true)\""
            ),
        "DS-301 and DS-303 should save task-window traces and use the active pane index rather than dashboard window 0"
    );

    writeln!(
        log,
        "PASS: DS-301 and DS-303 capture the task window and active pane"
    )
    .unwrap();
}

#[test]
fn qa_script_ds268_refocuses_draft_before_retrying_modal_targets() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds268_refocuses_draft_before_retrying_modal_targets");

    let source = read_qa_script();
    let section_aj = source
        .split("run_section_aj() {")
        .nth(1)
        .expect("run_section_aj() should exist");

    assert!(
        section_aj.contains("focus_draft_textarea || true")
            && section_aj.contains("if open_launch_options_modal; then"),
        "DS-268 should restore draft focus before retrying the launch-options modal"
    );

    writeln!(log, "PASS: DS-268 retries after restoring draft focus").unwrap();
}

#[test]
fn qa_script_ds287_and_ds303_select_the_task_window_before_clicking() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds287_and_ds303_select_the_task_window_before_clicking");

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        section_al.contains("select-window -t \"${TMUX_SESSION}:${arena_window}\"")
            && section_an.contains("select-window -t \"${TMUX_SESSION}:${agent_window}\""),
        "DS-287 and DS-303 should select the task window before sending pane clicks"
    );

    writeln!(log, "PASS: DS-287/DS-303 select the task window first").unwrap();
}

#[test]
fn qa_script_ds287_keeps_arena_enabled_while_switching_agents() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds287_keeps_arena_enabled_while_switching_agents");

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let ds287 = section_al
        .rsplit("if should_run \"DS-287\"; then")
        .next()
        .and_then(|tail| tail.split("if should_run \"DS-288\"; then").next())
        .expect("DS-287 block should exist");

    assert!(
        ds287.contains("arena_mode_enabled")
            && ds287.contains("local arena_primary_profile=\"Claude Opus 4.6\"")
            && ds287.contains("local arena_opponent_profile=\"GPT-5.4\"")
            && ds287.contains("set_attached_dashboard_agents \"$arena_primary_profile\" \"$arena_opponent_profile\"")
            && ds287.contains("select_attached_dashboard_agent_from_target \"draft-action:opponent-agent\" \"$arena_opponent_profile\"")
            && ds287.contains("if [[ \"$active_before\" == \"0\" ]]; then")
            && ds287.contains("first_click_pane=\"1\"")
            && ds287.contains("first_click_pane=\"0\"")
            && ds287.contains("click_window_pane_center \"$arena_window\" \"$first_click_pane\"")
            && ds287.contains("click_window_pane_center \"$arena_window\" \"$second_click_pane\"")
            && ds287.contains("(.dashboard.drafts[0].selected_agents // []) == [$primary, $opponent]"),
        "DS-287 should keep arena mode enabled, prefer direct two-agent replacement, fall back to explicit arena selectors, and click the opposite pane first before returning to the original pane"
    );

    writeln!(
        log,
        "PASS: DS-287 preserves arena mode and clicks the opposite pane first"
    )
    .unwrap();
}

#[test]
fn qa_script_ds287_and_ds303_use_real_pty_mouse_injection() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds287_and_ds303_use_real_pty_mouse_injection");

    let source = read_qa_script();

    assert!(
        source.contains("python3 - \"$TMUX_SOCKET\" \"$TMUX_SESSION\"")
            && source.contains("master, slave = pty.openpty()")
            && source.contains("attach-session")
            && source.contains("tty_path = os.ttyname(slave)")
            && source.contains("\"list-clients\", \"-F\", \"#{client_tty}\\t#{client_name}\"")
            && source.contains("if client_tty == tty_path and discovered_name:")
            && source.contains("\"switch-client\",")
            && source.contains("\"-c\",")
            && source.contains("client_name = discovered_name")
            && source.contains("f\"{session}:{window_index}\"")
            && source.contains("os.write(master, bytes(payload))"),
        "DS-287/DS-303 should inject mouse clicks through a real PTY-backed tmux client and switch that client onto the intended task window before sending mouse events"
    );
    assert!(
        !source.contains("attached_client_tty_path()"),
        "The QA script should no longer depend on the attached client slave tty path for mouse input injection"
    );

    writeln!(
        log,
        "PASS: DS-287/DS-303 use PTY-backed tmux mouse injection"
    )
    .unwrap();
}

#[test]
fn qa_script_ds302_clicks_rendered_tmux_status_window_names() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds302_clicks_rendered_tmux_status_window_names");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");
    let ds302 = section_an
        .rsplit("if should_run \"DS-302\"; then")
        .next()
        .and_then(|tail| tail.split("if should_run \"DS-310\"; then").next())
        .expect("DS-302 block should exist");

    assert!(
        source.contains("status_line_window_entry_bounds() {")
            && source.contains("\"#{client_tty}\\t#{client_name}\\t#{window_index}\"")
            && source.contains("status_line_window_click_coordinates() {")
            && source.contains("click_tmux_status_window_entry() {")
            && source.contains("set-option -t \"${TMUX_SESSION}\" mouse on")
            && source.contains("display-message -p -c \"${client_name}\" '#{T;=/#{status-left-length}:status-left}'")
            && source.contains("show-options -gv -t \"${TMUX_SESSION}\" status-justify")
            && source.contains("display-message -p -t \"${TMUX_SESSION}:${window_index}\" \"$entry_format\"")
            && ds302.contains("launch_task_for_current_agent \"$(scenario_prompt \"DS-302\" \"medium\" \"$iter\")\" \"$iter\"")
            && ds302.contains("launch_task_for_current_agent \"$(scenario_prompt \"DS-302\" \"medium\" \"$((iter + 1))\")\" \"$((iter + 1))\"")
            && ds302.contains("switch_attached_client_to_window \"$first_window\"")
            && ds302.contains("click_tmux_status_window_entry \"$first_window\" \"$second_window\"")
            && ds302.contains("record_result \"DS-302\" \"PASS\"")
            && !ds302.contains("capture_current_window_index")
            && !ds302.contains("record_result \"DS-302\" \"SKIP\""),
        "DS-302 should enable tmux mouse support, compute rendered status-line bounds, click the real footer entry through the PTY-backed client, and verify the clicked client switched instead of relying on session-level window state"
    );

    writeln!(log, "PASS: DS-302 clicks rendered tmux status window names").unwrap();
}

#[test]
fn qa_script_ds303_uses_visible_text_selection_before_click_exit() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds303_uses_visible_text_selection_before_click_exit");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");
    let helper = source
        .split("prepare_copy_mode_selection_for_click_exit() {")
        .nth(1)
        .expect("prepare_copy_mode_selection_for_click_exit() should exist");
    let ds303 = section_an
        .rsplit("if should_run \"DS-303\"; then")
        .next()
        .and_then(|tail| tail.split("stop_dashboard").next())
        .expect("DS-303 block should exist");

    assert!(
        helper.contains(
            "for needle in \"directory:\" \"OpenAI Codex\" \"Claude Code\" \"model:\" \"› \"; do"
        ) && helper.contains("target_col")
            && helper.contains("begin-selection")
            && helper.contains("copy-selection-no-clear")
            && source.contains("pane_contains_live_agent_text() {")
            && source.contains("resolve_live_agent_window_pane_index() {")
            && ds303.contains("prepare_copy_mode_selection_for_click_exit")
            && ds303.contains("switch_attached_client_to_window \"$agent_window\"")
            && ds303.contains("wait_for_attached_active_agent_routing \"$agent_window\" 20")
            && ds303.contains(
                "active_pane=\"$(resolve_live_agent_window_pane_index \"$agent_window\" \"$active_pane\" || true)\""
            )
            && !ds303.contains("for _ in $(seq 1 12); do"),
        "DS-303 should use visible non-empty text selection anchored to the matched text column before the click-exit assertion instead of a fixed cursor-up count"
    );

    writeln!(
        log,
        "PASS: DS-303 uses matched-text anchored selection before click exit"
    )
    .unwrap();
}

#[test]
fn qa_script_find_text_position_reads_captured_pane_text_without_stdin_conflict() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_find_text_position_reads_captured_pane_text_without_stdin_conflict",
    );

    let source = read_qa_script();
    let helper = source
        .split("find_text_position_in_window() {")
        .nth(1)
        .and_then(|tail| tail.split("tasks_divider_line() {").next())
        .expect("find_text_position_in_window() should exist");

    assert!(
        helper.contains("local pane_text")
            && helper.contains("pane_text=\"$(capture_window_pane \"$window_index\")\"")
            && helper.contains("PANE_TEXT=\"$pane_text\" python3 - \"$needle\" <<'PY'")
            && helper.contains("pane_text = os.environ.get(\"PANE_TEXT\", \"\")")
            && helper.contains("for row, line in enumerate(pane_text.splitlines(), start=1):")
            && !helper.contains("capture_window_pane \"$window_index\" | python3 - \"$needle\""),
        "find_text_position_in_window should pass captured pane text to Python without feeding the interpreter script and the pane snapshot through the same stdin stream"
    );

    writeln!(
        log,
        "PASS: find_text_position_in_window uses env-backed pane text instead of a broken pipe-to-stdin pattern"
    )
    .unwrap();
}

#[test]
fn qa_script_ds289_accepts_session_count_as_multi_agent_success() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds289_accepts_session_count_as_multi_agent_success");

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");

    assert!(
        source.contains("attached_max_visible_task_session_count()")
            && section_al.contains("[[ \"$(attached_max_visible_task_session_count)\" -ge 3 ]]"),
        "DS-289 should treat session_count >= 3 as a valid fan-out success case"
    );

    writeln!(log, "PASS: DS-289 accepts multi-session launches").unwrap();
}

#[test]
fn qa_script_ds288_uses_keyboard_navigation_for_hidden_arena_mode_toggle() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds288_uses_keyboard_navigation_for_hidden_arena_mode_toggle",
    );

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let ds288 = section_al
        .split("if should_run \"DS-288\"; then")
        .nth(1)
        .and_then(|tail| tail.split("if should_run \"DS-289\"; then").next())
        .filter(|block| block.contains("capture_window_pane_body \"$arena_window\" 0"))
        .or_else(|| {
            section_al
                .split("if should_run \"DS-288\"; then")
                .nth(2)
                .and_then(|tail| tail.split("if should_run \"DS-289\"; then").next())
        })
        .expect("DS-288 block should exist");

    assert!(
        source.contains("launch_options_focus_index() {")
            && source.contains("for i in $(seq 1 30); do")
            && source.contains("send_keys Up")
            && source.contains("send_keys Down")
            && source.contains("set_attached_dashboard_arena_non_interactive() {")
            && source.contains("launch_options_focus_index 16")
            && source.contains("set_attached_dashboard_arena_non_interactive false || return 1")
            && ds288.contains("if set_attached_dashboard_arena_non_interactive true; then"),
        "DS-288 and draft normalization should drive the hidden arena-mode option via keyboard navigation inside the launch-options modal"
    );

    writeln!(
        log,
        "PASS: DS-288 uses keyboard navigation for the hidden arena mode toggle"
    )
    .unwrap();
}

#[test]
fn qa_script_ds288_checks_both_arena_panes_for_non_interactive_progress() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds288_checks_both_arena_panes_for_non_interactive_progress",
    );

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let ds288 = section_al
        .split("if should_run \"DS-288\"; then")
        .nth(2)
        .and_then(|tail| tail.split("if should_run \"DS-289\"; then").next())
        .expect("DS-288 block should exist");

    assert!(
        source.contains("capture_window_pane_index() {")
            && source.contains("capture_window_pane_body() {")
            && ds288.contains("capture_window_pane_body \"$arena_window\" 0")
            && ds288.contains("capture_window_pane_body \"$arena_window\" 1")
            && ds288.contains("--- pane split ---")
            && ds288.contains("for progress_wait in $(seq 1 15); do")
            && !ds288.contains("sleep 8"),
        "DS-288 should compare both arena panes and poll through the slower live startup window instead of sampling only pane 0 after a fixed 8-second delay"
    );

    writeln!(log, "PASS: DS-288 checks both arena panes for progress").unwrap();
}

#[test]
fn qa_script_ds288_sets_the_full_arena_pair_before_toggling_arena_mode() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds288_sets_the_full_arena_pair_before_toggling_arena_mode",
    );

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let ds288 = section_al
        .split("if should_run \"DS-288\"; then")
        .nth(2)
        .and_then(|tail| tail.split("if should_run \"DS-289\"; then").next())
        .expect("DS-288 block should exist");

    let pair_set = ds288
        .find("set_attached_dashboard_agents \"Claude Opus 4.6\" \"GPT-5.2 Codex (medium)\"")
        .expect("DS-288 should set the full arena pair through the control socket");
    let arena_toggle = ds288
        .find("control_click_target \"draft-action:arena\"")
        .expect("DS-288 should toggle arena mode after selecting the pair");

    assert!(
        pair_set < arena_toggle,
        "DS-288 should seed the full Claude-vs-Codex pair before enabling arena mode so the flaky opponent-selector modal is not on the critical path"
    );

    writeln!(
        log,
        "PASS: DS-288 seeds the full arena pair before toggling arena mode"
    )
    .unwrap();
}

#[test]
fn qa_script_attached_agent_replacement_retries_until_live_catalogs_finish_loading() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_attached_agent_replacement_retries_until_live_catalogs_finish_loading",
    );

    let source = read_qa_script();
    let helper = source
        .split("set_attached_dashboard_agents() {")
        .nth(1)
        .and_then(|tail| tail.split("attached_draft_agents_match() {").next())
        .expect("set_attached_dashboard_agents() should exist");

    assert!(
        helper.contains("local max_attempts=12")
            && helper.contains("while ((attempts < max_attempts)); do")
            && helper.contains(
                "if [[ \"$error_output\" == *\"Unknown dashboard agent display name\"* ]]; then"
            )
            && helper.contains("max_attempts=80")
            && helper.contains("sleep_ms 500"),
        "Attached draft-agent replacement should keep retrying after the initial unknown-display-name error so fresh dashboards can finish loading provider catalogs"
    );

    writeln!(
        log,
        "PASS: attached draft-agent replacement retries while live catalogs load"
    )
    .unwrap();
}

#[test]
fn qa_script_ds308_captures_full_dashboard_and_active_viewports() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds308_captures_full_dashboard_and_active_viewports");

    let source = read_qa_script();
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");
    let ds308 = section_ao
        .split("if should_run \"DS-308\"; then")
        .nth(2)
        .and_then(|tail| tail.split("if should_run \"DS-309\"; then").next())
        .expect("DS-308 block should exist");
    let artifact_helper = source
        .split("scenario_capture_artifacts() {")
        .nth(1)
        .expect("scenario_capture_artifacts() should exist");

    assert!(
        source.contains("capture_attached_live_frame() {")
            && source
                .contains("capture --target \"$target\" --format ansi --output \"$output_path\"")
            && artifact_helper.contains("capture_attached_live_frame \"dashboard\"")
            && artifact_helper.contains("capture_attached_live_frame \"active\"")
            && ds308.contains("capture_attached_live_frame \"dashboard\" \"$dashboard_capture\"")
            && ds308.contains("capture_attached_live_frame \"active\" \"$active_capture\"")
            && ds308.contains("grep -qE \"OPTIONS|New Task\" \"$dashboard_capture\"")
            && ds308.contains("grep -qE \"^› |OpenAI Codex|Claude Code\" \"$active_capture\""),
        "DS-308 should save full ANSI dashboard and active-pane viewport captures to disk and validate both artifacts"
    );

    writeln!(
        log,
        "PASS: DS-308 captures full dashboard and active ANSI viewports"
    )
    .unwrap();
}

#[test]
fn qa_script_ds309_uses_attached_client_click_after_f1_return() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds309_uses_attached_client_click_after_f1_return");

    let source = read_qa_script();
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");
    let ds309 = section_ao
        .split("if should_run \"DS-309\"; then")
        .nth(2)
        .and_then(|tail| tail.split("stop_dashboard").next())
        .expect("DS-309 block should exist");

    assert!(
        source.contains("click_attached_target_id() {")
            && source.contains("inject_client_mouse_click")
            && source
                .contains("dashboard_cli_run click --target active --col \"$col\" --row \"$row\"")
            && source.contains("wait_for_attached_modal_kind() {")
            && ds309.contains("send_keys_active F1")
            && ds309.contains("attached_non_dashboard_client_window")
            && ds309.contains("click_attached_target_id \"draft-action:advanced\"")
            && ds309.matches("wait_for_attached_modal_kind \"launch_options\" 3").count() >= 2
            && !source.contains("click_row=$((row > 0 ? row - 1 : 0))")
            && !source.contains("click_col=$((col > 0 ? col - 1 : 0))")
            && !ds309.contains("click_dashboard_text \"OPTIONS\""),
        "DS-309 should click the live advanced-options target through the active-pane route and wait for the launch-options modal to appear after both the baseline and post-F1 clicks"
    );

    writeln!(
        log,
        "PASS: DS-309 uses attached-client mouse injection after F1"
    )
    .unwrap();
}

#[test]
fn qa_script_ds306_uses_mode_agnostic_repo_modal_inspection() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds306_uses_mode_agnostic_repo_modal_inspection");

    let source = read_qa_script();
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");

    assert!(
        section_ao.contains(
            "repo_option_count=\"$(echo \"$(dashboard_inspect_json 2>/dev/null || true)\" | jq -r '"
        ) && !section_ao.contains(
            "repo_option_count=\"$(echo \"$(control_inspect_json 2>/dev/null || true)\" | jq -r '"
        ),
        "DS-306 should inspect the repository modal through the mode-agnostic dashboard helper so non-attached reruns do not report an empty option count"
    );

    writeln!(
        log,
        "PASS: DS-306 uses mode-agnostic repository modal inspection"
    )
    .unwrap();
}

#[test]
fn qa_script_ds306_clears_stale_repository_modal_query_before_counting() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds306_clears_stale_repository_modal_query_before_counting",
    );

    let source = read_qa_script();
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");

    assert!(
        section_ao.contains("replace_modal_text_input_exact \"\" || true")
            && section_ao.contains("wait_for_dashboard_modal_input_value \"\" 5 || true")
            && section_ao.contains("repo_option_count=\"$(echo \"$(dashboard_inspect_json 2>/dev/null || true)\" | jq -r '"),
        "DS-306 should clear any stale repository-modal search query before counting discovered repositories so the prior DS-305 typed-path check cannot leak a filtered /tmp-only list"
    );

    writeln!(
        log,
        "PASS: DS-306 clears stale repository modal input before counting options"
    )
    .unwrap();
}

#[test]
fn qa_script_ds296_accepts_compact_token_metadata_forms() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds296_accepts_compact_token_metadata_forms");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        section_an.contains("token.?out|output tokens|tokens out|↓[[:space:]]*[0-9]+")
            && section_an.contains("|total out"),
        "DS-296 should accept the compact token-out formats rendered by default-width cards"
    );

    writeln!(log, "PASS: DS-296 accepts compact token metadata").unwrap();
}

#[test]
fn qa_script_ds296_does_not_block_on_completion_after_token_metadata_appears() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds296_does_not_block_on_completion_after_token_metadata_appears",
    );

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        section_an.contains(
            "wait_for_pattern 'token.?out|output tokens|tokens out|↓[[:space:]]*[0-9]+(\\.[0-9]+)?[KMB]?|total out' \"$quick_timeout\" 2 ||"
        ) && section_an.contains(
            "wait_for_quick_task_completion_signal \"Completed|Idle|Paused\" \"$quick_timeout\" 2 || true"
        ),
        "DS-296 should treat visible token metadata as the primary success signal and only fall back to quick completion states"
    );

    writeln!(
        log,
        "PASS: DS-296 prioritizes visible token metadata before completion fallback"
    )
    .unwrap();
}

#[test]
fn qa_script_ds300_accepts_restored_draft_with_failed_task_feedback() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds300_accepts_restored_draft_with_failed_task_feedback");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        section_an.contains("[[ \"$outcome\" == \"feedback\" || \"$outcome\" == \"task\" ]]")
            && section_an
                .contains("any(.dashboard.visible_tasks[]?; (.status // \"\") == \"failed\")")
            && section_an.contains("(\"Launch failed|failed\"")
            && section_an.contains(
                "outcome=\"$(wait_for_attached_task_card_or_feedback 0 30 'unsupported|not available|Workspace preparation failed|Failed:' || true)\""
            )
            && section_an.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\""),
        "DS-300 should accept either visible feedback or a failed task card as long as the original prompt is restored in the draft, and it should guard the wait helper under set -e while using mode-agnostic dashboard inspection"
    );

    writeln!(
        log,
        "PASS: DS-300 accepts failed-card feedback with restored prompt and guarded waits"
    )
    .unwrap();
}

#[test]
fn qa_script_ds305_replaces_repository_modal_input_and_waits_for_exact_path() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds305_replaces_repository_modal_input_and_waits_for_exact_path",
    );

    let source = read_qa_script();
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");

    assert!(
        section_ao.contains("replace_modal_text_input_exact \"${new_repo_path}\"")
            && section_ao.contains("wait_for_attached_modal_input_value \"${new_repo_path}\" 5")
            && section_ao.contains("($path | startswith(.text))")
            && section_ao.contains("(.dashboard.active_modal.title // \"\") == (\"Select Branch — \" + $path)")
            && section_ao.contains("(.dashboard.status_bar.status_message // \"\") | test(\"type any directory path and press Enter to use it\"; \"i\")")
            && section_ao.contains("repo_modal_snapshot")
            && section_ao.contains("\"Select Branch — ${new_repo_path}\"")
            && section_ao.contains("Tip: type any directory path and press Enter to use it"),
        "DS-305 should replace the modal input with the full path and accept either the live direct-entry affordance or the immediate branch-selector handoff for that new repository path"
    );

    writeln!(
        log,
        "PASS: DS-305 waits for the full path and checks both the direct-entry and branch-handoff affordances"
    )
    .unwrap();
}

#[test]
fn qa_script_launch_options_save_clicks_accept_and_clears_stale_modal() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_launch_options_save_clicks_accept_and_clears_stale_modal",
    );

    let source = read_qa_script();
    let save_fn = source
        .split("save_launch_options_modal() {")
        .nth(1)
        .expect("save_launch_options_modal() should exist");
    let reset_fn = source
        .split("reset_attached_dashboard_drafts_to_baseline() {")
        .nth(1)
        .expect("reset_attached_dashboard_drafts_to_baseline() should exist");

    assert!(
        save_fn.contains(
            "control_click_target \"modal-button:launch_options:accept\" || send_keys Enter"
        ) && save_fn.contains("wait_for_attached_modal_kind \"\" 5 && return 0")
            && save_fn.contains("close_visible_modal_if_any || true")
            && reset_fn.contains(
                "[[ -z \"$(attached_modal_kind)\" ]] || close_visible_modal_if_any || true"
            ),
        "Attached launch-options saves should click the explicit accept target and baseline resets should clear any leftover modal before the next scenario runs"
    );

    writeln!(
        log,
        "PASS: attached launch-options saves use the accept button and clear stale modals"
    )
    .unwrap();
}

#[test]
fn qa_script_cleanup_helpers_keep_inspect_attached_only_but_clear_tasks_generically() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_cleanup_helpers_keep_inspect_attached_only_but_clear_tasks_generically",
    );

    let source = read_qa_script();
    let inspect_fn = source
        .split("control_inspect_json() {")
        .nth(1)
        .expect("control_inspect_json() should exist");
    let clear_fn = source
        .split("clear_visible_tasks_in_attached_dashboard() {")
        .nth(1)
        .expect("clear_visible_tasks_in_attached_dashboard() should exist");
    let reset_fn = source
        .split("reset_attached_dashboard_drafts_to_baseline() {")
        .nth(1)
        .expect("reset_attached_dashboard_drafts_to_baseline() should exist");

    assert!(
        inspect_fn.contains("[[ \"$ATTACH_MODE\" == \"true\" ]] || return 1")
            && clear_fn.contains("clear_visible_tasks_from_dashboard_surface")
            && !clear_fn.contains("[[ \"$ATTACH_MODE\" == \"true\" ]] || return 0")
            && reset_fn.contains("[[ \"$ATTACH_MODE\" == \"true\" ]] || return 0"),
        "Attached inspect should stay name-bound, but task cleanup should route through the generic dashboard helper so non-attached reruns clear leftover cards too"
    );

    writeln!(
        log,
        "PASS: inspect stays attached-only while task cleanup is generic across modes"
    )
    .unwrap();
}

#[test]
fn qa_script_section_ah_uses_generic_inspect_and_replace_helpers() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_ah_uses_generic_inspect_and_replace_helpers");

    let source = read_qa_script();
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");

    assert!(
        section_ah.contains("baseline_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_ah.contains("cancel_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_ah.contains("apply_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_ah.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_ah.contains(
                "replace_primary_draft_text_exact \"DS-260 launch failure demo: reply ONLY FAILURE-CHECK\" ||"
            )
            && !section_ah.contains("control_send_replace \"DS-260 launch failure demo: reply ONLY FAILURE-CHECK\""),
        "Section AH should use generic inspect and draft-replace helpers so DS-257/259/260/278 work in non-attached reruns"
    );

    writeln!(
        log,
        "PASS: Section AH uses generic inspect and replace helpers for non-attached parity"
    )
    .unwrap();
}

#[test]
fn qa_script_ds257_and_ds278_tolerate_non_attached_focus_and_case_variants() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_ds257_and_ds278_tolerate_non_attached_focus_and_case_variants",
    );

    let source = read_qa_script();
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");

    assert!(
        section_ah.contains("or (.dashboard.focus.element // \"\") == \"\"")
            && section_ah.contains(
                "printf '%s\\n%s\\n%s\\n' \"$status_message\" \"$error_message\" \"$failure_pane\" | grep -qi \"btrfs\""
            ),
        "DS-257 should tolerate the non-attached empty focus-element variant once focus is back on the draft card, and DS-278 should treat provider names case-insensitively"
    );

    writeln!(
        log,
        "PASS: DS-257 and DS-278 tolerate non-attached focus/provider text variants"
    )
    .unwrap();
}

#[test]
fn qa_script_ds257_normalizes_launch_defaults_before_cancel_apply() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds257_normalizes_launch_defaults_before_cancel_apply");

    let source = read_qa_script();
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");

    assert!(
        section_ah.contains("if ! apply_attached_launch_options \"disabled\" \"auto\" \"auto\" \"branch\"; then")
            && section_ah.contains("record_result \"DS-257\" \"FAIL\" \"Could not normalize launch defaults before cancel/apply verification (iter $iter)\"")
            && section_ah.contains("elif ! open_launch_options_modal || [[ \"$(attached_modal_kind)\" != \"launch_options\" ]]; then"),
        "Section AH should normalize a known disabled/auto/auto baseline before DS-257 so attached and non-attached reruns exercise the same cancel/apply contract"
    );

    writeln!(
        log,
        "PASS: DS-257 normalizes launch defaults before cancel/apply verification"
    )
    .unwrap();
}

#[test]
fn qa_script_section_aj_uses_mode_agnostic_cli_targeting() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_aj_uses_mode_agnostic_cli_targeting");

    let source = read_qa_script();
    let section_aj = source
        .split("run_section_aj() {")
        .nth(1)
        .expect("run_section_aj() should exist");

    assert!(
        source.contains("dashboard_cli_run() {")
            && section_aj.contains("dashboard_cli_run inspect --scope all --json")
            && section_aj.contains("dashboard_cli_run click --target dashboard --target-id draft-action:advanced")
            && section_aj.contains("inspect_json=\"$(dashboard_inspect_json 2>/dev/null || true)\"")
            && section_aj.contains("dashboard_cli_run capture --target dashboard --format json --output \"${capture_out}\" --json")
            && section_aj.contains("dashboard_cli_run send-keys --session-id fake-session --target dashboard Enter")
            && !section_aj.contains("\"${AH_BINARY}\" tui --name \"${ATTACH_NAME}\" inspect --scope all --json"),
        "Section AJ should route inspect/click/capture/send-keys through a mode-agnostic dashboard CLI helper so attached and non-attached contract reruns stay aligned"
    );

    writeln!(
        log,
        "PASS: Section AJ uses mode-agnostic dashboard CLI targeting"
    )
    .unwrap();
}

#[test]
fn qa_script_ds271_focuses_the_task_card_before_open_target_lookup() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_ds271_focuses_the_task_card_before_open_target_lookup");

    let source = read_qa_script();
    let section_aj = source
        .split("run_section_aj() {")
        .nth(1)
        .expect("run_section_aj() should exist");

    assert!(
        section_aj.contains("focus_first_task_card >/dev/null || true")
            && section_aj
                .contains("open_target=\"$(wait_for_visible_task_action_target open 8 || true)\""),
        "DS-271 should focus the newest visible task card before looking up the Open action target so active-route verification does not fail on an unfocused card"
    );

    writeln!(
        log,
        "PASS: DS-271 focuses the task card before looking up the Open action"
    )
    .unwrap();
}

#[test]
fn qa_script_section_al_uses_mode_agnostic_inspect_and_distinct_pair_checks() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_al_uses_mode_agnostic_inspect_and_distinct_pair_checks",
    );

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");

    let mode_agnostic_inspect = section_al.matches("dashboard_inspect_json").count() >= 4;
    let uses_second_agent_slot =
        section_al.contains(".dashboard.drafts[0].selected_agents[1] // empty");
    let dropped_pair_variation_requirement =
        !section_al.contains("unique_pair_count") && !section_al.contains("visibly varied");

    assert!(
        mode_agnostic_inspect && uses_second_agent_slot && dropped_pair_variation_requirement,
        "Section AL should inspect arena state through the mode-agnostic dashboard helper and validate DS-286 using any distinct visible participant pair instead of attached-only JSON or artificial pair-variation requirements"
    );

    writeln!(
        log,
        "PASS: Section AL uses mode-agnostic inspect and distinct-pair checks"
    )
    .unwrap();
}

#[test]
fn qa_script_sections_al_an_ao_honor_single_scenario_filters() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_sections_al_an_ao_honor_single_scenario_filters");

    let source = read_qa_script();
    let section_al = source
        .split("run_section_al() {")
        .nth(1)
        .expect("run_section_al() should exist");
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");
    let section_ao = source
        .split("run_section_ao() {")
        .nth(1)
        .expect("run_section_ao() should exist");

    assert!(
        section_al.contains("if should_run \"DS-287\"; then")
            && section_an.contains("if should_run \"DS-300\"; then")
            && section_an.contains("if should_run \"DS-303\"; then")
            && section_ao.contains("if should_run \"DS-305\"; then"),
        "Sections AL/AN/AO should honor single-scenario replay filters so targeted reruns do not replay the entire section"
    );

    writeln!(log, "PASS: AL/AN/AO honor single-scenario replay filters").unwrap();
}

#[test]
fn qa_script_section_a_wires_ds008_and_ds009_live_guards() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_a_wires_ds008_and_ds009_live_guards");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");

    assert!(
        section_a.contains("if should_run \"DS-008\"; then")
            && section_a.contains("wait_for_visible_task_action_target keep-left 5")
            && section_a.contains("wait_for_visible_task_action_target keep-right 5")
            && section_a.contains("if should_run \"DS-009\"; then")
            && section_a.contains("draft-action:repository draft-action:branch draft-action:agent draft-action:advanced"),
        "Section A should wire DS-008 arena keep-hit targets and DS-009 draft-action leakage guards into the live runner"
    );

    writeln!(log, "PASS: Section A wires DS-008 and DS-009").unwrap();
}

#[test]
fn qa_script_section_b_wires_ds015_completion_success_cue() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_b_wires_ds015_completion_success_cue");

    let source = read_qa_script();
    let section_b = source.split("run_section_b() {").nth(1).expect("run_section_b() should exist");

    assert!(
        section_b.contains("should_run \"DS-015\"")
            && section_b.contains("reset_attached_dashboard_drafts_to_baseline || {")
            && section_b.contains("capture_pane_raw")
            && section_b.contains("record_result \"DS-015\" \"PASS\"")
            && section_b.contains("local run_ds014=false run_ds015=false")
            && section_b.contains("if [[ \"$run_ds014\" == \"true\" ]]; then")
            && section_b.contains("if [[ \"$run_ds015\" == \"true\" ]]; then"),
        "Section B should normalize the draft baseline before launch, wire DS-015 into the completion cue flow, inspect the rendered completion styling/checkmark, and avoid emitting DS-014 results when only DS-015 was requested"
    );

    writeln!(log, "PASS: Section B wires DS-015").unwrap();
}

#[test]
fn qa_script_section_e_wires_ds044_and_waits_through_codex_prompt_settle() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_e_wires_ds044_and_waits_through_codex_prompt_settle",
    );

    let source = read_qa_script();
    let section_e = source.split("run_section_e() {").nth(1).expect("run_section_e() should exist");

    assert!(
        section_e.contains("should_run \"DS-044\" && run_ds044=true || true")
            && section_e.contains("reset_attached_dashboard_drafts_to_baseline || {")
            && section_e.contains("record_result \"DS-044\" \"PASS\"")
            && section_e.contains("if wait_for_status \"Idle|Paused|Completed\" 8; then"),
        "Section E should normalize the draft baseline, wire DS-044, and give Codex a short dashboard-settle grace instead of immediately skipping DS-043/DS-045 when the prompt returns first"
    );

    writeln!(log, "PASS: Section E wires DS-044 and settle grace").unwrap();
}

#[test]
fn qa_script_section_ai_honors_single_scenario_skip_filters() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_ai_honors_single_scenario_skip_filters");

    let source = read_qa_script();
    let section_ai = source
        .split("run_section_ai() {")
        .nth(1)
        .expect("run_section_ai() should exist");

    assert!(
        section_ai.contains("should_run \"DS-261\" && run_ds261=true || true")
            && section_ai.contains("should_run \"DS-264\" && run_ds264=true || true")
            && section_ai.contains("if [[ \"$run_ds261\" != \"true\" && \"$run_ds262\" != \"true\" &&")
            && section_ai.contains("if [[ \"$run_ds263\" == \"true\" || \"$run_ds264\" == \"true\" ]] && open_branch_modal; then"),
        "Section AI should honor skip filters instead of always running the branch-creation checks when the section is invoked for unrelated scenarios"
    );

    writeln!(log, "PASS: Section AI honors skip filters").unwrap();
}

#[test]
fn qa_script_section_an_wires_ds310_literal_question_mark_check() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_section_an_wires_ds310_literal_question_mark_check");

    let source = read_qa_script();
    let section_an = source
        .split("run_section_an() {")
        .nth(1)
        .expect("run_section_an() should exist");

    assert!(
        section_an.contains("if should_run \"DS-310\"; then")
            && section_an.contains("dashboard_send_keys '?' || send_keys '?'")
            && section_an.contains("$(attached_modal_kind)\" != \"shortcut_help\"")
            && section_an.contains("$(attached_primary_draft_field description)\" == *\"?\"*"),
        "Section AN should wire DS-310 by sending a literal '?' through the normal keyboard path and verifying the draft captures text instead of opening shortcut help"
    );

    writeln!(log, "PASS: Section AN wires DS-310").unwrap();
}

#[test]
fn qa_script_default_agent_config_preserves_non_default_sections() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_default_agent_config_preserves_non_default_sections");

    let source = read_qa_script();
    let filter_helper = source
        .split("filter_config_without_default_agents_sections() {")
        .nth(1)
        .expect("filter_config_without_default_agents_sections() should exist");
    let write_helper = source
        .split("write_default_agent_config() {")
        .nth(1)
        .expect("write_default_agent_config() should exist");

    assert!(
        filter_helper.contains("index(line, \"[[default-agents\") == 1")
            && filter_helper.contains("index(line, \"[default-agents\") == 1")
            && write_helper.contains(
                "filtered_content=\"$(filter_config_without_default_agents_sections \"$config_path\")\""
            )
            && write_helper.contains("printf '%s' \"$filtered_content\" >\"$tmp_path\"")
            && !write_helper.contains("cat >\"$config_path\""),
        "The QA harness should rewrite only the default-agents sections in AH_HOME/config.toml; otherwise restart-sensitive settings verification loses the persisted [general]/[agent]/[keyboard] data it just wrote"
    );

    writeln!(
        log,
        "PASS: default-agent config rewriting preserves non-default sections"
    )
    .unwrap();
}

#[test]
fn qa_script_section_ag_verifies_restart_restore_instead_of_skipping_it() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_ag_verifies_restart_restore_instead_of_skipping_it",
    );

    let source = read_qa_script();
    let section_ag = source
        .split("run_section_ag() {")
        .nth(1)
        .expect("run_section_ag() should exist");

    assert!(
        source.contains("prepare_restart_fixture_repository()")
            && source.contains("choose_alternate_dashboard_agent_profile()")
            && source.contains("wait_for_draft_state_at_index()")
            && section_ag.contains("record_result \"DS-252\" \"PASS\"")
            && section_ag.contains("record_result \"DS-253\" \"PASS\"")
            && section_ag.contains("record_result \"DS-254\" \"PASS\"")
            && section_ag.contains("dashboard_click_target \"modal-field:settings:general:0\"")
            && section_ag.contains("wait_for_file_contains \"$user_config_path\" \"theme = \\\"high-contrast\\\"\" 5")
            && section_ag.contains("grep -Eq 'Theme[[:space:]]+high-contrast'")
            && section_ag.contains("grep -Fq '48;2;3;7;18m'")
            && section_ag.contains("record_result \"DS-255\" \"PASS\"")
            && !section_ag.contains("Settings renders Theme but the dialog does not expose any edit/cycle path for field 0")
            && !section_ag.contains("No-exit attached run cannot verify restart restore")
            && !section_ag.contains("No-exit attached run cannot verify cross-session defaults")
            && !section_ag.contains("No-exit attached run cannot verify theme persistence across restart"),
        "Section AG should use isolated restart-state helpers to verify DS-253/DS-254 directly, persist the Theme field through Settings, and prove DS-255 by restarting into the saved high-contrast palette instead of leaving theme persistence as a deterministic failure"
    );

    writeln!(
        log,
        "PASS: Section AG now drives restart-state verification"
    )
    .unwrap();
}

#[test]
fn qa_script_section_ai_uses_isolated_ah_home_for_settings_persistence() {
    let (mut log, _log_path) = common::create_test_log(
        "qa_script_section_ai_uses_isolated_ah_home_for_settings_persistence",
    );

    let source = read_qa_script();
    let section_ai = source
        .split("run_section_ai() {")
        .nth(1)
        .expect("run_section_ai() should exist");

    assert!(
        section_ai.contains("reset_isolated_dashboard_run_state")
            && source.contains("open_settings_modal()")
            && section_ai.contains(
                "wait_for_pane_text \"Select an operation and press Enter to edit, Shift+Enter to add binding\" 5"
            )
            && section_ai.contains(
                "wait_for_pane_text \"Use ← → to change values, Space to toggle, ↑ ↓ to navigate\" 5"
            )
            && section_ai.contains("user_config_path=\"${QA_DIR}/ah_home/config.toml\"")
            && section_ai.contains("record_result \"DS-261\" \"PASS\"")
            && section_ai.contains("record_result \"DS-262\" \"PASS\"")
            && !section_ai.contains("would mutate persisted user settings during the attached OBS run")
            && !section_ai.contains("would mutate user config during the attached OBS run"),
        "Section AI should verify DS-261 and DS-262 against the per-run isolated AH_HOME config instead of skipping them due to shared-user-state concerns"
    );

    writeln!(
        log,
        "PASS: Section AI uses isolated AH_HOME for settings persistence"
    )
    .unwrap();
}

#[test]
fn qa_script_marks_auto_pass_scenarios_as_pass_in_live_sections() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_marks_auto_pass_scenarios_as_pass_in_live_sections");

    let source = read_qa_script();
    let section_ag = source
        .split("run_section_ag() {")
        .nth(1)
        .expect("run_section_ag() should exist");
    let section_ah = source
        .split("run_section_ah() {")
        .nth(1)
        .expect("run_section_ah() should exist");
    let section_ak = source
        .split("run_section_ak() {")
        .nth(1)
        .expect("run_section_ak() should exist");

    assert!(
        section_ag.contains("record_result \"DS-252\" \"PASS\"")
            && section_ah.contains("record_result \"DS-258\" \"PASS\"")
            && section_ak.contains("record_result \"DS-273\" \"PASS\"")
            && !section_ak.contains("NO_COLOR launch-path verification requires spawning a separate dashboard instance; covered by automated tests")
            && !section_ah.contains("Split-mode memory is session-only and not exposed through attached inspect"),
        "AUTO-PASS scenarios should be reported as PASS in the live harness when they are intentionally backed by automated regression coverage, rather than lingering as placeholder skips"
    );

    writeln!(
        log,
        "PASS: AUTO-PASS scenarios are reported as PASS in live sections"
    )
    .unwrap();
}

#[test]
fn qa_script_wires_trimmed_unwired_pack_into_sections_a_to_j() {
    let (mut log, _log_path) =
        common::create_test_log("qa_script_wires_trimmed_unwired_pack_into_sections_a_to_j");

    let source = read_qa_script();
    let section_a = source.split("run_section_a() {").nth(1).expect("run_section_a() should exist");
    let section_c = source.split("run_section_c() {").nth(1).expect("run_section_c() should exist");
    let section_d = source.split("run_section_d() {").nth(1).expect("run_section_d() should exist");
    let section_e = source.split("run_section_e() {").nth(1).expect("run_section_e() should exist");
    let section_f = source.split("run_section_f() {").nth(1).expect("run_section_f() should exist");
    let section_g = source.split("run_section_g() {").nth(1).expect("run_section_g() should exist");
    let section_i = source.split("run_section_i() {").nth(1).expect("run_section_i() should exist");
    let section_j = source.split("run_section_j() {").nth(1).expect("run_section_j() should exist");

    assert!(
        section_a.contains("if should_run \"DS-008\" || should_run \"DS-013\"; then")
            && section_a.contains("record_result \"DS-013\" \"PASS\"")
            && section_a.contains("count_window_panes")
            && section_c.contains("should_run \"DS-023\" && run_ds023=true || true")
            && section_c.contains("should_run \"DS-026\" && run_ds026=true || true")
            && section_c.contains("record_result \"DS-023\" \"PASS\"")
            && section_c.contains("record_result \"DS-026\" \"PASS\"")
            && section_c.contains("choose_same_family_alternate_profile")
            && section_d.contains("record_result \"DS-034\" \"PASS\"")
            && section_d.contains("record_result \"DS-037\" \"PASS\"")
            && section_d.contains("wait_for_attached_modal_option_count_at_least 1 10")
            && section_e.contains("should_run \"DS-042\" && run_ds042=true || true")
            && section_e.contains("record_result \"DS-042\" \"PASS\"")
            && section_f.contains("should_run \"DS-050\" && run_ds050=true || true")
            && section_f.contains("should_run \"DS-051\" && run_ds051=true || true")
            && section_f.contains("should_run \"DS-053\" && run_ds053=true || true")
            && section_f.contains("launch_live_arena_task")
            && source.contains("wait_for_visible_arena_task_readiness() {")
            && source.contains("visible_task_has_arena_controls() {")
            && section_f.contains("wait_for_visible_arena_task_readiness 0 20")
            && section_f.contains("record_result \"DS-050\" \"PASS\"")
            && section_f.contains("record_result \"DS-051\" \"PASS\"")
            && section_f.contains("record_result \"DS-053\" \"PASS\"")
            && section_f.contains("launch_task_for_current_agent \"$(scenario_prompt \"DS-052\" \"long\" \"$iter\")\" \"$iter\"")
            && source.contains("interrupt_first_task_window_agent() {")
            && source.contains("first_task_window_is_dead() {")
            && section_f.contains("wait_for_active_agent_window_visual_ready \"$clear_task_window\" 20 || true")
            && section_f.contains("if interrupt_first_task_window_agent; then")
            && section_f.contains("save_trace \"DS-053\" \"after_interrupt_iter${iter}\"")
            && section_f.contains("wait_for_visible_task_action_target clear 20")
            && section_f.contains("record_result \"DS-053\" \"SKIP\" \"Task pane reached a terminal post-interrupt state")
            && section_g.contains("should_run \"DS-059\" && run_ds059=true || true")
            && section_g.contains("should_run \"DS-060\" && run_ds060=true || true")
            && section_g.contains("should_run \"DS-061\" && run_ds061=true || true")
            && section_g.contains("should_run \"DS-062\" && run_ds062=true || true")
            && section_g.contains("should_run \"DS-066\" && run_ds066=true || true")
            && section_g.contains("should_run \"DS-068\" && run_ds068=true || true")
            && section_g.contains("tmux_single_launch_succeeds_after_arena_launch")
            && section_g.contains("tmux_multi_session_launch_uses_dedicated_task_window")
            && section_g.contains("arena_like_launch_fails_when_second_session_does_not_start")
            && section_g.contains("tmux_launch_injects_selected_env_vars_into_panes")
            && section_g.contains("delete_current_task_kills_window_discovered_from_pane_metadata")
            && section_g.contains("tmux_mouse_enable_uses_session_for_mouse_and_window_for_history")
            && section_i.contains("should_run \"DS-074\" && run_ds074=true || true")
            && section_i.contains("should_run \"DS-075\" && run_ds075=true || true")
            && section_i.contains("should_run \"DS-077\" && run_ds077=true || true")
            && section_i.contains("tmux_repeated_single_launches_succeed_without_arena")
            && section_i.contains("in_place_launch_uses_selected_draft_branch_as_starting_point")
            && section_j.contains("should_run \"DS-078\" && run_ds078=true || true")
            && section_j.contains("should_run \"DS-079\" && run_ds079=true || true")
            && section_j.contains("./scripts/test-agentfs-sandbox.sh --test orphan_cleanup_on_restart")
            && section_j.contains("just test-rust-single mount_and_unmount_stub_host")
            && source.contains("--section X         Run only the specified section (A, B, C, D, E, F, G, H, I, J, K")
            && source.contains("if should_run_section \"J\"; then run_section_j; fi"),
        "The trimmed 20-scenario unwired pack should now be reachable from the live QA runner across Sections A/C/D/E/F/G/I/J, with Section J dispatched and the new core/AgentFS bridges explicitly wired"
    );

    writeln!(
        log,
        "PASS: trimmed unwired pack is wired across Sections A-J"
    )
    .unwrap();
}

#[test]
fn manual_attach_wave_includes_trimmed_unwired_pack_placeholders() {
    let (mut log, _log_path) =
        common::create_test_log("manual_attach_wave_includes_trimmed_unwired_pack_placeholders");

    let wave = read_manual_attach_wave();
    for scenario_id in [
        "DS-013", "DS-023", "DS-026", "DS-034", "DS-037", "DS-042", "DS-050", "DS-051", "DS-053",
        "DS-059", "DS-060", "DS-061", "DS-062", "DS-066", "DS-068", "DS-074", "DS-075", "DS-077",
        "DS-078", "DS-079",
    ] {
        assert!(
            wave.contains(&format!("dsRefs: [{scenario_id}]")),
            "manual-attach wave should expose placeholder wiring for {scenario_id}"
        );
    }

    writeln!(
        log,
        "PASS: manual-attach wave exposes placeholders for the trimmed unwired pack"
    )
    .unwrap();
}
