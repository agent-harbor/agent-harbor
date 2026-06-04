// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IP-M11 verification tests: TUI dashboard "Plan" action.
//!
//! These tests verify the two acceptance criteria for IP-M11 in
//! =specs/Public/Iterative-Planning.milestones.org=:
//!
//! - =e2e_tui_plan_action_creates_task= — Triggering the Plan action
//!   with a goal and =auto= iteration mode creates a task whose
//!   request body matches what the CLI would produce.
//! - =e2e_tui_phase_events_render_as_status= — As the orchestrator
//!   emits phase events, the TUI task-list row updates its status
//!   text.
//!
//! Both tests run headless against the [`PlanModalViewModel`] and the
//! [`phase_to_status_text`] helper, mirroring the existing
//! viewmodel-level tests in this crate. PTY-level coverage is out of
//! scope for IP-M11 (and is covered by the WebUI/CLI flows in IP-M12
//! and IP-M13).

use ah_tui::view_model::plan_modal::{
    PlanIterationPicker, PlanModalViewModel, phase_to_status_text,
};
use ah_workflows::plan_resolver::{OUTER_AGENT_PROMPT_PATH, PlanBlock, resolve_plan};
use std::collections::BTreeMap;

/// Minimal placeholder template identical to the one used by
/// `plan_resolver`'s own tests. Keeping the test self-contained
/// avoids touching the real `ah-lib/workflows/iterative-planning/
/// outer-agent.md` file (which is large and not the unit under
/// test here).
const MINIMAL_OUTER_AGENT_TEMPLATE: &str = "GOAL={{GOAL}}\n\
                                            OUTPUT_PATH={{OUTPUT_PATH}}\n\
                                            ITERATION_MODE={{ITERATION_MODE}}\n\
                                            MAX_ITERATIONS={{MAX_ITERATIONS}}\n\
                                            REPO_ROOT={{REPO_ROOT}}\n\
                                            MILESTONES_SPEC_PATH={{MILESTONES_SPEC_PATH}}\n\
                                            RELATED_SPECS={{RELATED_SPECS}}";

/// IP-M11 verification: =e2e_tui_plan_action_creates_task=.
///
/// Setting the modal's goal to a known string, leaving the iteration
/// picker at the default (`auto`), and calling
/// [`PlanModalViewModel::submit_request`] produces a REST request body
/// byte-for-byte identical to what the CLI's `/plan` resolver would
/// produce for the same inputs.
///
/// The test rebuilds the CLI-side request by constructing a
/// [`PlanBlock`] with the same options and goal and feeding it through
/// [`resolve_plan`]; the two `request_body` JSON values must compare
/// equal. This is the same property bundle shape the CLI POSTs to
/// =/api/v1/tasks=, so equality here implies the TUI and CLI surfaces
/// would create equivalent tasks.
#[test]
fn e2e_tui_plan_action_creates_task() {
    let goal = "Add per-tenant Postgres sharding to the billing service.";

    // ----- TUI side: drive the Plan modal and call submit_request.
    let mut modal = PlanModalViewModel::new();
    assert_eq!(
        modal.iteration,
        PlanIterationPicker::Auto,
        "auto is the documented default iteration mode (D5)"
    );
    modal.set_goal(goal);
    assert!(modal.is_submittable(), "non-empty goal is submittable");

    let resolved_tui = modal
        .submit_request(MINIMAL_OUTER_AGENT_TEMPLATE, "/repo")
        .expect("submit_request must succeed for a non-empty goal");

    // ----- CLI side: build the same request via plan_resolver.
    let mut options: BTreeMap<String, String> = BTreeMap::new();
    options.insert("iteration".to_string(), "auto".to_string());
    options.insert("max-iterations".to_string(), "5".to_string());
    options.insert(
        "output".to_string(),
        "specs/Public/per-tenant-postgres-sharding-billing-service.milestones.org".to_string(),
    );
    options.insert("directory".to_string(), "specs/Public".to_string());
    let block = PlanBlock {
        options,
        goal: goal.to_string(),
    };
    let resolved_cli = resolve_plan(&block, MINIMAL_OUTER_AGENT_TEMPLATE, "/repo");

    // ----- The two request bodies must be byte-for-byte identical.
    assert_eq!(
        resolved_tui.request_body, resolved_cli.request_body,
        "TUI Plan modal must build the same request body as the CLI \
         for the same inputs (TUI: {:#}, CLI: {:#})",
        resolved_tui.request_body, resolved_cli.request_body,
    );

    // Spot-check the documented invariants from IP-M5 / the property
    // bundle schema, so a regression here gives a clearer signal than
    // a JSON-equality failure alone.
    let bundle = resolved_tui
        .request_body
        .get("taskExecutor")
        .and_then(|t| t.get("iterativePlanning"))
        .expect("iterativePlanning bundle must be present");
    assert_eq!(
        bundle.get("iteration").and_then(|v| v.as_str()),
        Some("auto")
    );
    assert_eq!(
        bundle.get("maxIterations").and_then(|v| v.as_u64()),
        Some(5)
    );
    assert_eq!(
        bundle.get("outerAgentPrompt").and_then(|v| v.as_str()),
        Some(OUTER_AGENT_PROMPT_PATH)
    );
    assert_eq!(bundle.get("goal").and_then(|v| v.as_str()), Some(goal));
    assert_eq!(
        bundle.get("outputPath").and_then(|v| v.as_str()),
        Some("specs/Public/per-tenant-postgres-sharding-billing-service.milestones.org")
    );

    // The taskExecutor.mode = "iterative-planning" sentinel
    // (validated by the REST contract in IP-M5).
    assert_eq!(
        resolved_tui
            .request_body
            .get("taskExecutor")
            .and_then(|t| t.get("mode"))
            .and_then(|v| v.as_str()),
        Some("iterative-planning"),
    );
}

/// IP-M11 verification: =e2e_tui_phase_events_render_as_status=.
///
/// Simulates the orchestrator emitting the IP-M6 phase-transition
/// sequence (Discovery → Draft → Review → Fix → FinalReview → Report)
/// and asserts that each phase string is rendered as the user-visible
/// status text the TUI task-list row would display.
///
/// We feed phase names through [`phase_to_status_text`] — the helper
/// the TUI uses when populating the row's status — and check the
/// resulting text. This is the headless equivalent of "watching the
/// dashboard render the row" without requiring a PTY.
#[test]
fn e2e_tui_phase_events_render_as_status() {
    // The phase sequence the orchestrator produces for a single
    // 3-iteration auto-mode run, per IP-M6's documented event stream
    // and the Phase A-F sequence in
    // =Iterative-Planning-Pattern.md=. The second tuple element is
    // the iteration index for Review/Fix events (None for terminal
    // phases).
    let phase_stream: Vec<(&str, Option<u32>)> = vec![
        ("Discovery", None),
        ("Draft", None),
        ("Review", Some(1)),
        ("Fix", Some(1)),
        ("Review", Some(2)),
        ("Fix", Some(2)),
        ("Review", Some(3)),
        ("Fix", Some(3)),
        ("FinalReview", None),
        ("Report", None),
    ];

    let expected_statuses: Vec<&str> = vec![
        "Discovery",
        "Draft",
        "Review 1",
        "Fix 1",
        "Review 2",
        "Fix 2",
        "Review 3",
        "Fix 3",
        "Final Review",
        "Report",
    ];

    // Simulate the TUI receiving each phase event in order and
    // updating its status-text field. We model the "status text"
    // as a String that the renderer would draw in the row.
    let mut current_status: String = String::new();
    let mut history: Vec<String> = Vec::new();
    for (phase, iter) in &phase_stream {
        current_status = phase_to_status_text(phase, *iter);
        history.push(current_status.clone());
    }

    assert_eq!(
        history.len(),
        expected_statuses.len(),
        "should have one rendered status per phase event"
    );
    for (idx, (got, want)) in history.iter().zip(expected_statuses.iter()).enumerate() {
        assert_eq!(
            got, want,
            "phase #{idx} should render as {want:?}, got {got:?}"
        );
    }

    // After the full stream, the row's status text reflects the
    // most recent phase (Report). This is the IP-M11 acceptance
    // criterion the test name encodes.
    assert_eq!(current_status, "Report");
}
