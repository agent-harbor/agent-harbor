# DS-086 Trace Summary

- test_name: ds_086_trace_bundle_2026_02_08
- Scenario: Dashboard scrolling and tmux scrollback handoff remain enabled by default in dashboard workflows.
- Trace source:
  - `dashboard_grid_render::dashboard_grid_scrolls_down_by_one_row_on_80x24`
  - `local_task_manager::tests::tmux_mouse_enable_uses_session_for_mouse_and_window_for_history`
- Command log: `artifacts/tui-dashboard-trace-loops/DS-086/2026-02-08T17-42-34Z/command-output.log`
- Result: PASS

## Assessment

- Dashboard row scrolling remains stable on 80x24 viewport geometry.
- tmux mouse enablement targets session scope (`set-option -t sess mouse on`), while history limit remains window-scoped (`set-window-option -t sess:4 history-limit 200000`).
- Confirms default dashboard + tmux handoff semantics remain intact.

## Fuzz/Mutation Coverage

- Mutation 1: Combined UI row-scroll regression with tmux-command targeting regression in same loop.
- Mutation 2: Guard assertions rejecting swapped target scopes (`sess:4` for mouse or `sess` for history-limit).
