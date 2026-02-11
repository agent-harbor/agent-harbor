# DS-050 Round-2 Trace Summary

- Scenario: Stop routes to mapped session IDs (multi-session card).
- Section: F
- Fuzz round: 2
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 AH_QA_FUZZ_ROUND=2`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
