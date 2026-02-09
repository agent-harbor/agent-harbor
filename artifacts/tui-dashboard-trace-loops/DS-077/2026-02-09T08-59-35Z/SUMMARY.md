# DS-077 Trace Summary

- Scenario: In-place launch uses selected draft branch as source branch starting point.
- Section: I
- Live dashboard baseline: skipped
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-077/2026-02-09T08-59-35Z/command-output.log`
- Result: SKIPPED

## Assessment

- Scenario skipped: user directive: branch/options disabled

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to avoid integration-test startup deadlocks observed on this host.
