# DS-044 Round-3 Trace Summary

- Scenario: Raw ACP non-terminal stop reasons keep task active (`Running`) and do not emit `Paused`.
- Section: E
- Fuzz round: 3
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=3`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
