# DS-001 Trace Summary

- test_name: ds_001_trace_bundle_2026_02_08
- Scenario: Grid renders as 2x2 fallback on narrow terminals.
- Trace source:
  - `test_dashboard_grid_renders_as_2x2` (binary: `dashboard_grid_render`)
  - `dashboard_grid_uses_two_columns_when_width_allows` (binary: `dashboard_grid_render`)
  - `dashboard_grid_scrolls_down_by_one_row_on_80x24` (binary: `dashboard_grid_render`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-001/2026-02-08T20-35-36Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under live-dashboard fail-fast loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: wide-terminal 2-column mutation remains stable.
- Mutation 2: 80x24 row-scroll mutation remains stable.

## Runner Notes

- Used direct `cargo test` fallback for this batch because `just test-rust-*` (nextest) is currently stalling in child test listing on this machine.
