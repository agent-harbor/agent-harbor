# DS-095 Trace Summary

- Scenario: Historical expectation: wide terminals render dashboard as `2 rows x 3 columns`.
- Section: K
- Live dashboard baseline: skipped
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-095/2026-02-09T08-59-35Z/command-output.log`
- Result: SKIPPED

## Assessment

- Scenario skipped: superseded scenario

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to avoid integration-test startup deadlocks observed on this host.
