# DS-097 Round-3 Trace Summary

- Scenario: TUI startup recovers from default-socket tmux failures by preferring healthy binaries and falling back to a dedicated tmux socket when needed.
- Section: K
- Fuzz round: 3
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=3`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
