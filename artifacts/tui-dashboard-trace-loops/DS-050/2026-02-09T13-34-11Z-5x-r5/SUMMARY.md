# DS-050 Round-5 Trace Summary

- Scenario: Stop routes to mapped session IDs (multi-session card).
- Section: F
- Fuzz round: 5
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=5`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
