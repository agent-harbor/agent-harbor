# DS-047 Round-1 Trace Summary

- Scenario: Claude login/OAuth prompt logs transition classifier output to Paused/repromptable state.
- Section: E
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
