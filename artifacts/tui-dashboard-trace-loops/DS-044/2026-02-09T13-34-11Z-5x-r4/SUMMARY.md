# DS-044 Round-4 Trace Summary

- Scenario: Raw ACP non-terminal stop reasons keep task active (`Running`) and do not emit `Paused`.
- Section: E
- Fuzz round: 4
- Env: `STACKABLE_PROPAGATION_HOOKS=0 CARGO_TERM_COLOR=never AH_QA_FUZZ_ROUND=4`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
