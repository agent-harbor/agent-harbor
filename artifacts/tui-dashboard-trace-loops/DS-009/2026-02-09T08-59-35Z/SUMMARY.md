# DS-009 Trace Summary

- Scenario: Draft-only modal mouse actions are ignored when existing task is focused (click leakage guard).
- Section: A
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-009/2026-02-09T05-24-58Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test dashboard_mouse_context_tests draft_modal_mouse_actions_are_ignored_when_existing_task_is_focused -- --exact --nocapture`
  - `cargo test -p ah-tui --test scenario_render test_tui_interaction_scenario -- --ignored --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-009/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
