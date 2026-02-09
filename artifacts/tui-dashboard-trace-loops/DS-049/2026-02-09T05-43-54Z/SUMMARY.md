# DS-049 Trace Summary

- Scenario: Stop button routes to stop API for selected task.
- Live dashboard baseline:
  - `STACKABLE_PROPAGATION_HOOKS=0 cargo test -p ah-tui --test scenario_render test_tui_initial_screen_golden -- --ignored --exact --nocapture`
  - `STACKABLE_PROPAGATION_HOOKS=0 cargo test -p ah-tui --test scenario_render test_tui_interaction_scenario -- --ignored --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-049/2026-02-09T05-43-54Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- Mutation command executed successfully:
  - `cargo test -p ah-tui --test stop_task_tests stop_button_targets_session_ids_from_mapping -- --exact --nocapture`

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlock affecting ah-tui integration test binaries in this environment.
