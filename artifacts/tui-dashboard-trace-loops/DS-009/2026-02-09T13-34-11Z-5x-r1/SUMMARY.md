# DS-009 Round-1 Trace Summary

- Scenario: Draft-only modal mouse actions are ignored when existing task is focused (click leakage guard).
- Section: A
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
