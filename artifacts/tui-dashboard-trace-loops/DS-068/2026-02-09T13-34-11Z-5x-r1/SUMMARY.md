# DS-068 Round-1 Trace Summary

- Scenario: tmux mouse enable command targets session scope instead of window scope.
- Section: G
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
