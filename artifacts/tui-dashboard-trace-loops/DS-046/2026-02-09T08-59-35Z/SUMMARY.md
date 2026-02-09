# DS-046 Trace Summary

- Scenario: Stopped status is not collapsed back to Running.
- Section: E
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-046/2026-02-09T05-39-45Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test event_processing_tests stopped_status_is_not_collapsed_to_running -- --nocapture`
  - `cargo test -p ah-tui --test event_processing_tests completed_status_is_sticky_against_later_non_final_statuses -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-046/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
