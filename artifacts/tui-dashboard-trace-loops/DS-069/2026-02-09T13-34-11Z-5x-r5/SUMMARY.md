# DS-069 Round-5 Trace Summary

- Scenario: tmux wheel bindings + dashboard mouse handoff preserve scrollback/copy-mode control in agent panes.
- Section: G
- Fuzz round: 5
- Env: `STACKABLE_PROPAGATION_HOOKS=0 RUST_TEST_THREADS=1 RUST_BACKTRACE=1 AH_QA_FUZZ_ROUND=5`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
