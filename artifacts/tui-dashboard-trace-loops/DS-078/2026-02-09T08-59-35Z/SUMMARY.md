# DS-078 Trace Summary

- Scenario: AgentFS orphan cleanup on restart mount readiness.
- Section: J
- Live dashboard baseline: skipped
- Baseline command log: `artifacts/tui-dashboard-trace-loops/DS-078/2026-02-09T08-59-35Z/command-output.log`
- Result: SKIPPED

## Assessment

- Scenario skipped: platform: linux-only

## Fuzz/Mutation Coverage

- No dedicated mutation command recorded for this scenario.

## Environment Notes

- This loop uses `STACKABLE_PROPAGATION_HOOKS=0` to avoid integration-test startup deadlocks observed on this host.
