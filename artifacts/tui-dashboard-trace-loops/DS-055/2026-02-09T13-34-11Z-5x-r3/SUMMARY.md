# DS-055 Round-3 Trace Summary

- Scenario: Local stop is interrupt-only (`Ctrl+C`) with no kill escalation.
- Section: F
- Fuzz round: 3
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=3`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
