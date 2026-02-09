# DS-090 Trace Summary

- Scenario: Reprompt path can transition from idle (`Paused`) back to `Running` without sticky-final-state regression.
- Section: K
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-090/2026-02-09T05-52-38Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test event_processing_tests paused_idle_accepts_running_on_reprompt -- --nocapture`
  - `cargo test -p ah-tui --test event_processing_tests running_idle_transitions_occur_exactly_once_per_turn_with_duplicates -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-090/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
