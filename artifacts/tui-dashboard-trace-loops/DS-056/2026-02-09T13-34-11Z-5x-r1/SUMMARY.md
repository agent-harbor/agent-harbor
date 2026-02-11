# DS-056 Round-1 Trace Summary

- Scenario: Local clear sends SIGTERM then SIGKILL escalation.
- Section: F
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
