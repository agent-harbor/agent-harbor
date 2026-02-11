# DS-079 Round-5 Trace Summary

- Scenario: AgentFS mount/unmount stub host restart path.
- Section: J
- Fuzz round: 5
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=5`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
