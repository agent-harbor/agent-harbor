# DS-044 Round-2 Trace Summary

- Scenario: Raw ACP non-terminal stop reasons keep task active (`Running`) and do not emit `Paused`.
- Section: E
- Fuzz round: 2
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 AH_QA_FUZZ_ROUND=2`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
