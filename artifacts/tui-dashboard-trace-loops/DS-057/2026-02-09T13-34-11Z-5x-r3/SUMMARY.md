# DS-057 Round-3 Trace Summary

- Scenario: Shared tmux window splits by window target (not stale pane target).
- Section: G
- Fuzz round: 3
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=3`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
