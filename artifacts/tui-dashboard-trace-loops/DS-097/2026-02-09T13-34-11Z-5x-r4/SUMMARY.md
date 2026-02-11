# DS-097 Round-4 Trace Summary

- Scenario: TUI startup recovers from default-socket tmux failures by preferring healthy binaries and falling back to a dedicated tmux socket when needed.
- Section: K
- Fuzz round: 4
- Env: `STACKABLE_PROPAGATION_HOOKS=0 CARGO_TERM_COLOR=never AH_QA_FUZZ_ROUND=4`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
