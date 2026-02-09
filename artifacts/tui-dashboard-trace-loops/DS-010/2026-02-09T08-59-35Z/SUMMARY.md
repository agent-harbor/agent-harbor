# DS-010 Trace Summary

- Scenario: Draft-focused branch/options mouse actions are temporarily disabled with explicit status messaging.
- Section: A
- Live dashboard baseline: skipped
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-010/2026-02-09T08-59-35Z/command-output.log`
- Result: SKIPPED

## Assessment

- Scenario skipped: user directive: branch/options disabled

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to avoid integration-test startup deadlocks observed on this host.
