# DS-065 Round-2 Trace Summary

- Scenario: Exiting dashboard triggers AH tmux window cleanup.
- Section: G
- Fuzz round: 2
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 AH_QA_FUZZ_ROUND=2`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
