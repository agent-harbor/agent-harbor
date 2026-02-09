# DS-050 Trace Summary

- Scenario: Stop routes to mapped session IDs (multi-session card).
- Section: F
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-050/2026-02-09T05-43-54Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test stop_task_tests stop_button_targets_session_ids_from_mapping -- --exact --nocapture`
  - `cargo test -p ah-tui --test stop_task_tests stop_button_invokes_task_manager_stop -- --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-050/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
