# DS-066 Round-1 Trace Summary

- Scenario: tmux cleanup falls back to pane metadata when AH windows are renamed.
- Section: G
- Fuzz round: 1
- Env: `STACKABLE_PROPAGATION_HOOKS=0 AH_QA_FUZZ_ROUND=1`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
