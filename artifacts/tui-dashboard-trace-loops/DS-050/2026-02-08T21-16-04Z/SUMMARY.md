# DS-050 Trace Summary

- test_name: ds_050_trace_bundle_2026_02_08
- Scenario: Stop routes to mapped session IDs (multi-session card).
- Trace source:
  - `stop_button_targets_session_ids_from_mapping` (package: `ah-tui`, target: `test/stop_task_tests`)
  - `stop_button_invokes_task_manager_stop` (package: `ah-tui`, target: `test/stop_task_tests`)
  - `arena_keep_stops_losing_session_only` (package: `ah-tui`, target: `test/stop_task_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-050/2026-02-08T21-16-04Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted lifecycle/status loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: stop-button API mutation remains stable.
- Mutation 2: arena keep mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
