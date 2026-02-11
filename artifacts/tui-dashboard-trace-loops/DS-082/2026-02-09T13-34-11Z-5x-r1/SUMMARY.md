# DS-082 Round-1 Trace Summary

- Scenario: Opening a task window suspends dashboard mouse input so tmux keeps scroll/click control.
- Section: G
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
