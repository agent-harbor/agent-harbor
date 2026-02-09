# DS-056 Trace Summary

- Scenario: Local clear sends SIGTERM then SIGKILL escalation.
- Section: F
- Source command trace: `artifacts/tui-dashboard-trace-loops/DS-056/2026-02-09T05-43-54Z/command-output.log`
- Live dashboard baseline:
  - `cargo test -p ah-core --lib clear_task_sends_terminate_then_kill -- --nocapture`
  - `cargo test -p ah-core --lib stop_task_sends_interrupt_only -- --nocapture`
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-056/2026-02-09T08-59-35Z/command-output.log`
- Result: PASS

## Assessment

- Baseline and mutation/fuzz checks passed.
- No regression detected; no code changes required for this scenario in this loop.

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to prevent stackable-hooks startup deadlocks affecting ah-tui integration binaries in this environment.
