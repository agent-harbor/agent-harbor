# DS-097 Round-2 Trace Summary

- Scenario: TUI startup recovers from default-socket tmux failures by preferring healthy binaries and falling back to a dedicated tmux socket when needed.
- Section: K
- Fuzz round: 2
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 AH_QA_FUZZ_ROUND=2`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
