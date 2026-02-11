# DS-068 Round-4 Trace Summary

- Scenario: tmux mouse enable command targets session scope instead of window scope.
- Section: G
- Fuzz round: 4
- Env: `STACKABLE_PROPAGATION_HOOKS=0 CARGO_TERM_COLOR=never AH_QA_FUZZ_ROUND=4`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
