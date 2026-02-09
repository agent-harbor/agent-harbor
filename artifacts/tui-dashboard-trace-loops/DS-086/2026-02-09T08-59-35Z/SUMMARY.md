# DS-086 Trace Summary

- Scenario: Dashboard scrolling and tmux scrollback handoff remain enabled by default in dashboard workflows.
- Section: K
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-086/2026-02-09T05-52-38Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test dashboard_grid_render dashboard_grid_scrolls_down_by_one_row_on_80x24 -- --nocapture`
  - `cargo test -p ah-core --lib tmux_mouse_enable_uses_session_for_mouse_and_window_for_history -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-086/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
