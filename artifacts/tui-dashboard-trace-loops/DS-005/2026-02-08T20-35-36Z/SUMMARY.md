# DS-005 Trace Summary

- test_name: ds_005_trace_bundle_2026_02_08
- Scenario: Task cards register mouse select actions correctly.
- Trace source:
  - `task_cards_register_select_card_actions` (binary: `dashboard_hit_zones_tests`)
  - `task_cards_register_open_task_info_actions` (binary: `dashboard_hit_zones_tests`)
  - `task_cards_register_open_task_window_actions` (binary: `dashboard_hit_zones_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-005/2026-02-08T20-35-36Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under live-dashboard fail-fast loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: task-info hit-zone mutation remains stable.
- Mutation 2: open-window hit-zone mutation remains stable.

## Runner Notes

- Used direct `cargo test` fallback for this batch because `just test-rust-*` (nextest) is currently stalling in child test listing on this machine.
