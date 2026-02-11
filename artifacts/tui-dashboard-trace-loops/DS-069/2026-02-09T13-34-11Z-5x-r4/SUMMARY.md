# DS-069 Round-4 Trace Summary

- Scenario: tmux wheel bindings + dashboard mouse handoff preserve scrollback/copy-mode control in agent panes.
- Section: G
- Fuzz round: 4
- Env: `STACKABLE_PROPAGATION_HOOKS=0 CARGO_TERM_COLOR=never AH_QA_FUZZ_ROUND=4`
- Result: PASS

## Assessment

- Round execution passed with baseline and mutation commands.
