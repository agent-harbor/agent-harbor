# DS-046 Trace Summary

- test_name: ds_046_trace_bundle_2026_02_08
- Scenario: Stopped status is not collapsed back to Running.
- Trace source:
  - `stopped_status_is_not_collapsed_to_running` (package: `ah-tui`, target: `test/event_processing_tests`)
  - `completed_status_is_sticky_against_later_non_final_statuses` (package: `ah-tui`, target: `test/event_processing_tests`)
  - `task_marks_failed_when_event_stream_closes_without_terminal_status` (package: `ah-tui`, target: `test/task_launch_defaults_tests`)
- Command log: `artifacts/tui-dashboard-trace-loops/DS-046/2026-02-08T21-16-04Z/command-output.log`
- Result: PASS

## Assessment

- Baseline scenario passed under targeted lifecycle/status loop conditions.
- Mutation/fuzz paths remained stable with no regressions detected.

## Fuzz/Mutation Coverage

- Mutation 1: completed-stickiness mutation remains stable.
- Mutation 2: closed-stream failure mutation remains stable.

## Runner Notes

- Used direct cargo test fallback because just test-rust-\* (nextest) is stalling in child test listing on this machine.
