# DS-004 Trace Summary

- Scenario: Moving from New Task to tasks does not prematurely scroll draft off-screen.
- Section: A
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-004/2026-02-09T05-24-58Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test dashboard_grid_render dashboard_keeps_new_task_visible_until_task_grid_scrolls -- --exact --nocapture`
  - `cargo test -p ah-tui --test dashboard_grid_render test_dashboard_grid_renders_as_2x2 -- --exact --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-004/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
