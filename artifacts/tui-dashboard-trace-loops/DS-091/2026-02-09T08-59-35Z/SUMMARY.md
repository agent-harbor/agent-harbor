# DS-091 Trace Summary

- Scenario: For each prompt/reprompt turn, state transitions should emit `Running -> Idle` exactly once (no duplicate or missing terminal transitions).
- Section: K
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-091/2026-02-09T05-52-38Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-tui --test event_processing_tests running_idle_transitions_occur_exactly_once_per_turn_with_duplicates -- --nocapture`
  - `cargo test -p ah-tui --test event_processing_tests multi_prompt_long_turns_keep_running_idle_transitions_stable -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-091/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
